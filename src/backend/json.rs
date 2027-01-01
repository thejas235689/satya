//! JSON backend: a portable, tool-independent description of the solved
//! scenario. Any downstream harness — simulation, emulation or silicon —
//! can consume it.

use super::{json_escape, Backend, BackendOptions};
use crate::engine::{Scenario, StepMode};
use crate::error::PssResult;
use crate::ir::{FieldSig, Model};

pub struct JsonBackend;

impl Backend for JsonBackend {
    fn name(&self) -> &'static str {
        "json"
    }

    fn description(&self) -> &'static str {
        "Portable JSON scenario description"
    }

    fn emit(&self, model: &Model, scenario: &Scenario, _opts: &BackendOptions) -> PssResult<String> {
        // The declared width and signedness of each action's fields, so a value
        // is printed as its type reads it: a `bit[64]` holding
        // `0xFFFF_FFFF_FFFF_FFFF` is 18446744073709551615, not -1.
        let mut sigs: std::collections::HashMap<String, std::collections::HashMap<String, FieldSig>> =
            std::collections::HashMap::new();
        let mut s = String::new();
        s.push_str("{\n");
        s.push_str(&format!(
            "  \"generator\": \"satya\",\n  \"root_action\": \"{}\",\n",
            json_escape(&scenario.root_action)
        ));
        s.push_str(&format!(
            "  \"top_component\": {},\n",
            match &scenario.top_component {
                Some(t) => format!("\"{}\"", json_escape(t)),
                None => "null".to_string(),
            }
        ));
        s.push_str(&format!("  \"packages\": [{}],\n", model.packages.iter().map(|p| format!("\"{}\"", json_escape(p))).collect::<Vec<_>>().join(", ")));
        s.push_str(&format!("  \"step_count\": {},\n", scenario.steps.len()));
        s.push_str(&format!("  \"concrete_step_count\": {},\n", scenario.concrete_steps()));

        if !scenario.joins.is_empty() {
            s.push_str("  \"join_plans\": [\n");
            for (i, plan) in scenario.joins.iter().enumerate() {
                let branch_steps = plan.branch_steps.iter()
                    .map(|range| format!("[{}, {}]", range.start, range.end))
                    .collect::<Vec<_>>().join(", ");
                let count = plan.count.map_or_else(|| "null".into(), |n| n.to_string());
                let comma = if i + 1 < scenario.joins.len() { "," } else { "" };
                s.push_str(&format!(
                    "    {{\"group\": {}, \"policy\": \"{}\", \"count\": {}, \"selected_branches\": {:?}, \"branch_steps\": [{}], \"continuation_steps\": [{}, {}], \"evidence\": \"planning_only\"}}{}\n",
                    plan.group, plan.policy, count, plan.selected_branches, branch_steps,
                    plan.continuation_steps.start, plan.continuation_steps.end, comma
                ));
            }
            s.push_str("  ],\n");
        }

        s.push_str("  \"steps\": [\n");
        for (i, step) in scenario.steps.iter().enumerate() {
            s.push_str("    {\n");
            s.push_str(&format!("      \"index\": {},\n", step.index));
            s.push_str(&format!("      \"action\": \"{}\",\n", json_escape(&step.action)));
            s.push_str(&format!("      \"component\": \"{}\",\n", json_escape(&step.component)));
            s.push_str(&format!("      \"depth\": {},\n", step.depth));
            s.push_str(&format!("      \"mode\": \"{}\",\n", mode_str(step.mode)));
            s.push_str(&format!("      \"group\": {},\n", step.group));
            s.push_str(&format!("      \"unresolved\": {},\n", step.unresolved));
            s.push_str(&format!(
                "      \"constraints\": {{\"satisfied\": {}, \"total\": {}}},\n",
                step.satisfied, step.total
            ));
            if step.soft_total > 0 {
                s.push_str(&format!("      \"soft_preferences\": {{\"retained\": {}, \"total\": {}, \"method\": \"bounded_seeded_search\"}},\n",
                    step.soft_retained, step.soft_total));
            }
            for (label, entries) in [("unsatisfied_constraints", &step.unsatisfied),
                ("unevaluated_constraints", &step.unevaluated)] {
                let values = entries.iter().map(|e| format!("\"{}\"", json_escape(e)))
                    .collect::<Vec<_>>().join(", ");
                s.push_str(&format!("      \"{label}\": [{values}],\n"));
            }
            s.push_str("      \"flow\": [");
            for (j, fr) in step.flow.iter().enumerate() {
                let comma = if j + 1 < step.flow.len() { "," } else { "" };
                s.push_str(&format!(
                    "{{\"field\": \"{}\", \"direction\": \"{}\", \"type\": \"{}\", \"pool\": {}, \"object\": {}}}{}",
                    json_escape(&fr.field),
                    fr.direction,
                    json_escape(&fr.type_name),
                    match &fr.pool { Some(p) => format!("\"{}\"", json_escape(p)), None => "null".to_string() },
                    match fr.obj_id { Some(i) => i.to_string(), None => "null".to_string() },
                    comma
                ));
            }
            s.push_str("],\n");
            s.push_str("      \"claims\": [");
            for (j, c) in step.claims.iter().enumerate() {
                let comma = if j + 1 < step.claims.len() { "," } else { "" };
                s.push_str(&format!(
                    "{{\"resource\": \"{}\", \"instance\": {}, \"exclusive\": {}}}{}",
                    json_escape(&c.resource), c.instance, c.exclusive, comma
                ));
            }
            s.push_str("],\n");
            s.push_str("      \"fields\": {");
            if step.fields.is_empty() {
                s.push('}');
            } else {
                s.push('\n');
                let sig = sigs
                    .entry(step.action.clone())
                    .or_insert_with(|| model.field_signatures(&step.action));
                for (j, (k, v)) in step.fields.iter().enumerate() {
                    let comma = if j + 1 < step.fields.len() { "," } else { "" };
                    let text = match sig.get(k) {
                        Some(f) => f.render(*v),
                        None => v.to_string(),
                    };
                    s.push_str(&format!("        \"{}\": {}{}\n", json_escape(k), text, comma));
                }
                s.push_str("      }");
            }
            s.push(',');
            s.push('\n');
            s.push_str("      \"strings\": {");
            if step.strings.is_empty() {
                s.push('}');
            } else {
                s.push('\n');
                for (j, (k, v)) in step.strings.iter().enumerate() {
                    let comma = if j + 1 < step.strings.len() { "," } else { "" };
                    s.push_str(&format!(
                        "        \"{}\": \"{}\"{}\n",
                        json_escape(k),
                        json_escape(v),
                        comma
                    ));
                }
                s.push_str("      }");
            }
            s.push('\n');
            let comma = if i + 1 < scenario.steps.len() { "," } else { "" };
            s.push_str(&format!("    }}{}\n", comma));
        }
        s.push_str("  ],\n");

        // Counts are model-planning samples, not independently observed DUT
        // coverage. Report observed values/cross tuples as well as bin counts.
        s.push_str("  \"coverage\": [");
        for (i, point) in scenario.coverage.iter().enumerate() {
            if i > 0 { s.push_str(", "); }
            let values = point.values.iter().map(|(value, hits)|
                format!("{{\"value\": \"{}\", \"hits\": {}}}", json_escape(value), hits))
                .collect::<Vec<_>>().join(", ");
            let bins = point.bins.map_or_else(|| "null".to_string(), |(hit, total)|
                format!("{{\"hit\": {hit}, \"total\": {total}}}"));
            s.push_str(&format!("{{\"name\": \"{}\", \"values\": [{}], \"bins\": {}, \"evidence\": \"model_sample\"}}",
                json_escape(&point.name), values, bins));
        }
        s.push_str("],\n  \"monitor_hits\": [");
        for (i, (name, hits)) in scenario.monitor_hits.iter().enumerate() {
            if i > 0 { s.push_str(", "); }
            s.push_str(&format!("{{\"name\": \"{}\", \"hits\": {}, \"evidence\": \"model_sample\"}}",
                json_escape(name), hits));
        }
        s.push_str("],\n");
        s.push_str("  \"warnings\": [");
        if scenario.warnings.is_empty() {
            s.push(']');
        } else {
            s.push('\n');
            for (i, w) in scenario.warnings.iter().enumerate() {
                let comma = if i + 1 < scenario.warnings.len() { "," } else { "" };
                s.push_str(&format!("    \"{}\"{}\n", json_escape(w), comma));
            }
            s.push_str("  ]");
        }
        s.push('\n');
        s.push_str("}\n");
        Ok(s)
    }
}

fn mode_str(m: StepMode) -> &'static str {
    match m {
        StepMode::Sequential => "sequential",
        StepMode::Parallel => "parallel",
        StepMode::Schedule => "schedule",
        StepMode::Atomic => "atomic",
        StepMode::Select => "select",
    }
}
