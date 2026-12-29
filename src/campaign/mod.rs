//! Bounded, goal-directed test construction across field and timing axes.
//! Keep generated plans separate from evidence recorded by a target.
mod emit;
mod plan;

use crate::ast::{CoverItem, Expr, Path};
use crate::engine::{plan_campaign, Scenario};
use crate::ir::{FieldKind, Model, TypeCategory};
use crate::{PssError, PssResult};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub struct Config {
    pub files: Vec<String>,
    pub action: Option<String>,
    out: PathBuf,
    axes: Vec<String>,
    skew: Vec<i64>,
    seed: u64,
    tries: u64,
}

type Goal = BTreeMap<String, i64>;

// A named occurrence is the zero-based visit in traversal order. It can
// target one of two instances of the same action without duplicating PSS.
fn selector(name: &str) -> Option<(&str, Option<usize>)> {
    if let Some((base, suffix)) = name.split_once('[') {
        let digits = suffix.strip_suffix(']')?;
        let index = digits.parse::<usize>().ok()?;
        if index.to_string() != digits {
            return None;
        }
        Some((base, Some(index)))
    } else {
        Some((name, None))
    }
}

fn numbers(list: &str) -> PssResult<Vec<i64>> {
    let mut seen = BTreeSet::new();
    let mut result = vec![];
    for token in list.split(',') {
        let n = token
            .parse()
            .map_err(|_| PssError::plain(format!("expected an integer in '{list}'")))?;
        if seen.insert(n) {
            result.push(n);
        }
    }
    Ok(result)
}

fn edges(model: &Model, field: &crate::ir::Field) -> PssResult<Vec<i64>> {
    let constant = |x: &Expr| x.eval_const(&|name| model.constants.get(name).copied());
    let bounds = match &field.inline_constraint {
        Some(Expr::InRange(_, a, b)) => constant(a).zip(constant(b)),
        None => match field.signature(model) {
            crate::ir::FieldSig {
                unsigned: true,
                bits: Some(n @ 1..=63),
            } => Some((0, ((1_u64 << n) - 1) as i64)),
            _ => None,
        },
        _ => None,
    };
    let (a,b) = bounds.filter(|(a,b)| a<=b).ok_or_else(|| PssError::plain(
        "edges needs a constant inline range or unsigned bit width up to 63; list values explicitly"))?;
    let mut values = vec![a, b];
    if a < b {
        values.extend([a + 1, b - 1]);
    }
    values.sort_unstable();
    values.dedup();
    Ok(values)
}

// Use every explicit bin value. Reject oversized and conditional bins
// rather than silently discarding holes or treating an iff as true.
fn explicit_bins(model: &Model, action: &str, field: &str) -> PssResult<Vec<i64>> {
    fn collect(model: &Model, expr: &Expr, values: &mut BTreeSet<i64>) -> PssResult<()> {
        let constant = |e: &Expr| {
            e.eval_const(&|n| model.constants.get(n).copied())
                .ok_or_else(|| PssError::plain("campaign bins require constant numeric values"))
        };
        match expr {
            Expr::List(items) => {
                for item in items {
                    collect(model, item, values)?;
                }
            }
            Expr::InRange(_, lo, hi) => {
                let (a, b) = (constant(lo)?, constant(hi)?);
                if !(0..4096).contains(&(i128::from(b) - i128::from(a))) {
                    return Err(PssError::plain("bin range must contain 1..4096 values"));
                }
                values.extend(a..=b);
            }
            _ => {
                values.insert(constant(expr)?);
            }
        }
        if values.len() > 4096 {
            return Err(PssError::plain("too many bin values"));
        }
        Ok(())
    }
    let mut values = BTreeSet::new();
    for cg in &model.actions[action].covergroup_instances {
        for item in &cg.items {
            if let CoverItem::Coverpoint {
                expr: Expr::Path(p),
                iff,
                bins,
                ..
            } = item
            {
                if p.segments.len() != 1 || p.last() != field || bins.is_empty() {
                    continue;
                }
                if iff.is_some() {
                    return Err(PssError::plain("conditional campaign bins are unsupported"));
                }
                for (_, expr) in bins {
                    collect(model, expr, &mut values)?;
                }
            }
        }
    }
    if values.is_empty() {
        return Err(PssError::plain(format!(
            "no explicit action-local bins for {action}.{field}"
        )));
    }
    Ok(values.into_iter().collect())
}

