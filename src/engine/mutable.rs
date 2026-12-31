//! Bounded PSS 3.1 9.1.6 solve-time mutable component scalar state.
//! No target-time mutation or shared/concurrent state is modeled.
use std::collections::BTreeMap;
use crate::ast::{ExecStmt, Expr};
use crate::ir::{Action, Field, Model};
use super::StepMode;

pub(super) struct Plan {
    fields: Vec<Field>,
    writes: Vec<(String, Expr)>,
}
impl Plan {
    pub(super) fn for_step(model: &Model, action: &Action, instance: &str,
                           mode: StepMode, group: u32) -> Result<Option<Self>, String> {
        let Some(comp) = action.owner.as_ref().and_then(|o| model.components.get(o)) else {
            return Ok(None);
        };
        if comp.mutable_fields.is_empty() { return Ok(None); }
        let bad = |reason: &str| format!("unsupported mutable component state in {}: {reason}", action.name);
        if mode != StepMode::Sequential || group != 0 || model.components.len() != 1
            || model.top.as_deref() != Some(instance) || !comp.subcomponents.is_empty() {
            return Err(bad("requires one root component and sequential leaves"));
        }
        let mut fields = Vec::new();
        for name in &comp.mutable_fields {
            let f = comp.fields.iter().find(|f| &f.name == name).ok_or_else(|| bad("missing field declaration"))?;
            fields.push(f.clone());
        }
        let mut writes = Vec::new();
        for block in &action.execs {
            if block.lang.is_some() || !block.body.trim().is_empty() && block.stmts.is_empty() {
                return Err(bad("target templates on a mutable component are not modeled"));
            }
            for stmt in &block.stmts {
                let ExecStmt::Assign(path, rhs) = stmt else {
                    return Err(bad("only direct scalar assignments in post_solve are modeled"));
                };
                let [head, name] = path.segments.as_slice() else {
                    return Err(bad("write must use comp.<mutable field>"));
                };
                if block.kind != "post_solve" || head != "comp" || !comp.mutable_fields.contains(name) {
                    return Err(bad("mutation is allowed only for a declared mutable field in post_solve"));
                }
                writes.push((path.segments.join("."), rhs.clone()));
            }
        }
        Ok(Some(Self { fields, writes }))
    }

    pub(super) fn bind(&self, model: &Model, action: &Action, globals: &BTreeMap<String, i64>,
                       pre: &mut BTreeMap<String, i64>) -> Result<(), String> {
        for field in &self.fields {
            let qualified = format!("comp.{}", field.name);
            let value = if let Some(v) = globals.get(&qualified).or_else(|| globals.get(&field.name)) {
                *v
            } else if let Some(init) = &field.init {
                init.eval_const(&|n| model.constants.get(n).copied())
                    .ok_or_else(|| format!("mutable field {} requires a constant initializer", field.name))?
            } else { 0 };
            if i32::try_from(value).is_err() {
                return Err(format!("mutable int {} initializer out of range", field.name));
            }
            pre.insert(qualified, value);
            if !action.fields.iter().any(|f| f.name == field.name) {
                pre.insert(field.name.clone(), value);
            }
        }
        Ok(())
    }

    pub(super) fn advance(&self, solved: &BTreeMap<String, i64>) -> Result<BTreeMap<String, i64>, String> {
        let mut working = solved.clone();
        let mut updates = BTreeMap::new();
        for (name, rhs) in &self.writes {
            let value = checked_expr(rhs, &working)
                .ok_or_else(|| format!("mutable int update for {name} is unknown, unsupported or out of range"))?;
            working.insert(name.clone(), value);
            updates.insert(name.clone(), value);
        }
        Ok(updates)
    }
}

// Accept only exact path reads and checked integer operations, not the
// permissive leaf-name fallback or unresolved foreign/target callbacks.
fn checked_expr(expr: &Expr, values: &BTreeMap<String, i64>) -> Option<i64> {
    let n = match expr {
        Expr::Int(n) => *n,
        Expr::Path(path) => *values.get(&path.segments.join("."))?,
        Expr::Unary(op, e) if op == "-" => checked_expr(e, values)?.checked_neg()?,
        Expr::Binary(op, l, r) => {
            let a = checked_expr(l, values)?;
            let b = checked_expr(r, values)?;
            match op.as_str() {
                "+" => a.checked_add(b)?,
                "-" => a.checked_sub(b)?,
                "*" => a.checked_mul(b)?,
                _ => return None,
            }
        }
        _ => return None,
    };
    i32::try_from(n).ok().map(i64::from)
}

// Reject direct target mutations of component data (immutable or mutable).
// A bare compatibility spelling is recognized only when no action field or
// local declaration competes for that name.
pub(super) fn target_component_write(comp: &crate::ir::Component, action: &Action) -> bool {
    fn writes(stmts: &[ExecStmt], comp: &crate::ir::Component, action: &Action, bare: bool) -> bool {
        let bare = bare && !stmts.iter().any(|s| matches!(s, ExecStmt::Decl { .. } | ExecStmt::RefDecl { .. }));
        stmts.iter().any(|stmt| match stmt {
            ExecStmt::Assign(path, _) => match path.segments.as_slice() {
                [head, name, ..] if head == "comp" => comp.fields.iter().any(|f| &f.name == name),
                [name] if bare => comp.fields.iter().any(|f| &f.name == name)
                    && !action.fields.iter().any(|f| &f.name == name),
                _ => false,
            },
            ExecStmt::If(_, a, b) => writes(a, comp, action, bare) || writes(b, comp, action, bare),
            ExecStmt::Repeat { body, .. } | ExecStmt::RepeatWhile { body, .. }
                | ExecStmt::Foreach { body, .. } => writes(body, comp, action, bare),
            ExecStmt::Match { arms, .. } => arms.iter().any(|(_, body)| writes(body, comp, action, bare)),
            _ => false,
        })
    }
    action.execs.iter().filter(|e| matches!(e.kind.as_str(), "body" | "run_start" | "run_end" | "post_body"))
        .any(|e| writes(&e.stmts, comp, action, true))
}
