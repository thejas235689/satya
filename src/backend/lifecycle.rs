//! Pre-generation lifecycle for a bounded single implicit C execution context.
//! PSS 3.1 20.1.2 and 20.1.5 require all global phases outside the body.
use crate::ast::{ExecBlock, ExecStmt, Expr};
use crate::engine::{Scenario, StepMode};
use crate::error::{PssError, PssResult};
use crate::ir::{Action, FieldKind, Model};

#[derive(Default)]
pub(super) struct Lifecycle { pub start: String, pub end: String }

fn is_phase(block: &ExecBlock) -> bool {
    matches!(block.kind.as_str(), "run_start" | "run_end")
}

pub(super) fn plan(model: &Model, scenario: &Scenario) -> PssResult<Lifecycle> {
    let any = model.components.values().any(|c| c.execs.iter().any(is_phase))
        || model.actions.values().any(|a| a.execs.iter().any(is_phase));
    if !any { return Ok(Lifecycle::default()); }
    let bad = |reason: &str| PssError::plain(format!("unsupported C target lifecycle: {reason}"));
    let [step] = scenario.steps.as_slice() else { return Err(bad("requires a single root leaf")); };
    if step.unresolved || step.mode != StepMode::Sequential || step.action != scenario.root_action
        || step.depth != 0 || step.group != 0 || !step.flow.is_empty() || !step.claims.is_empty()
        || model.components.len() != 1 || model.components.values().any(|c|
            !c.subcomponents.is_empty() || c.base.is_some()) {
        return Err(bad("requires one root leaf with implicit executor and no flow/resource lifecycle"));
    }
    let action = model.action(&step.action).ok_or_else(|| bad("unresolved root action"))?;
    if action.activity.is_some() || action.base.is_some() {
        return Err(bad("compound/inherited action lifecycle is not modeled"));
    }
    if scenario.warnings.iter().any(|w| !w.starts_with("unsupported target lifecycle"))
        || step.total != step.satisfied || !step.unevaluated.is_empty() || !step.unsatisfied.is_empty() {
        return Err(bad("scenario solve did not produce checked evidence"));
    }
    let root = model.components.values().next().expect("single component validated");
    let mut phases = Lifecycle::default();
    // Both phase kinds visit active component blocks before action blocks
    // (20.1.5.1); one root component eliminates hierarchy/executor ambiguity.
    for (block, owner) in root.execs.iter().filter(|b| is_phase(b)).map(|b| (b, None))
        .chain(action.execs.iter().filter(|b| is_phase(b)).map(|b| (b, Some(action)))) {
        let out = if block.kind == "run_start" { &mut phases.start } else { &mut phases.end };
        out.push_str(&format!("    /* {} */\n", block.kind));
        if let Some(lang) = &block.lang {
            if !lang.eq_ignore_ascii_case("C") || block.body.contains("{{")
                || block.body.contains("{%") {
                return Err(bad("requires a plain C target template without substitutions"));
            }
            out.push_str("    {\n");
            out.push_str(&block.body);
            out.push_str("\n    }\n");
        } else {
            for stmt in &block.stmts {
                // The generated step's struct lives across both phases and
                // the body. Restrict writes to one plain int instance field
                // with a checked literal RHS; no arbitrary portable lowering.
                if let ExecStmt::Assign(path, Expr::Int(value)) = stmt {
                    let field = scalar_field(owner, path.segments.as_slice())
                        .ok_or_else(|| bad("phase writes require a plain int action field"))?;
                    if i32::try_from(*value).is_err() {
                        return Err(bad("phase assignment outside int32 range"));
                    }
                    out.push_str(&format!("        s{}.{} = {};\n", step.index,
                        super::c::c_name(field), value));
                    continue;
                }
                let ExecStmt::Call(name, args) = stmt else {
                    return Err(bad("portable phase supports literal message calls and constant int field assignments only"));
                };
                if !matches!(name.as_str(), "message" | "std_pkg::message") {
                    return Err(bad("portable phase supports literal message calls and constant int field assignments only"));
                }
                let args = match args.as_slice() {
                    [Expr::Path(level), rest @ ..] if level.last() == "NONE" => rest,
                    rest => rest,
                };
                match args {
                    [Expr::Str(text)] if !text.contains('%') && !text.contains('\0') => {
                        out.push_str(&format!("        puts(\"{}\");\n", c_literal(text)));
                    }
                    [Expr::Str(text), Expr::Path(path)] if !text.contains('\0')
                        && text.matches('%').count() == 1 && text.contains("%d") => {
                        let field = scalar_field(owner, path.segments.as_slice())
                            .ok_or_else(|| bad("formatted phase message requires a plain int action field"))?;
                        let text = text.replace("%d", "%lld");
                        out.push_str(&format!("        printf(\"{}\\n\", (long long)s{}.{});\n",
                            c_literal(&text), step.index, super::c::c_name(field)));
                    }
                    _ => return Err(bad("requires a literal message, optionally with one %d and plain int field")),
                }
            }
        }
    }
    Ok(phases)
}

fn scalar_field<'a>(owner: Option<&'a Action>, path: &[String]) -> Option<&'a str> {
    let [name] = path else { return None; };
    let field = owner?.field(name)?;
    (field.kind == FieldKind::Plain && field.type_name == "int"
        && field.bits.is_none() && field.array.is_none()).then_some(field.name.as_str())
}

fn c_literal(text: &str) -> String {
    text.bytes().map(|b| match b {
        b'\\' => "\\\\".into(),
        b'"' => "\\\"".into(),
        b' '..=b'~' => (b as char).to_string(),
        _ => format!("\\{:03o}", b),
    }).collect()
}