impl Config {
    pub fn parse(args: &[String]) -> PssResult<Self> {
        let mut cfg = Self {
            files: vec![],
            action: None,
            out: PathBuf::new(),
            axes: vec![],
            skew: vec![0],
            seed: 1,
            tries: 4,
        };
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let mut value = || {
                iter.next()
                    .ok_or_else(|| PssError::plain(format!("{arg} needs a value")))
            };
            match arg.as_str() {
                "--action" => cfg.action = Some(value()?.clone()),
                "--seed" => {
                    cfg.seed = value()?
                        .parse()
                        .map_err(|_| PssError::plain("invalid --seed"))?
                }
                "--tries" => {
                    cfg.tries = value()?
                        .parse()
                        .map_err(|_| PssError::plain("invalid --tries"))?
                }
                "--axis" => cfg.axes.push(value()?.clone()),
                "--skew-us" => cfg.skew = numbers(value()?)?,
                "-o" | "--out" => cfg.out = PathBuf::from(value()?),
                flag if flag.starts_with('-') => {
                    return Err(PssError::plain(format!("unknown campaign option {flag}")))
                }
                _ => cfg.files.push(arg.clone()),
            }
        }
        if cfg.out.as_os_str().is_empty() {
            return Err(PssError::plain("campaign requires -o NEW_DIRECTORY"));
        }
        if !(1..=256).contains(&cfg.tries) || cfg.seed.checked_add(cfg.tries - 1).is_none() {
            return Err(PssError::plain(
                "use 1..256 tries without overflowing the seed",
            ));
        }
        if cfg.skew.iter().any(|n| n.unsigned_abs() > 1_000_000) {
            return Err(PssError::plain("absolute skew must be <= 1000000 us"));
        }
        Ok(cfg)
    }

    fn goals(&self, model: &Model) -> PssResult<Vec<Goal>> {
        let mut goals = vec![Goal::new()];
        if self.skew.len() > 4096 {
            return Err(PssError::plain("too many skews"));
        }
        for spec in &self.axes {
            let (path, list) = spec
                .split_once('=')
                .ok_or_else(|| PssError::plain("expected --axis Action.field=values"))?;
            let (name, field) = path
                .split_once('.')
                .ok_or_else(|| PssError::plain("expected Action.field"))?;
            let (name, _) = selector(name)
                .ok_or_else(|| PssError::plain("expected Action.field or Action[0].field"))?;
            let f = model
                .actions
                .get(name)
                .filter(|a| a.activity.is_none())
                .and_then(|a| a.field(field))
                .filter(|f| {
                    f.kind == FieldKind::Rand
                        && f.category == TypeCategory::Scalar
                        && f.array.is_none()
                })
                .ok_or_else(|| {
                    PssError::plain(format!(
                        "'{path}' must name a random scalar on a leaf action"
                    ))
                })?;
            if goals[0].contains_key(path) {
                return Err(PssError::plain(format!("duplicate axis {path}")));
            }
            let values = match list {
                "edges" => edges(model, f)?,
                "bins" => explicit_bins(model, name, field)?,
                _ => numbers(list)?,
            };
            if goals.len() * self.skew.len() > 4096 / values.len() {
                return Err(PssError::plain(
                    "cross exceeds 4096 cases; split the campaign",
                ));
            }
            let mut next = vec![];
            for g in goals {
                for &v in &values {
                    let mut new = g.clone();
                    new.insert(path.to_owned(), v);
                    next.push(new);
                }
            }
            goals = next;
        }
        Ok(goals)
    }

    pub fn generate(&self, model: &Model, root: &str) -> PssResult<()> {
        let goals = self.goals(model)?;
        plan::validate_model(model)?;
        let mut suite = emit::Suite::default();
        // A natural sample covers at most one tuple. Keep the first witness.
        let mut samples = BTreeMap::new();
        for i in 0..self.tries {
            let seed = self.seed + i;
            let sc = plan_campaign(model, root, seed, &BTreeMap::new());
            if let Ok(slots) = plan::schedule(model, &sc, &self.skew) {
                if let Some(values) = observed(&sc, &goals[0]) {
                    samples.entry(values).or_insert((seed, sc, slots));
                }
            }
        }
        for goal in goals {
            let mut why = String::new();
            let mut hit = samples.remove(&goal);
            let natural = hit.is_some();
            if !natural {
                let mut directed = BTreeMap::<String, Vec<Expr>>::new();
                for (key, &v) in &goal {
                    let (name, field) = key.split_once('.').unwrap();
                    directed.entry(name.into()).or_default().push(Expr::Binary(
                        "==".into(),
                        Box::new(Expr::Path(Path::simple(field))),
                        Box::new(Expr::Int(v)),
                    ));
                }
                for i in 0..self.tries {
                    let seed = self.seed + i;
                    let sc = plan_campaign(model, root, seed, &directed);
                    match plan::schedule(model, &sc, &self.skew) {
                        Ok(slots) if observed(&sc, &goal).as_ref() == Some(&goal) => {
                            hit = Some((seed, sc, slots));
                            break;
                        }
                        Ok(_) => why = "target absent or values did not match".into(),
                        Err(e) => why = e,
                    }
                }
            }
            for &skew in &self.skew {
                match &hit {
                    Some((_, sc, _)) if skew != 0 && sc.joins.is_empty() => {
                        suite.miss(&goal, skew, "skew requires a parallel group")
                    }
                    Some((seed, sc, slots)) => {
                        suite.add(model, sc, slots, *seed, &goal, skew, natural)?
                    }
                    None => suite.miss(&goal, skew, &why),
                }
            }
        }
        suite.save(&self.out, root)
    }
}

// An absent occurrence never satisfies a goal. Unindexed selectors must
// agree across all repetitions, including simultaneous instances.
fn observed(sc: &Scenario, axes: &Goal) -> Option<Goal> {
    let mut result = Goal::new();
    for key in axes.keys() {
        let (name, field) = key.split_once('.')?;
        let (name, occurrence) = selector(name)?;
        let mut value = None;
        for (i, st) in sc.steps.iter().filter(|s| s.action == name).enumerate() {
            if occurrence.is_some_and(|target| target != i) {
                continue;
            }
            let v = st.fields.iter().find(|(k, _)| k == field)?.1;
            if value.is_some_and(|old| old != v) {
                return None;
            }
            value = Some(v);
        }
        result.insert(key.clone(), value?);
    }
    Some(result)
}
