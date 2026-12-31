//! Bounded sequential state-object planning (PSS 3.1 §§9.3.3, 12.5, 13.3).
//! Only direct scalar state fields on a single unambiguously bound pool of
//! the top component are supported here. Search is a dry numeric solve; no
//! speculative step, exec, coverage sample or pool write leaks into the trace.
use super::*;
use std::collections::{BTreeSet, VecDeque};

const MAX_INFER_DEPTH: usize = 4;
const MAX_INFER_SOLVES: usize = 128;
const CANDIDATE_SEEDS: u64 = 4;
type Values = BTreeMap<String, i64>;
type Plan = Vec<(Action, Values)>;

struct Ports<'a> {
    pool: usize,
    input: Vec<&'a Field>,
    output: Option<&'a Field>,
}

impl Engine<'_> {
    fn state_ports<'m>(&self, action: &'m Action, component: &str) -> Result<Option<Ports<'m>>, String> {
        let state_fields: Vec<_> = action.fields.iter().filter(|f|
            self.lookup_type(&f.type_name).is_some_and(|t| t.keyword == "state")).collect();
        if state_fields.is_empty() { return Ok(None); }
        // The existing generic pool collector does not distinguish repeated
        // hierarchical component instances. Never alias them for state.
        if self.model.top.as_deref() != Some(component) || action.owner.as_deref() != Some(component) {
            return Err("hierarchical state pool ownership is not modelled by this bounded planner".into());
        }
        let owner = self.model.component(component).ok_or("missing state pool owner")?;
        let mut selected = None;
        let mut input = Vec::new();
        let mut output = None;
        for f in state_fields {
            if !matches!(f.kind, FieldKind::Input | FieldKind::Output) {
                return Err(format!("state `{}` requires input/output flow fields (PSS 9.3.3), not {:?}", f.name, f.kind));
            }
            let ty = self.lookup_type(&f.type_name).ok_or("unknown state type")?;
            if f.array.is_some() || ty.fields.iter().any(|sf| sf.array.is_some() || !sf.is_numeric() || sf.type_name == "string") {
                return Err("only direct numeric/enum state fields, not arrays or nested payloads, are supported".into());
            }
            let target = format!("{}.{}", action.name, f.name);
            let possible: Vec<_> = owner.pools.iter().filter(|p| p.type_name == f.type_name).collect();
            let targeted: Vec<_> = owner.binds.iter().filter(|b| b.target.as_deref() == Some(&target)).collect();
            let wild: Vec<_> = owner.binds.iter().filter(|b| b.wildcard && possible.iter().any(|p| p.name == b.pool)).collect();
            let bound = if targeted.len() == 1 { Some(targeted[0].pool.as_str()) }
                else if targeted.is_empty() && wild.len() == 1 { Some(wild[0].pool.as_str()) }
                else { None };
            let bound = bound.ok_or_else(|| format!("state `{}` requires an unambiguous explicit pool bind", f.name))?;
            if self.pools.iter().filter(|p| p.name == bound).count() != 1 || !possible.iter().any(|p| p.name == bound && p.count.unwrap_or(1) == 1) {
                return Err(format!("state pool `{bound}` must be a unique single-slot pool of the declared state type"));
            }
            let i = self.port_pool(Some(action), f).filter(|&i| self.pools[i].name == bound)
                .ok_or_else(|| format!("state `{}` binding could not be resolved", f.name))?;
            if selected.is_some_and(|p| p != i) { return Err("multiple state pools in one action are not yet modelled".into()); }
            selected = Some(i);
            if f.kind == FieldKind::Input { input.push(f); }
            else if output.replace(f).is_some() { return Err("multiple writes to a state pool in one action are not modelled".into()); }
        }
        Ok(Some(Ports { pool: selected.unwrap(), input, output }))
    }

    fn state_illegal_path(action: &Action, ports: &Ports, expr: &Expr) -> bool {
        solver::any_path(expr, &|p| {
            let Some(name) = p.segments.first() else { return false };
            let port = ports.input.iter().copied().chain(ports.output).find(|f| &f.name == name);
            // prev exists only within the state declaration. `next` is not a
            // built-in; a named output field `next` itself remains legal.
            port.is_some() && p.segments.get(1).is_some_and(|s| s == "prev" || s == "next")
                || (name == "prev" && action.field(name).is_none())
        })
    }

    fn state_values(&self, ports: &Ports, current: Option<&Values>, bindings: &Values) -> Values {
        let mut known = self.globals.clone();
        known.extend(bindings.clone());
        for f in &ports.input {
            if let Some(current) = current {
                for (k,v) in current { known.insert(format!("{}.{}", f.name, k), *v); }
            } else {
                known.insert(format!("{}.initial", f.name), 1);
            }
        }
        if let Some(out) = ports.output {
            known.insert(format!("{}.initial", out.name), 0);
            if let Some(current) = current {
                // Exactly one history version, not recursive prev.prev or
                // any values from a different pool/port.
                for (k,v) in current.iter().filter(|(k,_)| !k.contains('.')) {
                    known.insert(format!("{}.prev.{}", out.name, k), *v);
                }
            }
        }
        known
    }

    fn state_payload(&self, field: &Field, values: &Values) -> Option<Values> {
        let ty = self.lookup_type(&field.type_name)?;
        let mut out = Values::new();
        for f in &ty.fields {
            let direct = format!("{}.{}", field.name, f.name);
            out.insert(f.name.clone(), *values.get(&direct)?);
            let prev = format!("{}.prev.{}", field.name, f.name);
            if let Some(v) = values.get(&prev) { out.insert(format!("prev.{}", f.name), *v); }
        }
        Some(out)
    }

    fn state_solve(&self, action: &Action, extra: &[Expr], known: &Values, seed: u64) -> Option<Values> {
        let r = solver::solve_with(self.model, action, seed, extra, known);
        if r.satisfied != r.total || !r.unsupported.is_empty() || !r.unevaluated.is_empty() {
            return None;
        }
        let mut values = r.assignment.values;
        values.extend(known.clone());
        if !solver::state_constraints_hold(self.model, action, seed, extra, known, &values) { return None; }
        Some(values)
    }

    /// Initial state is a real chosen payload, not a synthetic executed action.
    fn state_initial(&self, action: &Action, field: &Field, seed: u64) -> Option<Values> {
        let mut fixture = action.clone();
        let mut port = field.clone(); port.kind = FieldKind::Input;
        fixture.fields = vec![port];
        fixture.constraints.clear(); fixture.execs.clear(); fixture.covergroup_instances.clear();
        let mut known = self.globals.clone();
        known.insert(format!("{}.initial", field.name), 1);
        let solved = self.state_solve(&fixture, &[], &known, seed)?;
        self.state_payload(field, &solved)
    }

    fn install_initial(&mut self, action: &Action, field: &Field, initial: &Values) -> bool {
        let values: Values = initial.iter().map(|(k,v)| (format!("{}.{}", field.name, k), *v)).collect();
        let saved = self.exec_action.replace(action.clone());
        let rec = self.allocate(field, &values);
        self.exec_action = saved;
        rec.obj_id == Some(0) && rec.pool.is_some()
    }

    /// Search transitions without recording speculative executions. Each edge
    /// is an actual legal output action assignment and is replayed exactly.
    fn infer_state_path(&self, action: &Action, component: &str, ports: &Ports,
        initial: &Values, extra: &[Expr], bindings: &Values, seed: u64) -> Option<(Plan, Values)> {
        let mut candidates: Vec<_> = self.model.actions.values().filter(|a|
            a.name != action.name && a.owner == action.owner && !a.is_abstract && a.activity.is_none()
            && a.execs.iter().all(|e| e.kind == "body")
            && a.fields.iter().all(|f| !f.kind.is_flow() || self.lookup_type(&f.type_name).is_some_and(|t| t.keyword == "state"))
            && !a.fields.iter().any(|f| matches!(f.kind, FieldKind::Lock | FieldKind::Share))
        ).filter_map(|a| {
            let p = self.state_ports(a, component).ok().flatten()?;
            if p.pool != ports.pool || p.output.is_none() || a.constraints.iter().any(|c| Self::state_illegal_path(a, &p, &c.expr)) { return None; }
            Some(a)
        }).collect();
        candidates.sort_by(|a,b| a.name.cmp(&b.name));
        candidates.dedup_by(|a,b| a.name == b.name);
        let mut q = VecDeque::new();
        q.push_back((initial.clone(), Plan::new()));
        let mut seen = BTreeSet::new();
        seen.insert(initial.clone());
        let mut attempts = 0;
        while let Some((current, plan)) = q.pop_front() {
            if attempts >= MAX_INFER_SOLVES { break; }
            attempts += 1;
            if let Some(v) = self.state_solve(action, extra, &self.state_values(ports, Some(&current), bindings), seed) {
                return Some((plan, v));
            }
            if plan.len() >= MAX_INFER_DEPTH { continue; }
            for candidate in &candidates {
                let p = self.state_ports(candidate, component).ok().flatten()?;
                let out = p.output?;
                for offset in 0..CANDIDATE_SEEDS {
                    if attempts >= MAX_INFER_SOLVES { return None; }
                    attempts += 1;
                    let b = self.state_values(&p, Some(&current), &Values::new());
                    let Some(v) = self.state_solve(candidate, &[], &b, seed.wrapping_add(offset)) else { continue };
                    let Some(next) = self.state_payload(out, &v) else { continue };
                    if !seen.insert(next.clone()) { continue; }
                    let mut path = plan.clone();
                    path.push(((*candidate).clone(), v));
                    q.push_back((next, path));
                }
            }
        }
        None
    }

    pub(super) fn prepare_state(&mut self, action: &Action, component: &str, depth: usize,
        mode: StepMode, group: u32, extra: &[Expr], bindings: &Values) -> Result<Option<Values>, String> {
        let Some(ports) = self.state_ports(action, component)? else { return Ok(None) };
        if self.native.is_some() { return Err("native state-object execution not yet supported".into()); }
        let concurrent_read = mode == StepMode::Parallel && ports.output.is_none()
            && self.state_read_groups.contains(&group);
        if (mode != StepMode::Sequential || group != 0) && !concurrent_read {
            return Err("parallel/scheduled state ownership not yet supported except simple read-only join_all groups".into());
        }
        if concurrent_read && self.pools[ports.pool].instances.is_empty() {
            return Err("concurrent state reads require a committed or initialized state before the group".into());
        }
        if action.fields.iter().any(|f| (f.kind.is_flow() && !self.lookup_type(&f.type_name).is_some_and(|t| t.keyword == "state"))
            || matches!(f.kind, FieldKind::Lock | FieldKind::Share)) {
            return Err("mixed state/non-state flow objects and resource claims are not yet modelled transactionally".into());
        }
        if action.activity.is_some() || action.execs.iter().any(|e| e.kind == "pre_solve") {
            return Err("state planning supports leaf actions without pre_solve side effects".into());
        }
        if action.constraints.iter().any(|c| Self::state_illegal_path(action,&ports,&c.expr)) || extra.iter().any(|e| Self::state_illegal_path(action,&ports,e)) {
            return Err("state prev can be used only within a state type; next is not a built-in state reference (PSS 9.3.3)".into());
        }
        let seed = self.seed ^ self.steps.len() as u64;
        if self.pools[ports.pool].instances.is_empty() {
            let f = ports.input.first().copied().or(ports.output).unwrap();
            // A first read may jointly solve the implicit initial object with
            // its demand. This avoids inventing a needless transition when
            // the legal initial state already satisfies that demand.
            let joint = if ports.output.is_none() && ports.input.len() == 1 {
                self.state_solve(action, extra, &self.state_values(&ports, None, bindings), seed)
                    .and_then(|v| self.state_payload(f, &v))
            } else { None };
            let initial = joint.or_else(|| self.state_initial(action, f, seed))
                .ok_or("cannot solve the initial state payload")?;
            if !self.install_initial(action, f, &initial) { return Err("cannot allocate state initial slot".into()); }
        }
        let initial = self.pools[ports.pool].instances[0].values.clone();
        if let Some(v) = self.state_solve(action, extra, &self.state_values(&ports, Some(&initial), bindings), seed) {
            return Ok(Some(v));
        }
        if concurrent_read {
            return Err("concurrent state reader demand does not match the pre-existing state; no transition inserted inside parallel group".into());
        }
        if self.state_replaying { return Err("inferred state assignment failed replay".into()); }
        let (plan, value) = self.infer_state_path(action, component, &ports, &initial, extra, bindings, seed)
            .ok_or("state transition not found within 4 actions / 128 numeric solves; scenario incomplete, not a proof of impossibility")?;
        let saved_label = self.current_label.take();
        let saved_replicated = std::mem::replace(&mut self.current_replicated, false);
        self.state_replaying = true;
        let mut ok = true;
        for (candidate, fixed) in &plan {
            let before = self.steps.len();
            self.record_step(candidate, component.into(), depth, StepMode::Sequential, 0, &[], fixed);
            if self.steps.len() != before + 1 || self.steps[before].unresolved { ok = false; break; }
        }
        self.state_replaying = false;
        self.current_label = saved_label;
        self.current_replicated = saved_replicated;
        if !ok { return Err("inferred state path failed checked replay".into()); }
        Ok(Some(value))
    }
}
