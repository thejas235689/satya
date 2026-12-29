//! Jointly constrain scalar fields of named leaf actions before any of them
//! is traversed. A step must subsequently solve the same equalities.
use super::{
    solver, Action, Activity, ActivityStmt as St, BTreeMap, Engine, Expr, FieldKind, HashSet, Path,
};
use crate::ir::TypeCategory;

pub(super) fn handle_constraints(
    name: &str,
    action: &Action,
    ctx: &BTreeMap<String, i64>,
) -> Vec<Expr> {
    if action.activity.is_some() {
        return vec![];
    }
    action
        .fields
        .iter()
        .filter_map(|f| {
            let value = ctx.get(&format!("{name}.{}", f.name))?;
            Some(Expr::Binary(
                "==".into(),
                Box::new(Expr::Path(Path::simple(&f.name))),
                Box::new(Expr::Int(*value)),
            ))
        })
        .collect()
}

// Only unconditional blocks may contribute constraints to the parent.
// For indexed goals we also need a statically known traversal order.
fn direct<'a>(
    body: &'a Activity,
    steps: &mut Vec<(&'a str, &'a [Expr])>,
    extra: &mut Vec<Expr>,
) -> bool {
    let Activity::Sequence(stmts) = body;
    let mut ordered = true;
    for stmt in stmts {
        match super::peel_label(stmt).0 {
            St::Do(path) => steps.push((path.last(), &[])),
            St::DoConstrained {
                action,
                constraints,
            } => steps.push((action.last(), constraints)),
            St::Constraint(expr) => extra.push(expr.clone()),
            St::Block(body) => ordered &= direct(body, steps, extra),
            St::Parallel { branches, .. } => {
                for branch in branches {
                    ordered &= direct(branch, steps, extra);
                }
            }
            _ => ordered = false,
        }
    }
    ordered
}

impl Engine<'_> {
    pub(super) fn joint_problem(
        &self,
        parent: &Action,
        body: &Activity,
        handles: &[(String, String, String)],
    ) -> Option<(Action, Vec<Expr>)> {
        if handles.is_empty() {
            return None;
        }
        let mut steps = vec![];
        let mut extra = vec![];
        let ordered = direct(body, &mut steps, &mut extra);
        // An isolated inline constraint is already handled by the leaf
        // solver, including nested fields outside this scalar projection.
        if parent.constraints.is_empty() && extra.is_empty() {
            return None;
        }
        let mut joint = parent.clone();
        let mut leaves = BTreeMap::new();
        for (name, component, ty) in handles {
            let leaf = self.model.find_action(Some(component), ty)?;
            if leaf.activity.is_some() || parent.field(name)?.array.is_some() {
                continue;
            }
            let mut local = HashSet::new();
            for field in &leaf.fields {
                if field.kind != FieldKind::Rand
                    || field.category != TypeCategory::Scalar
                    || field.array.is_some()
                {
                    continue;
                }
                let mut qualified = field.clone();
                qualified.name = format!("{name}.{}", field.name);
                joint.fields.push(qualified);
                local.insert(field.name.clone());
            }
            if !local.is_empty() {
                leaves.insert(name.as_str(), (leaf, local));
            }
        }
        if leaves.is_empty() {
            return None;
        }
        let domains = solver::variables_for(self.model, &joint);
        for (name, (leaf, locals)) in &leaves {
            for c in &leaf.constraints {
                if !c.is_soft && !c.is_default && !c.is_disable && !c.is_forall {
                    extra.push(solver::prefix_paths(&c.expr, name, locals, &domains));
                }
            }
        }
        let mut visits = self.visits.clone();
        let mut indexed = ordered;
        for (name, constraints) in steps {
            let Some((leaf, locals)) = leaves.get(name) else {
                indexed = false;
                continue;
            };
            let qualify = |e| solver::prefix_paths(e, name, locals, &domains);
            extra.extend(constraints.iter().map(qualify));
            if let Some(goals) = self.goals {
                extra.extend(goals.get(&leaf.name).into_iter().flatten().map(qualify));
                if indexed {
                    let visit = visits.entry(leaf.name.clone()).or_default();
                    let key = format!("{}[{}]", leaf.name, *visit);
                    extra.extend(goals.get(&key).into_iter().flatten().map(qualify));
                    *visit += 1;
                }
            }
        }
        Some((joint, extra))
    }
}
