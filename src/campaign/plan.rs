use crate::ast::{Activity, ActivityStmt as St, JoinSpec};
use crate::engine::{Scenario, StepMode};
use crate::ir::{FieldKind, Model, TypeCategory};
use crate::{PssError, PssResult};
use std::collections::BTreeSet;

// Refuse ambiguous schedules rather than turning an unsupported wait into
// a barrier, or accidentally forking consecutive statements of one branch.
fn activity(a: &Activity, model: &Model) -> PssResult<()> {
    let Activity::Sequence(stmts) = a;
    for statement in stmts {
        let mut stmt = statement;
        while let St::Labeled { stmt: inner, .. } = stmt {
            stmt = inner;
        }
        match stmt {
            St::Do(_) => (),
            St::Block(body) => activity(body, model)?,
            St::DoConstrained { action, .. }
                if model
                    .actions
                    .get(action.last())
                    .is_some_and(|a| a.activity.is_none()) =>
            {
                ()
            }
            St::Parallel {
                branches,
                join: JoinSpec::All,
            } if (2..=64).contains(&branches.len()) => {
                for b in branches {
                    activity(b, model)?;
                }
            }
            St::Repeat {
                body,
                while_cond: None,
                ..
            } => activity(body, model)?,
            St::Select(branches) => {
                for (_, b) in branches {
                    activity(b, model)?;
                }
            }
            St::If { then, els, .. } => {
                activity(then, model)?;
                if let Some(e) = els {
                    activity(e, model)?;
                }
            }
            St::Cover { body, .. } => {
                if let Some(b) = body {
                    activity(b, model)?;
                }
            }
            _ => {
                return Err(PssError::plain(format!(
                "unsupported campaign activity (requires parallel join-all, 2..64 lanes): {stmt:?}"
            )))
            }
        }
    }
    Ok(())
}

pub(super) fn validate_model(model: &Model) -> PssResult<()> {
    if !model.duplicates.is_empty() {
        return Err(PssError::plain("campaign requires unambiguous names"));
    }
    if model
        .components
        .values()
        .any(|c| !c.constraints.is_empty() || !c.execs.is_empty())
    {
        return Err(PssError::plain(
            "campaign does not implement component exec or component constraints",
        ));
    }
    for a in model.actions.values() {
        if let Some(act) = &a.activity {
            if a.fields.iter().any(|f| {
                matches!(
                    f.kind,
                    FieldKind::Lock | FieldKind::Share | FieldKind::Input | FieldKind::Output
                )
            }) {
                return Err(PssError::plain("put claims on campaign leaf actions"));
            }
            // The joint solver projects one level of named scalar leaf
            // handles. Never accept unresolved paths into a nested activity.
            if !a.constraints.is_empty()
                && a.fields.iter().any(|f| {
                    f.array.is_some()
                        || (f.category != TypeCategory::Scalar
                            && !model.actions.get(&f.type_name).is_some_and(|leaf| {
                                leaf.activity.is_none()
                                    && leaf.fields.iter().all(|child| {
                                        child.category == TypeCategory::Scalar
                                            && child.array.is_none()
                                            && child.kind == FieldKind::Rand
                                    })
                            }))
                })
            {
                return Err(PssError::plain(format!(
                    "{}: joint constraints require scalar fields or direct random scalar leaf handles", a.name
                )));
            }
            activity(act, model)?;
        }
        if !a.execs.is_empty()
            || a.constraints
                .iter()
                .any(|c| c.is_disable || c.is_default || c.is_forall || c.is_soft)
        {
            return Err(PssError::plain(format!(
                "{}: use hard constraints and put execution in the target adapter",
                a.name
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub(super) struct Slot {
    pub lane: usize,
    pub width: usize,
    pub first: bool,
}

impl Slot {
    pub fn delay(self, skew: i64) -> u64 {
        if !self.first {
            return 0;
        }
        let rank = if skew < 0 {
            self.width - 1 - self.lane
        } else {
            self.lane
        };
        rank as u64 * skew.unsigned_abs()
    }
}

pub(super) fn schedule(model: &Model, sc: &Scenario, skew: &[i64]) -> Result<Vec<Slot>, String> {
    if let Some(reason) = sc.warnings.first() {
        return Err(reason.clone());
    }
    if sc.steps.is_empty() {
        return Err("no concrete actions".into());
    }
    if sc.joins.is_empty() && !skew.contains(&0) {
        return Err("skew requires a parallel group".into());
    }
    let mut slots = vec![Slot::default(); sc.steps.len()];
    for join in &sc.joins {
        if join.policy != "all" {
            return Err("unsupported join".into());
        }
        let mut held: Vec<(usize, &crate::engine::Claim)> = vec![];
        for (lane, branch) in join.branch_steps.iter().enumerate() {
            if branch.is_empty() {
                return Err("empty parallel branch".into());
            }
            for i in branch.clone() {
                let st = &sc.steps[i];
                if st.mode != StepMode::Parallel || st.group != join.group || slots[i].width != 0 {
                    return Err("nested, serialized or nonparallel group in parallel branch".into());
                }
                slots[i] = Slot {
                    lane,
                    width: join.branch_steps.len(),
                    first: i == branch.start,
                };
                for claim in &st.claims {
                    for &(other, c) in &held {
                        if other != lane
                            && c.resource == claim.resource
                            && c.instance == claim.instance
                            && (c.exclusive || claim.exclusive)
                        {
                            return Err(format!(
                                "conflicting claims on {}[{}]",
                                claim.resource, claim.instance
                            ));
                        }
                    }
                    held.push((lane, claim));
                }
            }
        }
    }
    for (st, slot) in sc.steps.iter().zip(&slots) {
        if st.unresolved
            || st.total != st.satisfied
            || !st.unevaluated.is_empty()
            || !st.unsatisfied.is_empty()
        {
            return Err(format!(
                "{}: incomplete solve at step {}",
                st.action, st.index
            ));
        }
        if st.mode == StepMode::Parallel && slot.width == 0 {
            return Err("parallel step without a branch plan".into());
        }
        if !st.strings.is_empty() || !st.flow.is_empty() {
            return Err("campaign needs numeric data and explicit target adapters".into());
        }
        let mut names = BTreeSet::new();
        if st.claims.iter().any(|c| !names.insert(&c.resource)) {
            return Err("multiple claims of one resource type on a step".into());
        }
        let action = &model.actions[&st.action];
        for f in &action.fields {
            if matches!(f.kind, FieldKind::Lock | FieldKind::Share) {
                continue;
            }
            if f.category != TypeCategory::Scalar
                || f.array.is_some()
                || matches!(f.type_name.as_str(), "float32" | "float64" | "string")
            {
                return Err(format!(
                    "unsupported campaign field {}.{}",
                    st.action, f.name
                ));
            }
            let Some(&(_, v)) = st.fields.iter().find(|(k, _)| k == &f.name) else {
                return Err(format!("missing {}.{}", st.action, f.name));
            };
            let sig = f.signature(model);
            let width = sig.bits.unwrap_or(match f.type_name.as_str() {
                "byte" => 8,
                "shortint" => 16,
                "longint" => 64,
                _ => 32,
            });
            let shift = if sig.unsigned { 0 } else { 1 };
            if !(1..=64).contains(&width)
                || (sig.unsigned && v < 0)
                || (v as i128) >= (1i128 << (width - shift))
                || (!sig.unsigned && (v as i128) < -(1i128 << (width - 1)))
            {
                return Err(format!(
                    "{}.{}, value {v} outside supported range",
                    st.action, f.name
                ));
            }
        }
    }
    Ok(slots)
}
