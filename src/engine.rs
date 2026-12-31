//! The scenario engine: walks an action's activity graph, resolves each `do`
//! into a concrete action instance, solves its constraints, allocates flow
//! objects from pools, arbitrates resource claims, and records an executable
//! schedule.
//!
//! This is the "system-level coordination" half of Satya: the schedule it
//! produces is backend-agnostic and can be replayed on a simulator, an
//! emulator, a host processor (native C), or post-silicon hardware.

mod text;
mod inference;
mod state;
mod lookahead;

mod mutable;

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ast::{Activity, ActivityStmt, Covergroup, ExecStmt, Expr, JoinSpec, MonStmt, Path};
use crate::ir::{Action, Field, FieldKind, Model};
use crate::solver::{self, Env};

const MAX_NESTING: usize = 64;
const MAX_REPEAT: i64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepMode {
    Sequential,
    Parallel,
    Schedule,
    Atomic,
    Select,
}

impl StepMode {
    pub fn label(self) -> &'static str {
        match self {
            StepMode::Sequential => "seq",
            StepMode::Parallel => "parallel",
            StepMode::Schedule => "schedule",
            StepMode::Atomic => "atomic",
            StepMode::Select => "select",
        }
    }
}

/// The width of the IEEE-754 word a floating-point value is stored in. The
/// engine carries every float as a binary64 image; a `float32` attribute stores
/// the binary32 image instead (PSS 6.1.1, `float_pkg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatKind {
    F32,
    F64,
}

/// Which collection family a field's declared type belongs to (PSS 7.9). The
/// engine's value model is a flat `i64` map, so the *storage discipline* — and
/// not the storage itself — is what distinguishes the four families:
///
/// * an array or list numbers its elements `0..size-1`;
/// * a set numbers its elements too, but a repeated value is stored once
///   (PSS 4.8.2, 7.9.5);
/// * a map stores an entry at `<name>[<key>]` and its size counts distinct
///   keys, so it is never positional.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollKind {
    /// Not a collection, or a collection with no special semantics.
    Other,
    Array,
    List,
    Set,
    Map,
}

/// A flow object allocated to (or consumed by) a step.
#[derive(Debug, Clone)]
pub struct FlowRecord {
    pub field: String,
    /// `"output"` or `"input"`.
    pub direction: &'static str,
    pub type_name: String,
    pub pool: Option<String>,
    pub obj_id: Option<usize>,
    /// Base address assigned from the model's address space, if any.
    pub addr: Option<i64>,
}

/// One sampled coverpoint or cross (PSS 18.3, 18.4).
#[derive(Debug, Clone)]
pub struct CoveragePoint {
    /// `covergroup.label`, or `covergroup.<expr>` when unlabelled.
    pub name: String,
    /// Observed value (or value tuple, for a cross) -> hit count.
    pub values: Vec<(String, usize)>,
    /// `(bins hit, bins declared)` when the coverpoint declared explicit bins.
    pub bins: Option<(usize, usize)>,
}

/// A resource claim made by a step (`lock` or `share`).
#[derive(Debug, Clone)]
pub struct Claim {
    pub resource: String,
    pub instance: usize,
    pub exclusive: bool,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub index: usize,
    pub action: String,
    /// Dotted path of the component that owns this step, e.g. `pss_top.IP_A_c`.
    pub component: String,
    pub depth: usize,
    pub mode: StepMode,
    /// Parallel/schedule/select group id (0 when not grouped).
    pub group: u32,
    /// Label of the enclosing labelled activity statement, if any.
    pub label: Option<String>,
    /// True for the copies produced by `replicate` (PSS 12.5).
    pub replicated: bool,
    /// Solved values for the action's numeric leaf fields.
    pub fields: Vec<(String, i64)>,
    /// String-valued fields (PSS 7.2), which have no numeric value.
    pub strings: Vec<(String, String)>,
    pub satisfied: usize,
    pub total: usize,
    /// Prioritized preferences retained by the bounded seeded solver.
    pub soft_retained: usize,
    pub soft_total: usize,
    /// Constraints the solver could not evaluate or satisfy (for diagnosis).
    pub unsatisfied: Vec<String>,
    /// Constraints the solver could not evaluate; not counted in `total`.
    pub unevaluated: Vec<String>,
    /// Flow objects produced or consumed by this step.
    pub flow: Vec<FlowRecord>,
    /// Resource claims held by this step.
    pub claims: Vec<Claim>,
    /// True when the action could not be resolved in the model.
    pub unresolved: bool,
}

/// Planning evidence only; an executable backend must realize the wait policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinDependency {
    pub group: u32,
    pub policy: &'static str,
    /// Solved count for first/select when available.
    pub count: Option<i64>,
    /// Zero-based branch indices whose completion gates the continuation.
    /// Runtime join_first has no statically selected branches.
    pub selected_branches: Vec<usize>,
    pub branch_steps: Vec<std::ops::Range<usize>>,
    pub continuation_steps: std::ops::Range<usize>,
}

#[derive(Debug, Clone)]
pub struct Scenario {
    pub root_action: String,
    pub top_component: Option<String>,
    pub steps: Vec<Step>,
    pub joins: Vec<JoinDependency>,
    pub warnings: Vec<String>,
    /// Sampled coverpoints and crosses.
    pub coverage: Vec<CoveragePoint>,
    /// Behavioral coverage: how many times each monitor matched (PSS 19.2).
    /// A `cover <monitor>;` reports a hit even with no covergroup.
    pub monitor_hits: Vec<(String, usize)>,
    /// Text emitted by the standard library's messaging functions.
    pub messages: Vec<String>,
    /// Pools after execution: name, element type, and allocated object count.
    pub pools: Vec<(String, String, usize)>,
    /// Address regions the model declared.
    pub addr_regions: Vec<(String, i64, i64)>,
}

impl Scenario {
    pub fn concrete_steps(&self) -> usize {
        self.steps.iter().filter(|s| !s.unresolved).count()
    }
}

#[derive(Debug, Clone)]
struct FlowObj {
    values: BTreeMap<String, i64>,
    addr: Option<i64>,
}

#[derive(Debug, Clone)]
struct ProducedFlow {
    record: FlowRecord,
    object: std::rc::Rc<FlowObj>,
    used: bool,
}

#[derive(Debug, Clone)]
struct PoolState {
    name: String,
    type_name: String,
    capacity: Option<i64>,
    instances: Vec<std::rc::Rc<FlowObj>>,
    /// Index of the next object to hand out for an `input`.
    read_cursor: usize,
}

#[derive(Debug, Clone)]
struct ResourceState {
    capacity: usize,
    next: usize,
}

#[derive(Clone)]
enum ExecBinding {
    Scalar,
    Reference {
        ty: String,
        /// Instance segments relative to the top component, not its type name.
        instance: Option<Vec<String>>,
    },
}

struct Engine<'a> {
    // Only campaign generation requests executable, checked branch plans.
    goals: Option<&'a BTreeMap<String, Vec<Expr>>>,
    visits: BTreeMap<String, usize>,
    model: &'a Model,
    native: Option<crate::native_exec::Runtime>,
    seed: u64,
    steps: Vec<Step>,
    warnings: Vec<String>,
    /// Action handles in scope, innermost last: `(name, component, action)`.
    /// An activity may traverse a handle (`xfer0;`, `xfers[i];`) rather than an
    /// action name, so the name has to be resolved against the enclosing
    /// action's declarations before falling back to an unresolved step.
    handle_scopes: Vec<Vec<(String, String, String)>>,
    /// Names declared by `ExecStmt::Decl` in each enclosing exec block, with the
    /// value they shadowed. Restored when the block ends, so a local never
    /// leaks into the component field of the same name.
    decl_scopes: Vec<Vec<(String, Option<i64>)>>,
    exec_bindings: Vec<HashMap<String, ExecBinding>>,
    in_component_init: bool,
    /// Action-handle *arrays* in scope, innermost last: `(name, bound)` for a
    /// field like `c::t xs[2];`. Such a field has a declared extent but no
    /// `.size` entry (the solver records sizes only for arrays it owns), so
    /// `foreach (xs[i])` needs the declared bound to iterate at all.
    handle_array_scopes: Vec<Vec<(String, i64)>>,
    group_counter: u32,
    /// Concrete direct leaves from distinct branches of an explicit parallel group.
    overlap_starts: Vec<Vec<usize>>,
    joins: Vec<JoinDependency>,
    pools: Vec<PoolState>,
    /// Element type -> the pool a static `bind <pool> *;` names, so an
    /// allocation of that type comes from that pool (PSS 14.3, Syntax 52).
    pool_binds: HashMap<String, String>,
    /// Do not recurse into the search while replaying a dry state plan.
    state_replaying: bool,
    /// Simple join_all groups whose pre-existing state may be read concurrently.
    state_read_groups: HashSet<u32>,
    resources: HashMap<String, ResourceState>,
    /// Bump cursors over the model's address regions.
    addr_cursors: Vec<(i64, i64)>,
    /// Label of the labelled activity statement being walked, if any.
    current_label: Option<String>,
    /// Set while walking the copies of a `replicate` statement.
    current_replicated: bool,
    /// Flow objects produced by preceding steps, with their realized values.
    flow_produced: HashMap<String, Vec<ProducedFlow>>,
    /// Identity counter for flow objects that are not bound to a pool.
    flow_seq: usize,
    /// True while walking the body of a `cover` statement.
    in_cover: bool,
    /// The action whose `exec` block is running, so `randomize` can re-solve it.
    exec_action: Option<crate::ir::Action>,
    /// `symbol` fragments declared in the body of each enclosing action,
    /// innermost last. A symbol traversal resolves against these first, then
    /// against the component's symbols (PSS Annex B.2, Syntax 53).
    symbol_scopes: Vec<HashMap<String, crate::ast::Activity>>,
    /// `override` statements in the body of each enclosing action, innermost
    /// last (PSS 20.5.1, LRM Example 226).
    override_scopes: Vec<Vec<crate::ast::OverrideDecl>>,
    /// The component whose `exec` block is running, so an unqualified function
    /// name is resolved against that component's imports (PSS 22.2).
    exec_component: Option<String>,
    /// Next address-handle index (PSS 24.10.3).
    handle_seq: i64,
    /// Bump pointer for address claims, per region (PSS 24.8).
    claim_cursor: Vec<i64>,
    nonallocatable_regions: HashSet<usize>,
    /// The value a `return` produced inside a user function (PSS 22.1).
    ret_value: Option<i64>,
    /// Count requested foreign implementations that could not run at solve time.
    unavailable_foreign_calls: usize,
    /// String-valued variables (PSS 7.2). Numeric solving is untouched; strings
    /// are carried alongside, because a `string` has no numeric value.
    strings: BTreeMap<String, String>,
    /// Text emitted by the standard library's messaging functions.
    messages: Vec<String>,
    /// Values established by component `init_down`/`init_up` blocks, visible to
    /// the whole scenario (PSS 22.1).
    globals: BTreeMap<String, i64>,
    /// Coverpoint name -> observed value -> hit count.
    coverage: BTreeMap<String, BTreeMap<String, usize>>,
    /// Monitor name -> number of successful matches.
    monitor_hits: BTreeMap<String, usize>,
    /// Declared bins per coverpoint, for coverage against the declaration.
    coverage_bins: BTreeMap<String, Vec<Vec<i64>>>,
}

/// The replacement an override list names for `action` traversed at
/// `full_path`, if any (PSS 20.5.1). A `type A with B;` item matches by action
/// name; an `instance p with B;` item matches the handle path.
fn match_override(
    list: &[crate::ast::OverrideDecl],
    full_path: &str,
    action: &str,
) -> Option<String> {
    for ov in list {
        let hit = match &ov.instance {
            Some(inst) => inst == full_path || full_path.ends_with(&format!(".{}", inst)),
            None => ov.from == action,
        };
        if hit {
            return Some(ov.to.clone());
        }
    }
    None
}

/// The values a `with` clause suggests for `key`: the constant it is compared
/// against and that constant's neighbours, plus the bounds of a range and the
/// members of a set. Used to pick a value for a local the solver has no domain
/// for (see `Engine::randomize_local`).
fn clause_candidates(
    e: &Expr,
    key: &str,
    ctx: &BTreeMap<String, i64>,
    model: &Model,
    seed: u64,
    out: &mut Vec<i64>,
) {
    let is_key = |x: &Expr| matches!(x, Expr::Path(p) if p.segments.join(".") == key);
    match e {
        Expr::Binary(_, l, r) => {
            if is_key(l) {
                if let Some(v) = eval_value(r, ctx, model, seed) {
                    out.extend([v - 1, v, v + 1]);
                }
            }
            if is_key(r) {
                if let Some(v) = eval_value(l, ctx, model, seed) {
                    out.extend([v - 1, v, v + 1]);
                }
            }
            clause_candidates(l, key, ctx, model, seed, out);
            clause_candidates(r, key, ctx, model, seed, out);
        }
        Expr::InRange(sub, lo, hi) => {
            if is_key(sub) {
                if let (Some(lo), Some(hi)) = (
                    eval_value(lo, ctx, model, seed),
                    eval_value(hi, ctx, model, seed),
                ) {
                    out.extend([lo, hi, lo + (hi - lo) / 2]);
                }
            }
            clause_candidates(sub, key, ctx, model, seed, out);
        }
        Expr::InSet(sub, items) => {
            if is_key(sub) {
                for i in items {
                    if let Some(v) = eval_value(i, ctx, model, seed) {
                        out.push(v);
                    }
                }
            }
            clause_candidates(sub, key, ctx, model, seed, out);
        }
        Expr::Unary(_, inner) => clause_candidates(inner, key, ctx, model, seed, out),
        Expr::Cast(_, inner) => clause_candidates(inner, key, ctx, model, seed, out),
        _ => {}
    }
}

/// Peel any `Labeled` wrappers off a statement, returning the inner statement
/// and the outermost label.
fn peel_label(stmt: &ActivityStmt) -> (&ActivityStmt, Option<&str>) {
    match stmt {
        ActivityStmt::Labeled { label, stmt } => (stmt, Some(label.as_str())),
        other => (other, None),
    }
}

/// The values a `bins` declaration covers: a single value, a `lo..hi` range, or
/// a `{ ... }` list of those (PSS 18.3).
fn bin_values(e: &Expr, ctx: &BTreeMap<String, i64>, model: &Model, seed: u64) -> Vec<i64> {
    match e {
        Expr::List(items) => items
            .iter()
            .flat_map(|i| bin_values(i, ctx, model, seed))
            .collect(),
        Expr::InRange(_, lo, hi) => {
            let lo = eval_value(lo, ctx, model, seed);
            let hi = eval_value(hi, ctx, model, seed);
            match (lo, hi) {
                (Some(lo), Some(hi)) if hi >= lo && hi - lo < 4096 => (lo..=hi).collect(),
                _ => Vec::new(),
            }
        }
        other => eval_value(other, ctx, model, seed).into_iter().collect(),
    }
}

/// How an `exec` block finished, so control flow can propagate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Normal,
    Break,
    Continue,
    Return,
}

/// Largest iteration count for an `exec` loop, to bound a pathological model.
const MAX_EXEC_LOOP: i64 = 4096;

/// Largest collection an `exec` block may build, to bound a pathological model.
const MAX_LIST: i64 = 256;

/// The label of a top-level branch, if the branch is a labelled statement.
fn branch_label(branch: &Activity) -> Option<&str> {
    let Activity::Sequence(stmts) = branch;
    match stmts.as_slice() {
        [ActivityStmt::Labeled { label, .. }] => Some(label.as_str()),
        _ => None,
    }
}

/// Resolve sibling sequence constraints on direct branches of a schedule
/// block. A concrete serial order is a valid realization of a schedule when
/// there is no explicit parallel constraint on those branches (PSS 3.1 §13.2).
/// Named sub-activity scopes and cross-block/hierarchical constraints are
/// intentionally not handled by this bounded specialization.
fn ordered_direct_schedule(
    branches: &[Activity],
    stmts: &[ActivityStmt],
) -> Option<Result<Vec<usize>, &'static str>> {
    let mut names = Vec::new();
    for (index, branch) in branches.iter().enumerate() {
        let Activity::Sequence(stmts) = branch;
        let [stmt] = stmts.as_slice() else { return None };
        let (stmt, label) = peel_label(stmt);
        let path = match stmt {
            ActivityStmt::Do(path) | ActivityStmt::DoConstrained { action: path, .. } => path,
            _ => return None,
        };
        if let Some(label) = label {
            names.push((label, index));
        }
        if let [name] = path.segments.as_slice() {
            if Some(name.as_str()) != label {
                names.push((name.as_str(), index));
            }
        }
    }
    let mut edges = std::collections::BTreeSet::new();
    for stmt in stmts {
        let ActivityStmt::SchedConstraint { parallel, refs } = peel_label(stmt).0 else {
            continue;
        };
        let mut indices = Vec::new();
        for name in refs {
            let mut found = names.iter().filter(|(n, _)| *n == name.as_str());
            if let Some((_, index)) = found.next() {
                if found.next().is_some() {
                    return Some(Err("scheduling reference is traversed more than once"));
                }
                indices.push(*index);
            }
        }
        if indices.len() != refs.len() || indices.len() < 2 {
            continue;
        }
        if *parallel {
            // This branch-order specialization cannot start actions in lockstep.
            return None;
        }
        for pair in indices.windows(2) {
            edges.insert((pair[0], pair[1]));
        }
    }
    if edges.is_empty() {
        return None;
    }
    let mut degree = vec![0; branches.len()];
    for &(_, end) in &edges {
        degree[end] += 1;
    }
    let mut ready: std::collections::BTreeSet<_> =
        (0..branches.len()).filter(|&i| degree[i] == 0).collect();
    let mut order = Vec::with_capacity(branches.len());
    while let Some(i) = ready.pop_first() {
        order.push(i);
        for &(_, after) in edges.range((i, 0)..=(i, usize::MAX)) {
            degree[after] -= 1;
            if degree[after] == 0 {
                ready.insert(after);
            }
        }
    }
    Some(if order.len() == branches.len() {
        Ok(order)
    } else {
        Err("cyclic sequence constraints in schedule block")
    })
}

/// Run a scenario rooted at `root_action`.
pub fn run_scenario(model: &Model, root_action: &str, seed: u64) -> Scenario {
    run_scenario_impl(model, root_action, seed, false, None).0
}

/// Opt-in realization of the bounded language-neutral procedural subset.
pub fn run_native_scenario(model: &Model, root_action: &str, seed: u64) -> (Scenario, Option<String>) {
    run_scenario_impl(model, root_action, seed, true, None)
}

pub(crate) fn plan_campaign(model: &Model, root: &str, seed: u64,
    goals: &BTreeMap<String, Vec<Expr>>) -> Scenario {
    run_scenario_impl(model, root, seed, false, Some(goals)).0
}

fn run_scenario_impl(model: &Model, root_action: &str, seed: u64, native: bool,
    goals: Option<&BTreeMap<String, Vec<Expr>>>)
    -> (Scenario, Option<String>)
{
    let top = model.top.clone();
    let mut eng = Engine {
        goals,
        visits: BTreeMap::new(),
        model,
        native: native.then(crate::native_exec::Runtime::new),
        seed,
        steps: Vec::new(),
        warnings: Vec::new(),
        handle_scopes: Vec::new(),
        decl_scopes: Vec::new(),
        exec_bindings: Vec::new(),
        in_component_init: false,
        handle_array_scopes: Vec::new(),
        group_counter: 0,
        overlap_starts: Vec::new(),
        joins: Vec::new(),
        pools: Vec::new(),
        pool_binds: HashMap::new(),
        state_replaying: false,
        state_read_groups: HashSet::new(),
        resources: HashMap::new(),
        addr_cursors: model
            .addr_regions
            .iter()
            .map(|r| (r.base, r.base.checked_add(r.size).unwrap_or(r.base)))
            .collect(),
        current_label: None,
        current_replicated: false,
        flow_produced: HashMap::new(),
        flow_seq: 0,
        in_cover: false,
        messages: Vec::new(),
        globals: BTreeMap::new(),
        exec_action: None,
        symbol_scopes: Vec::new(),
        override_scopes: Vec::new(),
        exec_component: None,
        handle_seq: 0,
        claim_cursor: Vec::new(),
        nonallocatable_regions: HashSet::new(),
        ret_value: None,
        unavailable_foreign_calls: 0,
        strings: BTreeMap::new(),
        coverage: BTreeMap::new(),
        monitor_hits: BTreeMap::new(),
        coverage_bins: BTreeMap::new(),
    };
    if let Some(t) = &top {
        let (pools, binds) = collect_pools(model, t);
        eng.pools = pools;
        eng.pool_binds = binds;
        eng.resources = collect_resources(model, t);
        // A resource's capacity comes from its pool: `pool [4] core_r` provides
        // four instances. `claim` used a hard default of 1, so every exclusive
        // claim landed on instance 0 and a 4-instance pool gave two parallel
        // lockers the same one. This must follow `collect_resources`, which
        // replaces the map.
        for p in &eng.pools.clone() {
            let cap = p.capacity.unwrap_or(1).max(1) as usize;
            let e = eng.resources.entry(p.type_name.clone()).or_insert(ResourceState {
                capacity: cap,
                next: 0,
            });
            e.capacity = e.capacity.max(cap);
        }
    }
    // Component `init_down`/`init_up` blocks run before the root action's
    // `pre_solve`, `init_down` top-down and `init_up` bottom-up (PSS 22.1).
    if let Some(t) = &top {
        let mut visited = Vec::new();
        eng.in_component_init = true;
        eng.run_component_inits(t, &mut visited);
        eng.in_component_init = false;
    }

    let action = model.find_action(top.as_deref(), root_action).cloned();
    match action {
        Some(act) => {
            eng.walk_action(
                &act,
                top.clone().unwrap_or_default(),
                0,
                StepMode::Sequential,
                0,
                false,
            );
        }
        None => {
            eng.warnings
                .push(format!("root action `{}` not found in model", root_action));
        }
    }
    // Component-scope cover statements observe the completed scenario.
    if let Some(component) = top.as_ref().and_then(|t| model.components.get(t)) {
        for name in &component.covers {
            if let Some(m) = eng.find_monitor(Some(&component.name), name).cloned() {
                eng.monitor_hits.entry(m.name.clone()).or_default();
                eng.sample_monitor(&m);
            } else {
                eng.warnings.push(format!("unknown monitor `{name}` in component cover"));
            }
        }
    }
    let pools = eng
        .pools
        .iter()
        .map(|p| (p.name.clone(), p.type_name.clone(), p.instances.len()))
        .collect();
    let addr_regions = model
        .addr_regions
        .iter()
        .map(|r| (r.name.clone(), r.base, r.size))
        .collect();
    let coverage = eng
        .coverage
        .iter()
        .map(|(point, hits)| {
            let bins = eng.coverage_bins.get(point).map(|decl| {
                let hit = decl
                    .iter()
                    .filter(|allowed| {
                        hits.keys().any(|k| {
                            k.parse::<i64>()
                                .map(|v| allowed.contains(&v))
                                .unwrap_or(false)
                        })
                    })
                    .count();
                (hit, decl.len())
            });
            CoveragePoint {
                name: point.clone(),
                values: hits.iter().map(|(v, c)| (v.clone(), *c)).collect(),
                bins,
            }
        })
        .collect();
    let failure = eng.native.take().and_then(|rt| {
        rt.failure.or_else(|| {
            if let Some(warning) = eng.warnings.first() {
                Some(format!("runtime solve_fail: {warning}"))
            } else if eng.steps.iter().any(|step| step.unresolved) {
                Some("runtime solve_fail: scenario has an unresolved step".into())
            } else if rt.bodies == 0 {
                Some("runtime unsupported: no portable exec body was realized".into())
            } else {
                None
            }
        })
    });
    (Scenario {
        messages: eng.messages,
        coverage,
        monitor_hits: eng.monitor_hits.into_iter().collect(),
        root_action: root_action.to_string(),
        top_component: top,
        steps: eng.steps,
        joins: eng.joins,
        warnings: eng.warnings,
        pools,
        addr_regions,
    }, failure)
}

impl<'a> Engine<'a> {
    fn walk_action(
        &mut self,
        action: &Action,
        component: String,
        depth: usize,
        mode: StepMode,
        group: u32,
        record_self: bool,
    ) {
        if depth > MAX_NESTING {
            self.warnings.push("activity nesting limit reached".into());
            return;
        }
        let has_activity = action.activity.is_some();
        if let Some(rt) = &mut self.native {
            if rt.failure.is_some() { return; }
            if has_activity && !action.execs.is_empty() {
                rt.failure = Some(format!("runtime unsupported: exec blocks on compound action {}", action.name));
                return;
            }
        }
        if has_activity && !action.execs.is_empty() && action.owner.as_ref()
            .and_then(|owner| self.model.components.get(owner)).is_some_and(|c| !c.mutable_fields.is_empty()) {
            self.warnings.push(format!("unsupported mutable component exec on compound action {}", action.name));
            self.record_unresolved_step(&action.name, component, depth, mode, group);
            return;
        }
        if has_activity && action.execs.iter().any(|e| matches!(e.kind.as_str(), "run_start" | "run_end")) {
            self.warnings.push(format!("unsupported target lifecycle on compound action {}", action.name));
        }
        if !has_activity {
            self.record_step(action, component.clone(), depth, mode, group, &[], &BTreeMap::new());
            return;
        }
        if record_self {
            self.record_step(action, component.clone(), depth, mode, group, &[], &BTreeMap::new());
        }
        if let Some(act) = &action.activity {
            // A `bind` statement is declarative: it relates two action
            // instances of this activity whatever its position in the body
            // (PSS 12.3, Syntax 44), so the body is scanned for bindings before
            // it is walked and they are applied to the steps it produced.
            let binds = collect_binds(act);
            let first_step = self.steps.len();
            let steps_before = self.steps.len();
            let warns_before = self.warnings.len();
            // A composite action's own `exec` blocks run around its activity,
            // exactly as a leaf action's run around its solve (PSS 22.1). They
            // used to be skipped entirely: `record_step` is the only place
            // that ran execs, and a container never reaches it.
            let comp_name = component.clone();
            let mut pre: BTreeMap<String, i64> = BTreeMap::new();
            let has_pre = action.execs.iter().any(|e| e.kind == "pre_solve");
            if has_pre {
                self.exec_action = Some(action.clone());
                self.exec_component = Some(comp_name.clone());
                for e in action.execs.iter().filter(|e| e.kind == "pre_solve") {
                    self.exec_stmts(&e.stmts, &mut pre);
                }
            }
            // Solve the container action first so its random fields — a repeat
            // count, for instance — are available while walking the activity.
            let seed = self.seed ^ (depth as u64) ^ 0x5EED;
            let handles = self.handles_of(action, &component);
            let joint = self.joint_problem(action, act, &handles);
            let report = if let Some((joint_action, extra)) = &joint {
                solver::solve_with(self.model, joint_action, seed, extra, &pre)
            } else if has_pre {
                solver::solve_with(self.model, action, seed, &[], &pre)
            } else {
                solver::solve(self.model, action, seed)
            };
            if let Some(rt) = &mut self.native {
                if report.satisfied != report.total || !report.unsupported.is_empty() || !report.unevaluated.is_empty() {
                    rt.failure = Some(format!("runtime solve_fail: compound action {} has unsatisfied or unevaluated constraints", action.name));
                    return;
                }
            }
            if self.goals.is_some() && (report.satisfied != report.total
                || !report.unsupported.is_empty() || !report.unevaluated.is_empty()) {
                self.warnings.push(format!("compound solve failed: {}", action.name));
                return;
            }
            if self.native.is_none() && self.goals.is_none()
                && (report.satisfied != report.total || !report.unsupported.is_empty()
                    || !report.unevaluated.is_empty()) {
                self.warnings.push(format!("compound action {} has unsatisfied or unevaluated constraints", action.name));
            }
            let ctx = report.assignment.values;
            if let Some((joint_action, extra)) = &joint {
                let mut env = Env::for_action(self.model, action);
                env.seed = seed;
                for expr in joint_action.constraints.iter().map(|c| &c.expr).chain(extra) {
                    if !solver::eval(expr, &ctx, &env).is_some_and(|v| v != 0) {
                        self.warnings.push(format!("{}: joint solve failed for {}",
                            action.name, crate::backend::render_sv(expr)));
                        return;
                    }
                }
            }
            let handle_arrays = self.handle_arrays_of(action, &component);
            self.handle_scopes.push(handles);
            self.handle_array_scopes.push(handle_arrays);
            // Symbols and overrides declared in this action's body apply to the
            // actions its activity traverses (PSS Annex B.2, 20.5.1).
            self.symbol_scopes.push(action.symbols.clone());
            self.override_scopes.push(action.overrides.clone());
            self.walk_activity(act, component, depth + 1, mode, group, &ctx);
            self.override_scopes.pop();
            self.symbol_scopes.pop();
            self.handle_array_scopes.pop();
            self.handle_scopes.pop();
            // `exec post_solve` and `exec pre_body` of the composite action run
            // once its activity has completed, in the action's own scope.
            if action
                .execs
                .iter()
                .any(|e| e.kind == "post_solve" || e.kind == "pre_body")
            {
                let mut solved = ctx.clone();
                self.exec_action = Some(action.clone());
                self.exec_component = Some(comp_name);
                for e in action.execs.iter().filter(|e| e.kind == "post_solve") {
                    self.exec_stmts(&e.stmts, &mut solved);
                }
                for e in action.execs.iter().filter(|e| e.kind == "pre_body") {
                    self.exec_stmts(&e.stmts, &mut solved);
                }
            }
            // An activity that produced nothing and said nothing is the worst
            // outcome for a test tool: the model runs, reports success, and
            // tests nothing. This catches the silent cases — a `foreach` over a
            // collection the engine does not model, or a traversal it dropped.
            if self.steps.len() == steps_before && self.warnings.len() == warns_before {
                self.warnings.push(format!(
                    "activity of `{}` produced no steps (its traversals could not be resolved \
                     to anything in this model)",
                    action.name
                ));
            }
            if !binds.is_empty() {
                self.apply_binds(&binds, action, first_step);
            }
        }
    }

    /// Apply `bind <producer>.<port> <consumer>.<port>;` statements (PSS 12.3,
    /// Syntax 44): the consumer's input takes the object the named producer
    /// instance produced, instead of the first object of that type on the
    /// stream. Without this the statement was parsed and dropped.
    fn apply_binds(&mut self, binds: &[(Path, Path)], action: &Action, first_step: usize) {
        for (from, to) in binds {
            let (producer, producer_port) = match split_handle_port(from) {
                Some(x) => x,
                None => continue,
            };
            let (consumer, consumer_port) = match split_handle_port(to) {
                Some(x) => x,
                None => continue,
            };
            let ps = match handle_slot(action, &producer) {
                Some(x) => x,
                None => {
                    self.warnings.push(format!(
                        "bind: `{}` is not an action instance of this action (PSS 12.3)",
                        producer
                    ));
                    continue;
                }
            };
            let cs = match handle_slot(action, &consumer) {
                Some(x) => x,
                None => {
                    self.warnings.push(format!(
                        "bind: `{}` is not an action instance of this action (PSS 12.3)",
                        consumer
                    ));
                    continue;
                }
            };
            let p_step = nth_step_of(&self.steps[first_step..], &ps.0, ps.1);
            let c_step = nth_step_of(&self.steps[first_step..], &cs.0, cs.1);
            let (p_step, c_step) = match (p_step, c_step) {
                (Some(p), Some(c)) => (first_step + p, first_step + c),
                _ => {
                    self.warnings.push(format!(
                        "bind `{}` -> `{}`: the named instance was not traversed in this activity",
                        producer, consumer
                    ));
                    continue;
                }
            };
            // The object the producer's port holds.
            let produced = self.steps[p_step]
                .flow
                .iter()
                .find(|f| f.direction == "output" && f.field == producer_port)
                .and_then(|f| f.obj_id.map(|id| (f.pool.clone(), f.type_name.clone(), id)));
            let (pool, ty, obj) = match produced {
                Some(x) => x,
                None => {
                    self.warnings.push(format!(
                        "bind: `{}.{}` produced no object to bind",
                        producer, producer_port
                    ));
                    continue;
                }
            };
            // Bind it to the consumer's port, and give the consumer the bound
            // object's values, not values solved independently for its input.
            let values = self
                .pools
                .iter()
                .find(|p| pool.as_deref() == Some(p.name.as_str()) && p.type_name == ty)
                .and_then(|p| p.instances.get(obj))
                .map(|o| o.values.clone())
                .unwrap_or_default();
            let mut bound = false;
            for fr in self.steps[c_step].flow.iter_mut() {
                if fr.direction == "input" && fr.field == consumer_port {
                    fr.obj_id = Some(obj);
                    fr.pool = pool.clone();
                    bound = true;
                }
            }
            if !bound {
                self.warnings.push(format!(
                    "bind: `{}.{}` is not an input of `{}`",
                    consumer, consumer_port, consumer
                ));
                continue;
            }
            let step = &mut self.steps[c_step];
            for (k, v) in &values {
                let key = format!("{}.{}", consumer_port, k);
                match step.fields.iter_mut().find(|(n, _)| *n == key) {
                    Some(entry) => entry.1 = *v,
                    None => step.fields.push((key, *v)),
                }
            }
        }
    }

    fn sample_monitor(&mut self, m: &crate::ast::Monitor) {
        let mut binds: BTreeMap<String, usize> = BTreeMap::new();
        let mut hits: Vec<usize> = Vec::new();
        let hit = self.match_monitor(
            &m.pattern, m.component.as_deref(), 0, 0, &mut binds, &mut hits,
        );
        // A monitor constraint filters the match (PSS 19.4): a
        // realization whose bound values violate it is not a
        // realization. A constraint that cannot be evaluated
        // does not reject the match.
        let holds = m.constraints.iter().all(|c| {
            let mut scope: BTreeMap<String, i64> = BTreeMap::new();
            for (h, idx) in &binds {
                if let Some(st) = self.steps.get(*idx) {
                    for (k, v) in &st.fields {
                        scope.insert(format!("{}.{}", h, k), *v);
                    }
                }
            }
            eval_condition_opt(c, &scope, self.model, self.seed) != Some(false)
        });
        if !holds {
            self.warnings.push(format!(
                "monitor `{}` matched but its constraints do not hold; the match is discarded (PSS 19.4)",
                m.name
            ));
        }
        if hit.is_some() && holds {
            *self.monitor_hits.entry(m.name.clone()).or_insert(0) += 1;
            let cgs = m.covergroups.clone();
            // Only the steps the pattern actually matched — a
            // gap allowed by `concat` is not part of the
            // realization.
            hits.sort_unstable();
            hits.dedup();
            let mut observed: Vec<BTreeMap<String, i64>> = hits
                .iter()
                .filter_map(|i| self.steps.get(*i))
                .map(|st| st.fields.iter().cloned().collect())
                .collect();
            // Coverpoints in a monitor refer to its action
            // handles (`w.core`), so bind those too.
            for (h, idx) in &binds {
                if let Some(st) = self.steps.get(*idx) {
                    for v in observed.iter_mut() {
                        for (k, val) in &st.fields {
                            v.insert(format!("{}.{}", h, k), *val);
                        }
                    }
                }
            }
            for v in observed {
                self.sample_covergroups(&cgs, &v);
            }
        }
    }

    fn walk_activity(
        &mut self,
        activity: &Activity,
        component: String,
        depth: usize,
        mode: StepMode,
        group: u32,
        ctx: &BTreeMap<String, i64>,
    ) {
        let Activity::Sequence(stmts) = activity;
        let inferred = if mode == StepMode::Sequential {
            self.infer_sequence(stmts)
        } else { None };
        let stmts = inferred.as_ref().unwrap_or(stmts);
        let mut i = 0;
        // `cover <type>;` has no body: it observes from that point to the end of
        // the enclosing activity (PSS 19.2).
        let mut covered_from_here = false;
        while i < stmts.len() {
            let stmt = &stmts[i];
            if let ActivityStmt::Cover {
                body: None,
                monitor,
                ..
            } = peel_label(stmt).0
            {
                // `cover <monitor_type>;` — match the monitor's scenario against
                // the stream executed so far, and sample its covergroups over
                // the steps that realize it (PSS 19.2).
                let named = monitor
                    .clone()
                    .and_then(|n| self.find_monitor(self.monitor_scope(&component), &n).cloned());
                match named {
                    Some(m) => self.sample_monitor(&m),
                    // No monitor of that name: observe the rest of the
                    // enclosing activity.
                    None => covered_from_here = true,
                }
                i += 1;
                continue;
            }
            // A fine-grained scheduling specifier changes what the statement
            // *after* the block waits for (PSS 12.3.6), so handle the pair here.
            // A labelled block (`L1: parallel join_branch(..) { .. }`) is the
            // common form, so peel the label before looking for the spec.
            let (inner, label) = peel_label(stmt);
            if let ActivityStmt::Schedule { branches, join: JoinSpec::All } = inner {
                if mode == StepMode::Sequential {
                    if let Some(order) = ordered_direct_schedule(branches, stmts) {
                        match order {
                            Ok(order) => {
                                let saved_cover = self.in_cover;
                                let saved_label = self.current_label.clone();
                                self.in_cover |= covered_from_here;
                                if let Some(label) = label {
                                    self.current_label = Some(label.to_string());
                                }
                                for index in order {
                                    self.walk_activity(
                                        &branches[index], component.clone(), depth, mode, group, ctx,
                                    );
                                }
                                self.in_cover = saved_cover;
                                self.current_label = saved_label;
                            }
                            Err(error) => self.warnings.push(error.to_string()),
                        }
                        i += 1;
                        continue;
                    }
                }
            }
            let join_block = match inner {
                ActivityStmt::Parallel { branches, join } | ActivityStmt::Schedule { branches, join } => {
                    Some((branches, join, matches!(inner, ActivityStmt::Schedule { .. })))
                }
                _ => None,
            };
            if let Some((branches, join, is_schedule)) = join_block {
                if !matches!(join, JoinSpec::All) {
                    let continuation = stmts.get(i + 1);
                    let m = if is_schedule { StepMode::Schedule } else { StepMode::Parallel };
                    self.walk_joined(branches, join, continuation, &component, depth, m, (mode, group), ctx);
                    i += if continuation.is_some() { 2 } else { 1 };
                    continue;
                }
            }
            let saved_cover = self.in_cover;
            if covered_from_here {
                self.in_cover = true;
            }
            self.walk_stmt(stmt, &component, depth, mode, group, ctx);
            self.in_cover = saved_cover;
            i += 1;
        }
    }

    /// Walk a `parallel`/`schedule` block that carries a fine-grained
    /// scheduling specifier, emitting the branches the following statement
    /// depends on first, then that statement, then the rest (PSS 12.3.6).
    #[allow(clippy::too_many_arguments)]
    fn walk_joined(
        &mut self,
        branches: &[Activity],
        join: &JoinSpec,
        continuation: Option<&ActivityStmt>,
        component: &str,
        depth: usize,
        mode: StepMode,
        outer: (StepMode, u32),
        ctx: &BTreeMap<String, i64>,
    ) {
        self.group_counter += 1;
        let g = self.group_counter;
        let mark = self.steps.len();
        let mut branch_steps = vec![0..0; branches.len()];
        let (policy, count) = match join {
            JoinSpec::All => ("all", None),
            JoinSpec::None => ("none", None),
            JoinSpec::Branch(_) => ("branch", None),
            JoinSpec::First(e) => ("first", eval_value(e, ctx, self.model, self.seed)),
            JoinSpec::Select(e) => ("select", eval_value(e, ctx, self.model, self.seed)),
        };

        // Which top-level branches does the following statement wait for?
        let gating: Vec<bool> = match join {
            JoinSpec::All => vec![true; branches.len()],
            // `join_none` has no scheduling dependency, and `join_first` has a
            // run-time dependency only, so neither gates the schedule.
            JoinSpec::None | JoinSpec::First(_) => vec![false; branches.len()],
            JoinSpec::Branch(labels) => branches
                .iter()
                .map(|b| {
                    branch_label(b)
                        .map(|l| labels.iter().any(|x| x == l))
                        .unwrap_or(false)
                })
                .collect(),
            JoinSpec::Select(_) => {
                let n = match count {
                    Some(n) if n >= 0 && n as u128 <= branches.len() as u128 => n,
                    _ => {
                        self.warnings.push("join_select count is unknown or out of range; no selected dependency was inferred".into());
                        0
                    }
                };
                let n = n.max(0) as usize;
                let mut flags = vec![false; branches.len()];
                // The specific statements are selected randomly (12.3.6.1b).
                let mut order: Vec<usize> = (0..branches.len()).collect();
                let mut rng = crate::solver::Rng::seeded(self.seed ^ (g as u64) ^ 0x5bf0_3635);
                for k in (1..order.len()).rev() {
                    let j = (rng.next_u64() % (k as u64 + 1)) as usize;
                    order.swap(k, j);
                }
                for &idx in order.iter().take(n.min(order.len())) {
                    flags[idx] = true;
                }
                flags
            }
        };

        if let JoinSpec::Branch(labels) = join {
            for label in labels.iter().filter(|label| !branches.iter().any(
                |branch| branch_label(branch) == Some(label.as_str())
            )) {
                self.warnings.push(format!("join_branch label `{}` does not name a branch", label));
            }
        }
        if policy == "first" && !count.is_some_and(|n| n >= 1 && n as u128 <= branches.len() as u128) {
            self.warnings.push("join_first count is unknown or out of range".into());
        }
        let simple_state_reads = mode == StepMode::Parallel && matches!(join, JoinSpec::All)
            && branches.iter().all(|Activity::Sequence(stmts)| stmts.len() == 1
                && matches!(peel_label(&stmts[0]).0, ActivityStmt::Do(_) | ActivityStmt::DoConstrained { .. }));
        if simple_state_reads { self.state_read_groups.insert(g); }
        let mut overlap_starts = Vec::new();
        let order = if mode == StepMode::Parallel && matches!(join, JoinSpec::All) {
            self.stream_order(branches)
        } else { None };
        for k in order.unwrap_or_else(|| (0..branches.len()).collect()) {
            let b = &branches[k];
            if gating[k] {
                let start = self.steps.len();
                self.walk_activity(b, component.to_string(), depth, mode, g, ctx);
                branch_steps[k] = start..self.steps.len();
                let Activity::Sequence(stmts) = b;
                if mode == StepMode::Parallel
                    && matches!(join, JoinSpec::All)
                    && self.steps.len() == start + 1
                    && stmts.len() == 1
                    && matches!(peel_label(&stmts[0]).0, ActivityStmt::Do(_) | ActivityStmt::DoConstrained { .. })
                {
                    overlap_starts.push(start);
                }
            }
        }
        self.state_read_groups.remove(&g);
        let continuation_start = self.steps.len();
        if let Some(cont) = continuation {
            // A wait relationship does not make the following statement
            // a member of the inner concurrent block.
            self.walk_stmt(cont, component, depth, outer.0, outer.1, ctx);
        }
        let continuation_steps = continuation_start..self.steps.len();
        for (k, b) in branches.iter().enumerate() {
            if !gating[k] {
                let start = self.steps.len();
                self.walk_activity(b, component.to_string(), depth, mode, g, ctx);
                branch_steps[k] = start..self.steps.len();
            }
        }
        if continuation.is_some() || self.goals.is_some() {
            self.joins.push(JoinDependency {
                group: g,
                policy,
                count,
                selected_branches: gating.iter().enumerate()
                    .filter_map(|(i, waits)| waits.then_some(i))
                    .collect(),
                branch_steps,
                continuation_steps,
            });
        }
        self.enforce_contention(mark, g);
        overlap_starts.retain(|&i| {
            let step = &self.steps[i];
            step.group == g && step.mode == StepMode::Parallel && step.depth == depth && !step.unresolved
        });
        if overlap_starts.len() >= 2 {
            self.overlap_starts.push(overlap_starts);
        }
    }

    fn walk_stmt(
        &mut self,
        stmt: &ActivityStmt,
        component: &str,
        depth: usize,
        mode: StepMode,
        group: u32,
        ctx: &BTreeMap<String, i64>,
    ) {
        if self.native.as_ref().is_some_and(|rt| rt.failure.is_some()) { return; }
        match stmt {
            ActivityStmt::Do(path) => {
                self.dispatch(path, component, depth, mode, group, ctx);
            }
            ActivityStmt::DoWith { action, body } => {
                self.dispatch(action, component, depth, mode, group, ctx);
                if let Some(b) = body {
                    self.walk_activity(b, component.to_string(), depth + 1, mode, group, ctx);
                }
            }
            ActivityStmt::DoConstrained { action, constraints } => {
                self.dispatch_constrained(action, component, depth, mode, group, constraints, ctx);
            }
            ActivityStmt::Parallel { branches, join } => {
                self.walk_joined(branches, join, None, component, depth, StepMode::Parallel, (mode, group), ctx);
            }
            ActivityStmt::Schedule { branches, join } => {
                self.walk_joined(branches, join, None, component, depth, StepMode::Schedule, (mode, group), ctx);
            }
            ActivityStmt::Cover { body, .. } => {
                // Everything scheduled inside a `cover` block is observed for
                // the model's covergroups (PSS 19.2).
                let saved = self.in_cover;
                self.in_cover = true;
                if let Some(b) = body {
                    self.walk_activity(b, component.to_string(), depth, mode, group, ctx);
                }
                self.in_cover = saved;
            }
            ActivityStmt::Labeled { label, stmt } => {
                let saved = self.current_label.replace(label.clone());
                self.walk_stmt(stmt, component, depth, mode, group, ctx);
                self.current_label = saved;
            }
            ActivityStmt::Select(branches) => {
                self.group_counter += 1;
                let g = self.group_counter;
                // Every branch whose guard holds is a candidate, and the choice
                // among them is random (PSS 12.3.5). Taking the first — or, with
                // unguarded branches, the last — made a `select` a fixed path:
                // `select { do a1; do a2; }` took a2 on every seed.
                // A `default` branch applies only when no guard holds, so it is
                // kept apart from the guarded candidates.
                // With no guards at all, every branch is an alternative and the
                // choice is random: `select { do a1; do a2; }`. Once any branch
                // is guarded, an unguarded one is the default, which applies
                // only when no guard holds.
                let any_guarded = branches.iter().any(|(g, _)| g.is_some());
                let mut candidates: Vec<&Activity> = Vec::new();
                let mut default_branch: Option<&Activity> = None;
                for (guard, body) in branches {
                    match guard {
                        None => {
                            if any_guarded {
                                default_branch = Some(body);
                            } else {
                                candidates.push(body);
                            }
                        }
                        Some(e) => {
                            match eval_condition_opt(e, ctx, self.model, self.seed) {
                                Some(true) => candidates.push(body),
                                None if self.goals.is_some() => self.warnings.push("unknown select guard".into()),
                                _ => {}
                            }
                        }
                    }
                }
                if candidates.is_empty() {
                    candidates.extend(default_branch);
                }
                let chosen = if candidates.is_empty() {
                    None
                } else {
                    // Mix the seed properly: a plain multiply-and-rotate left
                    // the choice constant across consecutive seeds.
                    let mut h = self.seed
                        ^ (g as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    h ^= h >> 30;
                    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    h ^= h >> 27;
                    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
                    h ^= h >> 31;
                    Some(candidates[(h % candidates.len() as u64) as usize])
                };
                match chosen {
                    Some(body) => {
                        self.walk_activity(body, component.to_string(), depth, StepMode::Select, g, ctx)
                    }
                    None => self
                        .warnings
                        .push("select: no branch guard was satisfiable".into()),
                }
            }
            ActivityStmt::Match { expr, choices } => {
                self.group_counter += 1;
                let g = self.group_counter;
                let subject = eval_value(expr, ctx, self.model, self.seed);
                let mut chosen: Option<&Activity> = None;
                let mut default_body: Option<&Activity> = None;
                for (range, body) in choices {
                    match range {
                        None => default_body = Some(body),
                        Some(r) => {
                            if let Some(s) = subject {
                                if range_matches(r, s, ctx, self.model) {
                                    chosen = Some(body);
                                    break;
                                }
                            }
                        }
                    }
                }
                match chosen.or(default_body) {
                    Some(body) => {
                        self.walk_activity(body, component.to_string(), depth, StepMode::Select, g, ctx)
                    }
                    None => self.warnings.push(format!(
                        "match: no choice matched the subject ({:?})",
                        subject
                    )),
                }
            }
            ActivityStmt::Repeat {
                count,
                index,
                body,
                is_replicate,
                while_cond,
            } => {
                // A `while` condition is re-evaluated after each traversal, so
                // `repeat { do A; } while (k < 2)` keeps going while it holds.
                // It used to be discarded outright — the body ran `count` times
                // (once, for the count-less form) whatever the condition said,
                // which is a silent wrong answer rather than a slow one. The
                // condition observes the enclosing action's fields through `ctx`,
                // and `MAX_REPEAT` bounds a condition that never turns false.
                let while_test = while_cond.as_ref();
                let count_value = eval_count(count, self.model, ctx);
                if self.goals.is_some() && !count_value.is_some_and(|v| v >= 0) {
                    self.warnings.push("unknown or negative repeat count".into());
                    return;
                }
                let n = count_value.unwrap_or(1);
                let kind = if *is_replicate { "replicate" } else { "repeat" };
                if n > MAX_REPEAT {
                    self.warnings
                        .push(format!("{kind} count {} clamped to {}", n, MAX_REPEAT));
                }
                // `replicate` expands in place into n labelled copies (12.5),
                // each of which is a distinct activity statement.
                let saved_rep = self.current_replicated;
                self.current_replicated = *is_replicate;
                let limit = if while_test.is_some() { MAX_REPEAT } else { n.min(MAX_REPEAT) };
                for k in 0..limit {
                    let mut local = ctx.clone();
                    if let Some(name) = index {
                        local.insert(name.clone(), k);
                    }
                    if *is_replicate {
                        // Copies are labelled, and an array-style label carries
                        // an index (12.3.6.1a2).
                        local.insert("__replicate_index".to_string(), k);
                    }
                    self.walk_activity(body, component.to_string(), depth, mode, group, &local);
                    // Do-while: the body runs once before the test, then again
                    // only while the condition still holds.
                    if let Some(cond) = while_test {
                        let live = eval_condition_opt(cond, &local, self.model, self.seed)
                            .unwrap_or(false);
                        if !live {
                            break;
                        }
                    }
                }
                self.current_replicated = saved_rep;
            }
            ActivityStmt::Foreach { var, iter, body } => {
                // `foreach (arr[i])` over a fixed-size array iterates its
                // elements (PSS 8.4); the extent was recorded as `arr.size`.
                let iter_path = match iter {
                    Expr::Path(p) => Some(p.segments.join(".")),
                    _ => None,
                };
                // An array of action handles (`c::t xs[2];`) is not an array
                // the solver randomises: its `.size` entry is 0 (or absent),
                // so iterating that count produced no steps at all. Its extent
                // is the declared bound, and the point of the loop is to
                // dispatch the element's action, so iterate the bound and
                // dispatch each element.
                if let Some(path) = iter_path.as_ref() {
                    let leaf = path.rsplit('.').next().unwrap_or(path.as_str()).to_string();
                    if let Some(bound) = self.handle_array_len(&leaf) {
                        let n = bound.max(0);
                        for i in 0..n {
                            let mut local = ctx.clone();
                            if !var.is_empty() {
                                local.insert(var.clone(), i);
                            }
                            // `xs[i]` selects the i-th handle; record the index
                            // so a body that names the element can see it.
                            local.insert(format!("{}.index", path), i);
                            let steps_before = self.steps.len();
                            self.walk_activity(
                                body,
                                component.to_string(),
                                depth,
                                mode,
                                group,
                                &local,
                            );
                            if self.steps.len() == steps_before {
                                // The body's job is to dispatch the element
                                // (`foreach (xs[i]) { xs[i]; }`). When it
                                // produced nothing — the element traversal is
                                // the whole point of the loop — dispatch the
                                // handle's action for this element, so the loop
                                // is not silently empty.
                                self.dispatch(
                                    &Path::simple(leaf.clone()),
                                    component,
                                    depth,
                                    mode,
                                    group,
                                    &local,
                                );
                            }
                        }
                        if n == 0 {
                            self.warnings.push(format!(
                                "foreach over handle array `{}` ran zero iterations (its bound is 0)",
                                path
                            ));
                        }
                        return;
                    }
                }
                if let Some(path) = iter_path.as_ref() {
                    if let Some(n) = ctx.get(&format!("{}.size", path)).copied() {
                        for i in 0..n.max(0) {
                            let mut local = ctx.clone();
                            if !var.is_empty() {
                                local.insert(var.clone(), i);
                            }
                            self.walk_activity(
                                body,
                                component.to_string(),
                                depth,
                                mode,
                                group,
                                &local,
                            );
                        }
                        return;
                    }
                }
                // If the collection names a pool, iterate its allocated
                // objects; otherwise run the body once.
                if let Some(pool_idx) = self.pool_index_for(iter) {
                    let count = self.pools[pool_idx].instances.len();
                    for i in 0..count {
                        let mut local = ctx.clone();
                        if !var.is_empty() {
                            local.insert(var.clone(), i as i64);
                            for (k, v) in &self.pools[pool_idx].instances[i].values {
                                local.insert(format!("{}.{}", var, k), *v);
                            }
                        }
                        self.walk_activity(body, component.to_string(), depth, mode, group, &local);
                    }
                    if count == 0 {
                        self.warnings.push(format!(
                            "foreach over pool `{}` ran zero iterations (nothing allocated yet)",
                            self.pools[pool_idx].name
                        ));
                    }
                } else {
                    if let Expr::Path(p) = iter {
                        self.warnings.push(format!(
                            "foreach over `{}` executed once (not a modelled pool)",
                            p.segments.join(".")
                        ));
                    }
                    self.walk_activity(body, component.to_string(), depth, mode, group, ctx);
                }
            }
            ActivityStmt::Block(body) => {
                self.walk_activity(body, component.to_string(), depth, mode, group, ctx);
            }
            ActivityStmt::Atomic(body) => {
                self.walk_activity(body, component.to_string(), depth, StepMode::Atomic, group, ctx);
            }
            // `name();` — a call to a `symbol` fragment (PSS 12.7). The symbol's
            // activity is walked in place, so it has the same effect as writing
            // the fragment inline.
            ActivityStmt::SymbolCall(name, _args) => {
                let body = self.lookup_symbol(component, name);
                match body {
                    Some(b) => {
                        self.walk_activity(&b, component.to_string(), depth, mode, group, ctx)
                    }
                    None => self.warnings.push(format!(
                        "symbol `{}` is not declared in component `{}` (PSS 12.7)",
                        name, component
                    )),
                }
            }
            // Declaration only: eligible direct schedule blocks apply
            // sibling sequence constraints before traversing their branches.
            ActivityStmt::SchedConstraint { parallel, refs } => {
                self.messages.push(format!(
                    "scheduling constraint: {} {{{}}}",
                    if *parallel { "parallel" } else { "sequence" },
                    refs.join(", ")
                ));
            }
            ActivityStmt::Constraint(_) => {
                // Activity-level constraints refine the enclosing action; the
                // enclosing action is already solved, so this is recorded but
                // not re-solved.
            }
            ActivityStmt::If { cond, then, els } => {
                if let Some(v) = eval_condition_opt(cond, ctx, self.model, self.seed) {
                    if v {
                        self.walk_activity(then, component.to_string(), depth, mode, group, ctx);
                    } else if let Some(e) = els {
                        self.walk_activity(e, component.to_string(), depth, mode, group, ctx);
                    }
                    return;
                }
                if self.goals.is_some() || els.is_some() {
                    self.warnings
                        .push("conditional activity: taking the `then` branch".into());
                }
                self.walk_activity(then, component.to_string(), depth, mode, group, ctx);
            }
            // A binding statement is applied to the steps the enclosing
            // activity produced (see `apply_binds`).
            ActivityStmt::Bind { .. } => {}
            ActivityStmt::Raw(_) => {}
        }
    }

    /// Apply `override` statements (PSS 20.5): a type override replaces every
    /// instance of the named type, an instance override replaces one path.
    fn apply_override(&self, comp: &str, full_path: &str, action: &str) -> String {
        // An `override` in the enclosing action's body comes first: it is the
        // innermost declaration and applies to the actions this activity
        // traverses (PSS 20.5.1, LRM Example 226).
        for scope in self.override_scopes.iter().rev() {
            if let Some(to) = match_override(scope, full_path, action) {
                return to;
            }
        }
        let list = match self.model.components.get(comp) {
            Some(c) => c.overrides.clone(),
            None => return action.to_string(),
        };
        match_override(&list, full_path, action).unwrap_or_else(|| action.to_string())
    }

    /// The activity of `symbol name` visible from `component`: the innermost
    /// action-body declaration first, then the component's own symbols (PSS
    /// Annex B.2 — a `symbol_declaration` is an `action_body_item` — and 11.7).
    fn lookup_symbol(&self, component: &str, name: &str) -> Option<crate::ast::Activity> {
        self.symbol_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
            .or_else(|| {
                self.model
                    .components
                    .get(component)
                    .and_then(|c| c.symbols.get(name).cloned())
            })
    }

    /// Resolve Satya's dotted instance-action compatibility extension.
    /// Traversal follows only actual child instance names, never a type or
    /// a globally matching action leaf, and verifies the action owner.
    fn resolve_instance_action(
        &self,
        current: &str,
        dotted: &str,
    ) -> Option<(String, Action)> {
        let (instance_path, action) = dotted.rsplit_once('.')?;
        let mut hierarchy = current.split('.');
        let mut owner = hierarchy.next()?;
        for instance in hierarchy.chain(instance_path.split('.')) {
            let component = self.model.component(owner)?;
            owner = component.subcomponents.iter()
                .find(|(name, _)| name == instance)?.1.as_str();
        }
        let target = format!("{}.{}", current, instance_path);
        let action_name = self.apply_override(&target, dotted, action);
        let action = self.model.actions.get(&action_name)?;
        if action.owner.as_deref() != Some(owner) || action.is_abstract {
            return None;
        }
        Some((target, action.clone()))
    }

    fn dispatch(
        &mut self,
        path: &Path,
        component: &str,
        depth: usize,
        mode: StepMode,
        group: u32,
        ctx: &BTreeMap<String, i64>,
    ) {
        if path.segments.len() == 1 && path.last().contains('.') {
            match self.resolve_instance_action(component, path.last()) {
                Some((target, action)) => self.walk_action(&action, target, depth, mode, group, false),
                None => self.push_unresolved(path.last(), component.to_string(), path, depth, mode, group),
            }
            return;
        }
        let (target_component, action_name) = split_action_ref(path);
        let comp = if let Some(c) = target_component {
            resolve_component(self.model, component, &c).unwrap_or(c)
        } else {
            component.to_string()
        };
        let action_name = self.apply_override(&comp, &path.segments.join("."), &action_name);
        // `two;` names a `symbol` fragment of the component, not an action: a
        // symbol is invoked like a traversal and its activity is walked in
        // place (PSS 12.7). Before this the name resolved to nothing, so the
        // symbol expanded to an UNRESOLVED step and the fragment was lost.
        if self.model.find_action(Some(&comp), &action_name).is_none() {
            let body = self
                .model
                .components
                .get(&comp)
                .and_then(|c| c.symbols.get(&action_name))
                .cloned();
            if let Some(body) = body {
                self.walk_activity(&body, comp, depth, mode, group, ctx);
                return;
            }
        }
        match self.model.find_action(Some(&comp), &action_name).cloned() {
            Some(act) => self.walk_action(&act, comp, depth, mode, group, false),
            None => match self.lookup_symbol(&comp, &action_name) {
                // `two;` — a traversal that names a `symbol` rather than an
                // action (PSS 11.7). The fragment is walked in place, so it has
                // the same effect as writing its statements inline.
                Some(fragment) => {
                    self.walk_activity(&fragment, comp, depth, mode, group, ctx)
                }
                None => match self.resolve_handle(&action_name) {
                    Some((hcomp, hact)) => {
                        match self.model.find_action(Some(&hcomp), &hact).cloned() {
                            Some(act) => {
                                let fixed = lookahead::handle_constraints(&action_name, &act, ctx);
                                if fixed.is_empty() {
                                    self.walk_action(&act, hcomp, depth, mode, group, false);
                                } else {
                                    self.record_step(&act, hcomp, depth, mode, group, &fixed, &BTreeMap::new());
                                }
                            }
                            None => self.push_unresolved(&action_name, comp, path, depth, mode, group),
                        }
                    }
                    None => self.push_unresolved(&action_name, comp, path, depth, mode, group),
                },
            },
        }
    }

    fn dispatch_constrained(
        &mut self,
        path: &Path,
        component: &str,
        depth: usize,
        mode: StepMode,
        group: u32,
        constraints: &[Expr],
        bindings: &BTreeMap<String, i64>,
    ) {
        if path.segments.len() == 1 && path.last().contains('.') {
            match self.resolve_instance_action(component, path.last()) {
                Some((target, action)) => {
                    if action.activity.is_some() {
                        self.walk_action(&action, target, depth, mode, group, false);
                    } else {
                        self.record_step(&action, target, depth, mode, group, constraints, bindings);
                    }
                }
                None => self.push_unresolved(path.last(), component.to_string(), path, depth, mode, group),
            }
            return;
        }
        let (target_component, action_name) = split_action_ref(path);
        let comp = if let Some(c) = target_component {
            resolve_component(self.model, component, &c).unwrap_or(c)
        } else {
            component.to_string()
        };
        match self.model.find_action(Some(&comp), &action_name).cloned() {
            Some(act) => {
                if act.activity.is_some() {
                    self.walk_action(&act, comp, depth, mode, group, false);
                } else {
                    self.record_step(&act, comp, depth, mode, group, constraints, bindings);
                }
            }
            // The traversal named a handle rather than an action, so the
            // inline constraint set was written against the *handle*
            // (`cfg with { cfg.slave_addr == 0x50; }`) while the action it
            // dispatches has unqualified fields (`slave_addr`). Left as
            // written, the constraint names an attribute the solve does not
            // own, so it is silently ignored and the field randomises. Rewrite
            // the expressions to drop the handle prefix before solving.
            None => match self.resolve_handle(&action_name) {
                Some((hcomp, hact)) => {
                    let mut rewritten: Vec<Expr> = constraints
                        .iter()
                        .map(|e| strip_handle_prefix(e, &action_name))
                        .collect();
                    match self.model.find_action(Some(&hcomp), &hact).cloned() {
                        Some(act) => {
                            if act.activity.is_some() {
                                self.walk_action(&act, hcomp, depth, mode, group, false);
                            } else {
                                rewritten.extend(lookahead::handle_constraints(&action_name, &act, bindings));
                                self.record_step(
                                    &act,
                                    hcomp,
                                    depth,
                                    mode,
                                    group,
                                    &rewritten,
                                    bindings,
                                );
                            }
                        }
                        None => self.push_unresolved(&action_name, comp, path, depth, mode, group),
                    }
                }
                None => self.push_unresolved(&action_name, comp, path, depth, mode, group),
            },
        }
    }

    /// The action handles declared by `action`, as `(name, component, action)`.
    fn handles_of(&self, action: &Action, owner: &str) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for f in &action.fields {
            let ty = f.type_name.as_str();
            let (comp, name) = match ty.rsplit_once("::") {
                Some((c, n)) => (c.to_string(), n.to_string()),
                None => (owner.to_string(), ty.to_string()),
            };
            // Only a type that names an action is a handle; a buffer or struct
            // field with the same shape is not.
            if self.model.find_action(Some(&comp), &name).is_some()
                || self.model.find_action(Some(owner), &name).is_some()
            {
                out.push((f.name.clone(), comp, name));
            }
        }
        out
    }

    /// The action-handle *arrays* declared by `action`, as `(name, bound)`:
    /// a field whose type names an action and which carries an array extent
    /// (`c::t xs[2];`). Such a field is a collection of handles, so a
    /// `foreach (xs[i])` over it has `bound` elements (PSS 8.4, 16.2).
    fn handle_arrays_of(&self, action: &Action, owner: &str) -> Vec<(String, i64)> {
        let mut out = Vec::new();
        for f in &action.fields {
            let Some(bound) = f.array else { continue };
            let ty = f.type_name.as_str();
            let (comp, name) = match ty.rsplit_once("::") {
                Some((c, n)) => (c.to_string(), n.to_string()),
                None => (owner.to_string(), ty.to_string()),
            };
            if self.model.find_action(Some(&comp), &name).is_some()
                || self.model.find_action(Some(owner), &name).is_some()
            {
                out.push((f.name.clone(), bound));
            }
        }
        out
    }

    /// The declared extent of a handle array in scope, innermost first.
    fn handle_array_len(&self, name: &str) -> Option<i64> {
        for scope in self.handle_array_scopes.iter().rev() {
            if let Some((_, bound)) = scope.iter().find(|(n, _)| n == name) {
                return Some(*bound);
            }
        }
        None
    }

    /// Resolve a traversed name against the handle scopes, innermost first.
    fn resolve_handle(&self, name: &str) -> Option<(String, String)> {
        for scope in self.handle_scopes.iter().rev() {
            if let Some((_, comp, act)) = scope.iter().find(|(n, _, _)| n == name) {
                return Some((comp.clone(), act.clone()));
            }
        }
        None
    }

    fn push_unresolved(
        &mut self,
        action_name: &str,
        comp: String,
        path: &Path,
        depth: usize,
        mode: StepMode,
        group: u32,
    ) {
        self.warnings.push(format!(
            "unresolved action `{}` (no definition in the model)",
            path.segments.join("::")
        ));
        self.record_unresolved_step(action_name, comp, depth, mode, group);
    }

    fn record_unresolved_step(
        &mut self,
        action_name: &str,
        comp: String,
        depth: usize,
        mode: StepMode,
        group: u32,
    ) {
        let idx = self.steps.len();
        self.steps.push(Step {
            index: idx,
            action: action_name.to_string(),
            component: comp,
            depth,
            mode,
            group,
            fields: Vec::new(),
            strings: Vec::new(),
            label: self.current_label.clone(),
            replicated: self.current_replicated,
            satisfied: 0,
            total: 0,
            soft_total: 0,
            soft_retained: 0,
            unsatisfied: Vec::new(),
            unevaluated: Vec::new(),
            flow: Vec::new(),
            claims: Vec::new(),
            unresolved: true,
        });
    }

    /// Evaluate a component hierarchy's `init_down`/`init_up` blocks into the
    /// scenario's globals (PSS 22.1).
    fn run_component_inits(&mut self, comp_name: &str, visited: &mut Vec<String>) {
        if visited.iter().any(|v| v == comp_name) {
            return;
        }
        visited.push(comp_name.to_string());
        let (subs, downs, ups, target_lifecycle) = match self.model.components.get(comp_name) {
            Some(c) => (
                c.subcomponents.clone(),
                c.execs.iter().filter(|e| e.kind == "init_down").cloned().collect::<Vec<_>>(),
                c.execs.iter().filter(|e| e.kind == "init_up").cloned().collect::<Vec<_>>(),
                c.execs.iter().any(|e| matches!(e.kind.as_str(), "run_start" | "run_end")),
            ),
            None => return,
        };
        if target_lifecycle {
            self.warnings.push(format!("unsupported target lifecycle on component {comp_name}: run_start/run_end"));
        }
        if let Some(rt) = &mut self.native {
            if rt.failure.is_some() { return; }
            if target_lifecycle {
                rt.failure = Some(format!("runtime unsupported: component run_start/run_end on {comp_name}"));
                return;
            }
            if !downs.is_empty() || !ups.is_empty() {
                rt.failure = Some(format!("runtime unsupported: initialization execs on component {comp_name}"));
                return;
            }
        }
        // init_down: this component first, then its children.
        for e in &downs {
            let mut g = std::mem::take(&mut self.globals);
            let saved = self.exec_component.replace(comp_name.to_string());
            self.exec_stmts(&e.stmts, &mut g);
            self.exec_component = saved;
            self.globals = g;
        }
        for (_, sub_ty) in &subs {
            self.run_component_inits(sub_ty, visited);
        }
        // init_up: children first, then this component.
        for e in &ups {
            let mut g = std::mem::take(&mut self.globals);
            let saved = self.exec_component.replace(comp_name.to_string());
            self.exec_stmts(&e.stmts, &mut g);
            self.exec_component = saved;
            self.globals = g;
        }
    }

    /// `randomize(target, ...) [with { ... }];` (PSS Syntax 100).
    ///
    /// An action attribute is re-randomised by re-solving the action with the
    /// clause in force, so the clause narrows the re-solve instead of being
    /// dropped. A target that is a local — a variable declared in the `exec`
    /// body or a `function` — has no domain in the action solve, so the values
    /// the clause allows are searched; if the search finds none the statement
    /// says so rather than leaving a value the clause forbids.
    fn exec_randomize(&mut self, stmt: &crate::ast::RandomizeStmt, values: &mut BTreeMap<String, i64>) {
        let with: Vec<Expr> = stmt.constraints.iter().map(|c| c.expr.clone()).collect();
        let act = self.exec_action.clone();
        let mut attr_targets: Vec<String> = Vec::new();
        for p in &stmt.targets {
            let key = p.segments.join(".");
            if act.as_ref().and_then(|a| a.field(&key)).is_some() {
                attr_targets.push(key);
            }
        }
        // `randomize()` with no target re-randomises the action itself.
        let whole_action = stmt.targets.is_empty() && !with.is_empty();
        if let Some(act) = act.as_ref() {
            if !attr_targets.is_empty() || whole_action {
                let report = crate::solver::solve_with(
                    self.model,
                    act,
                    self.seed ^ (values.len() as u64) ^ 0x9E37_79B9,
                    &with,
                    &BTreeMap::new(),
                );
                if whole_action {
                    for (k, v) in &report.assignment.values {
                        values.insert(k.clone(), *v);
                    }
                } else {
                    for key in &attr_targets {
                        if let Some(v) = report.assignment.values.get(key) {
                            values.insert(key.clone(), *v);
                        }
                    }
                }
                if !report.unsupported.is_empty() {
                    self.warnings.push(format!(
                        "randomize: the `with` clause could not be satisfied for `{}` ({})",
                        attr_targets.join(", "),
                        report.unsupported.join("; ")
                    ));
                }
            }
        }
        for p in &stmt.targets {
            let key = p.segments.join(".");
            if act.as_ref().and_then(|a| a.field(&key)).is_some() {
                continue;
            }
            if with.is_empty() {
                // `randomize(x);` on a local with no clause: nothing constrains
                // the value, so the current one is kept rather than invented.
                continue;
            }
            match self.randomize_local(&key, &with, values) {
                Some(v) => {
                    values.insert(key, v);
                }
                None => self.warnings.push(format!(
                    "randomize: no value of `{}` satisfies its `with` clause",
                    key
                )),
            }
        }
    }

    /// The value a `with` clause permits for a local: the values the clause
    /// names — the constants it compares the target against, the bounds of any
    /// range, the members of any set — then a seeded sample, in that order.
    fn randomize_local(
        &self,
        key: &str,
        with: &[Expr],
        values: &BTreeMap<String, i64>,
    ) -> Option<i64> {
        let mut candidates: Vec<i64> = vec![0];
        for e in with {
            clause_candidates(e, key, values, self.model, self.seed, &mut candidates);
        }
        // A seeded sample, so `randomize res with { res >= 0; }` does not always
        // hand back the first value in the list.
        let mut rng = crate::solver::Rng::seeded(self.seed ^ 0xC0FF_EE00 ^ (key.len() as u64));
        for _ in 0..256 {
            candidates.push((rng.next_u64() % 4096) as i64);
        }
        candidates.into_iter().find(|c| {
            let mut ctx = values.clone();
            ctx.insert(key.to_string(), *c);
            with.iter()
                .all(|e| eval_condition_opt(e, &ctx, self.model, self.seed) != Some(false))
        })
    }

    /// Execute `exec` statements against an instance's values (PSS 10.4,
    /// Syntax 89-101). Returns how the block finished, so `break`, `continue`
    /// and `return` propagate out of loops.
    fn exec_stmts(&mut self, stmts: &[ExecStmt], values: &mut BTreeMap<String, i64>) -> Flow {
        self.decl_scopes.push(Vec::new());
        self.exec_bindings.push(HashMap::new());
        let flow = {
            let mut f = Flow::Normal;
            for st in stmts {
                match self.exec_one(st, values) {
                    Flow::Normal => {}
                    other => {
                        f = other;
                        break;
                    }
                }
            }
            f
        };
        // Leaving the block: a declared local stops existing, and whatever it
        // shadowed is visible again.
        if let Some(decls) = self.decl_scopes.pop() {
            for (name, prior) in decls.into_iter().rev() {
                match prior {
                    Some(v) => {
                        values.insert(name, v);
                    }
                    None => {
                        values.remove(&name);
                    }
                }
            }
        }
        self.exec_bindings.pop();
        flow
    }

    fn exec_binding(&self, name: &str) -> Option<&ExecBinding> {
        self.exec_bindings.iter().rev().find_map(|scope| scope.get(name))
    }

    fn component_at(&self, instance: &[String]) -> Option<&crate::ir::Component> {
        let mut component = self.model.components.get(self.model.top.as_deref()?)?;
        for part in instance {
            let (_, ty) = component.subcomponents.iter().find(|(name, _)| name == part)?;
            component = self.model.components.get(ty)?;
        }
        Some(component)
    }

    // This subset intentionally models references to named child components
    // of the top context, not action/flow objects or component arrays.
    fn component_ref_instance(&mut self, ty: &str, init: Option<&Expr>) -> Option<Vec<String>> {
        let Some(init) = init else { return None };
        if matches!(init, Expr::Int(0)) {
            return None;
        }
        if let Expr::Path(path) = init {
            let segs = &path.segments;
            if segs.as_slice() == ["null"] {
                return None;
            }
            if let [name] = segs.as_slice() {
                if let Some(ExecBinding::Reference { ty: previous, instance }) = self.exec_binding(name) {
                    if previous == ty {
                        return instance.clone();
                    }
                }
            }
            if self.exec_component.as_deref() == self.model.top.as_deref() {
                let candidate = if segs.first().map(String::as_str) == Some("comp") {
                    &segs[1..]
                } else {
                    &segs[..]
                };
                if !candidate.is_empty()
                    && self.component_at(candidate).is_some_and(|c| c.name == ty)
                {
                    return Some(candidate.to_vec());
                }
            }
        }
        self.warnings.push(format!("unsupported or incompatible initializer for ref {}", ty));
        None
    }

    fn ref_member_key(&self, path: &Path) -> Option<Result<String, String>> {
        let (name, rest) = path.segments.split_first()?;
        let ExecBinding::Reference { instance, .. } = self.exec_binding(name)? else {
            return None;
        };
        let Some(instance) = instance else {
            return Some(Err(format!("cannot dereference null ref {}", name)));
        };
        let [field] = rest else {
            return Some(Err(format!("unsupported ref member path {}", path)));
        };
        if !self.component_at(instance).is_some_and(|c| c.fields.iter().any(|f| &f.name == field)) {
            return Some(Err(format!("unresolved component member through ref {}", path)));
        }
        Some(Ok(format!("comp.{}.{}", instance.join("."), field)))
    }

    /// Run a user `function` / `task` body (PSS 22.1), binding its parameters
    /// positionally and returning whatever its `return` produced.
    ///
    /// Parameters are bound into the caller's value map and restored after, so
    /// a call does not leak them. Nested calls inside an argument expression
    /// are not evaluated.
    /// Resolve a `function` / `task` name against the running component's
    /// imports (PSS 22.2), reporting a name that no import selects.
    fn resolve_function(&mut self, name: &str) -> Option<crate::ast::Function> {
        let comp = self.exec_component.clone();
        match self.model.resolve_function(comp.as_deref(), name) {
            (Some(f), _) => Some(f.clone()),
            (None, Some(why)) => {
                if !self.warnings.contains(&why) {
                    self.warnings.push(why);
                }
                None
            }
            (None, None) => None,
        }
    }

    fn foreign_method(&self, receiver: &[String], method: &str) -> Option<crate::ast::Function> {
        let ty = self.exec_target_type(receiver).or_else(|| {
            let name = receiver.first()?;
            if receiver.len() != 1 {
                return None;
            }
            let component = self.exec_component.as_deref()?.rsplit('.').next()?;
            self.model.components.get(component)?.fields.iter()
                .find(|field| &field.name == name)
                .map(|field| field.type_name.clone())
        })?;
        let key = format!("{}::{}", ty, method);
        if let Some(f) = self.model.functions.get(&key).filter(|f| f.is_foreign_method) {
            return Some(f.clone());
        }
        if ty.contains("::") {
            return None;
        }
        let suffix = format!("::{}", key);
        let mut matches = self.model.functions.iter()
            .filter(|(name, f)| f.is_foreign_method && name.ends_with(&suffix));
        let (_, f) = matches.next()?;
        if matches.next().is_none() { Some(f.clone()) } else { None }
    }

    fn report_unavailable_function(&mut self, f: &crate::ast::Function) -> bool {
        if !f.is_foreign_method && !f.is_prototype && f.target_templates.is_empty() {
            return false;
        }
        let name = match &f.scope {
            Some(scope) => format!("{}::{}", scope, f.name),
            None => f.name.clone(),
        };
        let reason = if !f.target_templates.is_empty() {
            "a target-template implementation cannot execute on the solve platform"
        } else {
            "no foreign binding is available on the solve platform"
        };
        let warning = format!("cannot execute `{}`: {}", name, reason);
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
        self.unavailable_foreign_calls += 1;
        true
    }

    /// Diagnose a direct solve-time call before an unevaluated expression can
    /// leave a solver-supplied default behind as though the call returned it.
    fn report_unavailable_expr(&mut self, expr: &Expr) -> bool {
        let f = match expr {
            Expr::Call(name, _) => self.resolve_function(name),
            Expr::Method(receiver, method, _) => match &**receiver {
                Expr::Path(path) => self.foreign_method(&path.segments, method),
                _ => None,
            },
            _ => None,
        };
        f.as_ref().is_some_and(|f| self.report_unavailable_function(f))
    }

    fn call_user_function(
        &mut self,
        f: crate::ast::Function,
        args: &[Expr],
        values: &mut BTreeMap<String, i64>,
    ) -> Option<i64> {
        let mut saved: Vec<(String, Option<i64>)> = Vec::new();
        let mut bindings = HashMap::new();
        for (i, p) in f.params.iter().enumerate() {
            saved.push((p.clone(), values.get(p).copied()));
            if let Some(Some(ty)) = f.ref_param_types.get(i) {
                let ty = ty.name();
                let instance = self.component_ref_instance(&ty, args.get(i));
                bindings.insert(p.clone(), ExecBinding::Reference { ty, instance });
                values.remove(p);
            } else {
                bindings.insert(p.clone(), ExecBinding::Scalar);
                let v = args
                    .get(i)
                    .and_then(|a| eval_value(a, values, self.model, self.seed))
                    .unwrap_or(0);
                values.insert(p.clone(), v);
            }
        }
        self.exec_bindings.push(bindings);
        self.ret_value = None;
        let _ = self.exec_stmts(&f.body, values);
        let ret = self.ret_value.take();
        self.exec_bindings.pop();
        for (p, old) in saved {
            match old {
                Some(v) => {
                    values.insert(p, v);
                }
                None => {
                    values.remove(&p);
                }
            }
        }
        ret
    }

    /// The declared width of an assignment target, following one level of
    /// struct field so `narrow.b` resolves through `narrow`'s type.
    fn exec_target_bits(&self, segments: &[String]) -> Option<i64> {
        let action = self.exec_action.as_ref()?;
        let first = segments.first()?;
        let f = action.fields.iter().find(|f| &f.name == first)?;
        let mut bits = f.bits;
        let mut ty = f.type_name.clone();
        for seg in &segments[1..] {
            let dt = self.lookup_type(&ty)?;
            let nf = dt.fields.iter().find(|x| &x.name == seg)?;
            bits = nf.bits;
            ty = nf.type_name.clone();
        }
        bits
    }

    /// The declared type name of an assignment target, resolved through one
    /// level of struct field exactly as `exec_target_bits` resolves a width.
    fn exec_target_type(&self, segments: &[String]) -> Option<String> {
        let action = self.exec_action.as_ref()?;
        let first = segments.first()?;
        let f = action.fields.iter().find(|f| &f.name == first)?;
        let mut ty = f.type_name.clone();
        for seg in &segments[1..] {
            let dt = self.lookup_type(&ty)?;
            let nf = dt.fields.iter().find(|x| &x.name == seg)?;
            ty = nf.type_name.clone();
        }
        Some(ty)
    }

    /// Which collection family a declared type name belongs to (PSS 7.9),
    /// resolving typedefs. `array<T, N>` and `list<T>` carry their element type
    /// in `elem_type`; `set<T>` and `map<K, V>` do not, so the family has to be
    /// read off the type name itself.
    fn coll_kind_of_type(&self, ty: &str) -> CollKind {
        let mut name = ty.to_string();
        for _ in 0..4 {
            let leaf = name.rsplit("::").next().unwrap_or(&name).to_string();
            // `map<int,int>` -> `map`; the template arguments are not part of
            // the family name.
            let base = leaf.split('<').next().unwrap_or(&leaf).trim().to_string();
            match base.as_str() {
                "array" => return CollKind::Array,
                "list" => return CollKind::List,
                "set" => return CollKind::Set,
                "map" => return CollKind::Map,
                _ => {}
            }
            let next = self
                .model
                .typedefs
                .get(&name)
                .or_else(|| self.model.typedefs.get(&leaf))
                .map(|t| t.name());
            match next {
                Some(n) => name = n,
                None => return CollKind::Other,
            }
        }
        CollKind::Other
    }

    /// The collection family of the variable (or member path) `segments` names.
    fn coll_kind(&self, segments: &[String]) -> CollKind {
        match self.exec_target_type(segments) {
            Some(ty) => self.coll_kind_of_type(&ty),
            None => CollKind::Other,
        }
    }

    /// `m = {k : v, ...}` — a map literal (PSS 4.8.3). The first element of each
    /// colon-separated pair is the key and the second is the value; when the
    /// same key appears more than once the last value wins. The map's size is
    /// the number of distinct keys, so entries live at `<base>[<key>]` and are
    /// never renumbered 0, 1, 2 the way an array's are.
    fn assign_map(&mut self, base: &str, items: &[Expr], values: &mut BTreeMap<String, i64>) {
        let mut entries: BTreeMap<i64, i64> = BTreeMap::new();
        for it in items {
            let pair = match it {
                Expr::Binary(op, k, v) if op == ":" => Some((k, v)),
                _ => None,
            };
            let Some((k, v)) = pair else {
                self.warnings.push(format!(
                    "map literal for `{}` has an item that is not a `key : value` pair; the map is left unchanged",
                    base
                ));
                return;
            };
            let key = eval_value(k, values, self.model, self.seed);
            let val = eval_value(v, values, self.model, self.seed);
            match (key, val) {
                (Some(kv), Some(vv)) => {
                    entries.insert(kv, vv);
                }
                _ => {
                    self.warnings.push(format!(
                        "map literal for `{}` has a key or value that could not be evaluated; the map is left unchanged",
                        base
                    ));
                    return;
                }
            }
        }
        // Drop the entries the previous contents of this map left behind: the
        // key set of a map is not a contiguous range, so it cannot be cleared
        // by walking `0..size`.
        let prefix = format!("{}[", base);
        let stale: Vec<String> = values
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in stale {
            values.remove(&k);
        }
        for (k, v) in &entries {
            values.insert(format!("{}[{}]", base, k), *v);
        }
        values.insert(format!("{}.size", base), entries.len() as i64);
    }

    /// The storage width (32 or 64) of a floating-point type, resolving
    /// typedefs. `None` for anything that is not a float.
    fn float_width_of(&self, ty: &str) -> Option<u32> {
        let mut name = ty.to_string();
        for _ in 0..4 {
            let leaf = name.rsplit("::").next().unwrap_or(&name).to_string();
            match leaf.as_str() {
                "float32" => return Some(32),
                "float64" => return Some(64),
                _ => {}
            }
            let next = self
                .model
                .typedefs
                .get(&name)
                .or_else(|| self.model.typedefs.get(&leaf))
                .map(|t| t.name());
            name = next?;
        }
        None
    }

    /// How a floating-point expression's stored image is to be read: a
    /// `float32` attribute holds a binary32 pattern, everything else in this
    /// engine (a `float64` attribute, a float literal, a `float_pkg` result) is
    /// a binary64 pattern. `None` means the expression is not a float at all.
    fn rhs_float_kind(&self, e: &Expr) -> Option<FloatKind> {
        match e {
            Expr::Binary(op, a, b) if matches!(op.as_str(), "+" | "-" | "*" | "/") => {
                (self.rhs_float_kind(a).is_some() || self.rhs_float_kind(b).is_some()).then_some(FloatKind::F64)
            }
            Expr::Float(_) => Some(FloatKind::F64),
            Expr::Unary(op, x) if op == "-" || op == "+" => self.rhs_float_kind(x),
            Expr::Path(p) => {
                match self
                    .exec_target_type(&p.segments)
                    .and_then(|t| self.float_width_of(&t))
                {
                    Some(32) => Some(FloatKind::F32),
                    Some(_) => Some(FloatKind::F64),
                    None => None,
                }
            }
            // The `float_pkg` functions take and return binary64 images.
            Expr::Call(name, _) => matches!(
                name.as_str(),
                "to_float"
                    | "log"
                    | "log10"
                    | "exp"
                    | "sqrt"
                    | "round"
                    | "floor"
                    | "ceil"
                    | "sin"
                    | "cos"
                    | "tan"
                    | "asin"
                    | "acos"
                    | "atan"
                    | "sinh"
                    | "cosh"
                    | "tanh"
                    | "asinh"
                    | "acosh"
                    | "atanh"
                    | "pow"
                    | "hypot"
            )
            .then_some(FloatKind::F64),
            _ => None,
        }
    }

    // Decode storage images before performing arithmetic, including mixed widths.
    fn float_operand(&self, expr: &Expr, values: &BTreeMap<String, i64>) -> Option<f64> {
        if let Expr::Binary(op, a, b) = expr {
            if self.rhs_float_kind(expr).is_some() {
                let (x, y) = (self.float_operand(a, values)?, self.float_operand(b, values)?);
                return Some(match op.as_str() {
                    "+" => x + y, "-" => x - y, "*" => x * y, "/" => x / y, _ => return None,
                });
            }
        }
        if let Expr::Unary(op, x) = expr {
            if op == "-" { return Some(-self.float_operand(x, values)?); }
        }
        let bits = eval_value(expr, values, self.model, self.seed)?;
        Some(match self.rhs_float_kind(expr) {
            Some(FloatKind::F32) => f32::from_bits(bits as u32) as f64,
            Some(FloatKind::F64) => f64::from_bits(bits as u64),
            None => bits as f64,
        })
    }

    /// Give every `chandle` attribute in scope a distinct opaque handle value
    /// (PSS 6.4). A chandle is an opaque pointer to a foreign object: it has no
    /// arithmetic meaning, but it must still compare equal to itself and
    /// unequal to a *different* handle. It used to carry no value at all, so
    /// `h == h` evaluated to nothing and read back as 0.
    fn seed_chandles(&mut self, action: &Action, values: &mut BTreeMap<String, i64>) {
        let mut paths: Vec<String> = Vec::new();
        let mut visited: Vec<String> = Vec::new();
        for f in &action.fields {
            Self::collect_chandles(&self.model, f, "", 0, &mut visited, &mut paths);
        }
        for p in paths {
            if values.contains_key(&p) {
                continue;
            }
            // Allocated from the same handle table `make_handle_from_*` uses, so
            // a chandle value is unique and never collides with a real handle.
            let idx = self.handle_seq;
            self.handle_seq += 1;
            values.insert(format!("__h.{}.addr", idx), 0);
            values.insert(format!("__h.{}.abs", idx), 1);
            values.insert(format!("__h.{}.tag", idx), 0);
            values.insert(p, idx);
        }
    }

    /// Collect the paths of `chandle` attributes, descending into struct-typed
    /// members one level at a time.
    fn collect_chandles(
        model: &Model,
        f: &Field,
        prefix: &str,
        depth: usize,
        visited: &mut Vec<String>,
        out: &mut Vec<String>,
    ) {
        if depth > 4 {
            return;
        }
        let path = if prefix.is_empty() {
            f.name.clone()
        } else {
            format!("{}.{}", prefix, f.name)
        };
        let leaf = f.type_name.rsplit("::").next().unwrap_or(&f.type_name);
        if leaf == "chandle" {
            out.push(path);
            return;
        }
        if let crate::ir::TypeCategory::Struct(key) = &f.category {
            if let Some(t) = model.types.get(key) {
                if visited.contains(&t.name) {
                    return;
                }
                visited.push(t.name.clone());
                for sub in &t.fields {
                    Self::collect_chandles(model, sub, &path, depth + 1, visited, out);
                }
                visited.pop();
            }
        }
    }

    /// Evaluate an expression as a string, if it is one (PSS 7.2, 8.6.3).
    ///
    /// Handles a literal, a string variable, concatenation with `+`, and the
    /// sub-string operator: `s[i]`, `s[i..j]` (both ends inclusive), `s[i..]`
    /// and `s[..j]`.
    fn eval_string(&self, e: &crate::ast::Expr) -> Option<String> {
        use crate::ast::Expr;
        match e {
            Expr::Str(s) => Some(s.clone()),
            Expr::Path(p) => self.strings.get(&p.segments.join(".")).cloned(),
            Expr::Binary(op, a, b) if op == "+" => {
                Some(format!("{}{}", self.eval_string(a)?, self.eval_string(b)?))
            }
            Expr::Method(recv, name, args) if args.is_empty() => match name.as_str() {
                "upper" => Some(self.eval_string(recv)?.to_ascii_uppercase()),
                "lower" => Some(self.eval_string(recv)?.to_ascii_lowercase()),
                _ => None,
            },
            Expr::Index(base, idx) => {
                if let (Expr::Path(p), Expr::Int(i)) = (&**base, &**idx) {
                    let key = format!("{}[{i}]", p.segments.join("."));
                    if let Some(s) = self.strings.get(&key) { return Some(s.clone()); }
                }
                let s = self.eval_string(base)?;
                let chars: Vec<char> = s.chars().collect();
                let n = chars.len() as i64;
                let (lo, hi) = match &**idx {
                    // `s[i]` — one character.
                    Expr::Int(i) => (*i, *i),
                    // `s[lo..hi]`, `s[lo..]`, `s[..hi]` — ends inclusive.
                    Expr::Range(l, h) => {
                        let lo = match &**l {
                            Expr::Int(v) => *v,
                            _ => 0,
                        };
                        let hi = match &**h {
                            Expr::Int(v) if *v != i64::MAX => *v,
                            _ => n - 1,
                        };
                        (lo, hi)
                    }
                    _ => return None,
                };
                if lo < 0 || hi < lo || lo >= n {
                    return None;
                }
                let hi = hi.min(n - 1);
                Some(chars[lo as usize..=hi as usize].iter().collect())
            }
            _ => None,
        }
    }

    fn exec_one(&mut self, st: &ExecStmt, values: &mut BTreeMap<String, i64>) -> Flow {
        match st {
            ExecStmt::RefDecl { name, ty, init } => {
                let ty = ty.name();
                let instance = self.component_ref_instance(&ty, init.as_ref());
                if let Some(scope) = self.exec_bindings.last_mut() {
                    scope.insert(name.clone(), ExecBinding::Reference { ty, instance });
                }
                Flow::Normal
            }
            ExecStmt::Decl { name, init, .. } => {
                if let Some(scope) = self.exec_bindings.last_mut() {
                    scope.insert(name.clone(), ExecBinding::Scalar);
                }
                // Record what this shadows so the block can restore it, then
                // evaluate the initialiser into the local.
                let prior = values.get(name).copied();
                if let Some(scope) = self.decl_scopes.last_mut() {
                    scope.push((name.clone(), prior));
                }
                if init.as_ref().is_some_and(|e| self.report_unavailable_expr(e)) {
                    values.remove(name);
                    return Flow::Normal;
                }
                let v = match init {
                    Some(e) => {
                    let model = self.model;
                    let seed = self.seed;
                    eval_value(e, values, model, seed).unwrap_or(0)
                }
                    None => 0,
                };
                values.insert(name.clone(), v);
                Flow::Normal
            }
            ExecStmt::Assign(path, rhs) => {
                // A direct reference assignment rebinds the local handle. A
                // member assignment below updates the object it designates.
                if let [name] = path.segments.as_slice() {
                    if let Some(ExecBinding::Reference { ty, .. }) = self.exec_binding(name).cloned() {
                        let instance = self.component_ref_instance(&ty, Some(rhs));
                        if let Some(scope) = self.exec_bindings.iter_mut().rev().find(|s| s.contains_key(name)) {
                            scope.insert(name.clone(), ExecBinding::Reference { ty, instance });
                        }
                        return Flow::Normal;
                    }
                }
                let base = match self.ref_member_key(path) {
                    Some(Ok(key)) if self.in_component_init => key,
                    Some(Ok(_)) => {
                        self.warnings.push("writing a component reference is only supported during component initialization".into());
                        return Flow::Normal;
                    }
                    Some(Err(reason)) => {
                        self.warnings.push(reason);
                        return Flow::Normal;
                    }
                    None => path.segments.join("."),
                };
                // Keep the normal expression evaluator unchanged. A direct
                // alias-member read deliberately uses the exact instance key,
                // never its permissive leaf-name fallback.
                let rhs_value;
                let rhs = if let Expr::Path(source) = rhs {
                    match self.ref_member_key(source) {
                        Some(Ok(key)) => {
                            if let Some(value) = values.get(&key) {
                                rhs_value = Expr::Int(*value);
                                &rhs_value
                            } else {
                                self.warnings.push(format!("ref member {} has no evaluated value", source));
                                return Flow::Normal;
                            }
                        }
                        Some(Err(reason)) => {
                            self.warnings.push(reason);
                            return Flow::Normal;
                        }
                        None => rhs,
                    }
                } else {
                    rhs
                };
                if self.report_unavailable_expr(rhs) {
                    values.remove(&base);
                    self.strings.remove(&base);
                    return Flow::Normal;
                }
                // A string assignment is carried in the string store rather than
                // the numeric one (PSS 7.2).
                // `y = f(...)` where `f` is a user function (PSS 22.1).
                if let crate::ast::Expr::Call(fname, fargs) = rhs {
                    if let Some(f) = self.resolve_function(fname) {
                        if let Some(v) = self.call_user_function(f, fargs, values) {
                            values.insert(base.clone(), v);
                            return Flow::Normal;
                        }
                    }
                }
                // `tag = get_tag(handle)` — the tag of the region the claim came
                // from, as a string (PSS 24.10.8).
                if let crate::ast::Expr::Call(fname, fargs) = rhs {
                    if fname == "get_tag" && fargs.len() == 1 {
                        // The handle may itself be built by a call, which only
                        // the engine can allocate.
                        let h = match &fargs[0] {
                            crate::ast::Expr::Call(inner, iargs) => {
                                self.alloc_handle(inner, iargs, values)
                            }
                            other => eval_value(other, values, self.model, self.seed),
                        };
                        if let Some(h) = h {
                            if let Some(idx) = values.get(&format!("__h.{}.tag", h)).copied() {
                                if let Some(t) = self
                                    .model
                                    .addr_regions
                                    .get(idx as usize)
                                    .and_then(|r| r.tag.clone())
                                {
                                    self.strings.insert(base.clone(), t);
                                    return Flow::Normal;
                                }
                            }
                        }
                    }
                }
                // `format(fmt, args...)` — printf-style string building
                // (PSS 22.2). Supports %d, %x, %s and %%.
                if let crate::ast::Expr::Call(fname, fargs) = rhs {
                    if fname == "format" && !fargs.is_empty() {
                        if let crate::ast::Expr::Str(fmt) = &fargs[0] {
                            let out = self.format_text(fmt, &fargs[1..], values);
                            self.strings.insert(base.clone(), out);
                            return Flow::Normal;
                        }
                    }
                }
                if self.assign_string_method(&base, rhs, values) { return Flow::Normal; }
                if let Expr::Template(template) = rhs {
                    if let Some(s) = text::repeat_text(template, values, self.model, self.seed) {
                        self.strings.insert(base, s);
                    } else {
                        self.warnings.push("unsupported or excessive string directive".into());
                    }
                    return Flow::Normal;
                }
                if let Some(sv) = self.eval_string(rhs) {
                    self.strings.insert(base.clone(), sv);
                    return Flow::Normal;
                }
                // `s.length()` / `s.size()` on a string gives a number (PSS 7.2).
                if let crate::ast::Expr::Method(recv, m, args) = rhs {
                    if args.is_empty() && (m == "length" || m == "size") {
                        if let Some(sv) = self.eval_string(recv) {
                            values.insert(base.clone(), sv.chars().count() as i64);
                            return Flow::Normal;
                        }
                    }
                }
                // `m = {k : v, ...};` gives a map its entries (PSS 4.8.3). This
                // must come before the positional branch below: a map's entries
                // are keyed, so numbering them 0, 1, 2 would report the wrong
                // size and put every value under the wrong key.
                if let Expr::List(items) = rhs {
                    if self.coll_kind(&path.segments) == CollKind::Map {
                        self.assign_map(&base, items, values);
                        return Flow::Normal;
                    }
                }
                // `L = {a, b, c};` gives a collection its elements (PSS 8.5).
                if let Expr::List(items) = rhs {
                    for i in 0..MAX_LIST {
                        values.remove(&format!("{}[{}]", base, i));
                    }
                    // In a set each value is counted once, however many times it
                    // appears in the literal (PSS 4.8.2), so the elements are
                    // compacted as they are stored instead of being numbered by
                    // their position in the literal.
                    if self.coll_kind(&path.segments) == CollKind::Set {
                        let mut kept: Vec<i64> = Vec::new();
                        for it in items.iter() {
                            if let Some(v) = eval_value(it, values, self.model, self.seed) {
                                if !kept.contains(&v) {
                                    kept.push(v);
                                }
                            }
                        }
                        for (i, v) in kept.iter().enumerate() {
                            values.insert(format!("{}[{}]", base, i), *v);
                        }
                        values.insert(format!("{}.size", base), kept.len() as i64);
                        return Flow::Normal;
                    }
                    for (i, it) in items.iter().enumerate() {
                        if let Some(v) = eval_value(it, values, self.model, self.seed) {
                            values.insert(format!("{}[{}]", base, i), v);
                        }
                    }
                    values.insert(format!("{}.size", base), items.len() as i64);
                    return Flow::Normal;
                }
                // Address operations that allocate a handle (PSS 24.7.1.2.1,
                // 24.10.4) run here, where the engine can extend its handle
                // table.
                if let Expr::Method(recv, name, args) = rhs {
                    if let Expr::Path(recv) = recv.as_ref() {
                        if let Some(handle) = self.alloc_region_method(recv, name, args, values) {
                            values.insert(base, handle);
                            return Flow::Normal;
                        }
                    }
                }
                if let Expr::Call(name, args) = rhs {
                    if let Some(v) = self.alloc_handle(name, args, values) {
                        values.insert(base, v);
                        return Flow::Normal;
                    }
                }
                let numeric = if self.rhs_float_kind(rhs).is_some() && matches!(rhs, Expr::Binary(..) | Expr::Unary(..)) {
                    self.float_operand(rhs, values).map(|v| v.to_bits() as i64)
                } else {
                    eval_value(rhs, values, self.model, self.seed)
                };
                if let Some(v) = numeric {
                    // A `float32` attribute stores a 32-bit IEEE-754 word, so the
                    // value it holds is the **binary32** pattern (PSS 6.1.1;
                    // `float_pkg`'s storage type is 4 bytes): 6.0 stores
                    // 0x40C00000 = 1086324736, not the binary64 image
                    // 0x4018000000000000 = 4618441417868443648. `float64`
                    // storage is unchanged. Assigning between the two widths
                    // converts, so a value copied from a `float32` attribute is
                    // not mistaken for a binary64 image.
                    let target_w = self
                        .exec_target_type(&path.segments)
                        .and_then(|t| self.float_width_of(&t));
                    let v = match (target_w, self.rhs_float_kind(rhs)) {
                        (Some(32), Some(FloatKind::F64)) => {
                            (f64::from_bits(v as u64) as f32).to_bits() as i64
                        }
                        (Some(64), Some(FloatKind::F32)) => {
                            (f32::from_bits(v as u32) as f64).to_bits() as i64
                        }
                        _ => v,
                    };
                    // A sized field holds its declared width: assigning 200 to a
                    // `bit[4]` leaves 8 (PSS 7.2). This was not applied, so an
                    // over-wide value was stored verbatim.
                    let v = match self.exec_target_bits(&path.segments) {
                        Some(n) if n > 0 && n < 64 => {
                            if self.exec_target_type(&path.segments).as_deref() == Some("int") {
                                (v << (64 - n)) >> (64 - n)
                            } else {
                                (v as u64 & ((1u64 << n) - 1)) as i64
                            }
                        }
                        _ => v,
                    };
                    values.insert(base, v);
                } else if solver::has_cast(rhs) {
                    self.warnings.push(format!("unsupported or unevaluated cast: {}", solver::render_expr(rhs)));
                    values.remove(&base);
                }
                Flow::Normal
            }
            ExecStmt::If(cond, then, els) => {
                match eval_condition_opt(cond, values, self.model, self.seed) {
                    Some(true) => self.exec_stmts(then, values),
                    Some(false) => self.exec_stmts(els, values),
                    None => Flow::Normal,
                }
            }
            ExecStmt::Repeat { count, body } => {
                let n = eval_value(count, values, self.model, self.seed)
                    .unwrap_or(1)
                    .clamp(0, MAX_EXEC_LOOP);
                for _ in 0..n {
                    match self.exec_stmts(body, values) {
                        Flow::Break => break,
                        Flow::Return => return Flow::Return,
                        _ => {}
                    }
                }
                Flow::Normal
            }
            ExecStmt::RepeatWhile { body, cond } => {
                for _ in 0..MAX_EXEC_LOOP {
                    match self.exec_stmts(body, values) {
                        Flow::Break => break,
                        Flow::Return => return Flow::Return,
                        _ => {}
                    }
                    if eval_condition_opt(cond, values, self.model, self.seed) != Some(true) {
                        break;
                    }
                }
                Flow::Normal
            }
            ExecStmt::Foreach { var, iter, body } => {
                let base = match iter {
                    Expr::Path(p) => p.segments.join("."),
                    _ => return Flow::Normal,
                };
                let n = *values.get(&format!("{}.size", base)).unwrap_or(&0);
                for i in 0..n.min(MAX_LIST) {
                    let mut local = values.clone();
                    if !var.is_empty() {
                        local.insert(var.clone(), i);
                    }
                    let f = self.exec_stmts(body, &mut local);
                    // Copy back anything the body changed except the iterator.
                    for (k, v) in local {
                        if Some(&k) != Some(var).filter(|_| !var.is_empty()) {
                            values.insert(k, v);
                        }
                    }
                    match f {
                        Flow::Break => break,
                        Flow::Return => return Flow::Return,
                        _ => {}
                    }
                }
                Flow::Normal
            }
            ExecStmt::Match { subject, arms } => {
                let v = eval_value(subject, values, self.model, self.seed);
                for (guard, body) in arms {
                    let hit = match guard {
                        None => true,
                        // A guard may be a single value, a range (`[4..7]`) or a
                        // set (`{1, 2}`). Comparing by equality only meant a
                        // range arm could never be selected (PSS 11.4.6).
                        Some(g) => match v {
                            Some(a) => range_matches(g, a, values, self.model),
                            None => false,
                        },
                    };
                    if hit {
                        return self.exec_stmts(body, values);
                    }
                }
                Flow::Normal
            }
            ExecStmt::Break => Flow::Break,
            ExecStmt::Continue => Flow::Continue,
            ExecStmt::Return(e) => {
                self.ret_value = e.as_ref().and_then(|x| {
                    if self.report_unavailable_expr(x) {
                        None
                    } else {
                        eval_value(x, values, self.model, self.seed)
                    }
                });
                Flow::Return
            }
            ExecStmt::Randomize(stmt) => {
                self.exec_randomize(stmt, values);
                Flow::Normal
            }
            ExecStmt::Yield => Flow::Normal,
            ExecStmt::Call(name, args) => {
                // A user `function` / `task` runs its body (PSS 22.1).
                if let Some(f) = self.resolve_function(name) {
                    if !self.report_unavailable_function(&f) {
                        self.call_user_function(f, args, values);
                    }
                    return Flow::Normal;
                }
                if let Some((receiver, method)) = name.rsplit_once('.') {
                    let path: Vec<_> = receiver.split('.').map(str::to_string).collect();
                    if let Some(f) = self.foreign_method(&path, method) {
                        self.report_unavailable_function(&f);
                        return Flow::Normal;
                    }
                }
                self.exec_call(name, args, values);
                Flow::Normal
            }
            ExecStmt::Raw(_) => Flow::Normal,
        }
    }

    /// Executor claims select an execution context, not an address region
    /// (PSS 3.1 §21.7.2.1). Check the unparameterized type and base chain
    /// before the legacy address-claim classifier.
    fn is_executor_claim_type(&self, ty: &str) -> bool {
        let mut cur = ty;
        for _ in 0..8 {
            let unparameterized = cur.split('<').next().unwrap_or(cur);
            if unparameterized.rsplit("::").next() == Some("executor_claim_s") {
                return true;
            }
            let Some(base) = self.lookup_type(cur)
                .or_else(|| self.lookup_type(unparameterized))
                .and_then(|decl| decl.base.as_deref())
            else {
                return false;
            };
            cur = base;
        }
        false
    }

    /// True when a type is an address claim (PSS 24.8.1): its name says so, or
    /// its base chain reaches `addr_claim_base_s`.
    fn is_claim_type(&self, ty: &str) -> bool {
        let leaf = ty.rsplit("::").next().unwrap_or(ty).to_string();
        if leaf.contains("claim") {
            return true;
        }
        let mut cur = leaf;
        for _ in 0..8 {
            match self.lookup_type(&cur) {
                Some(dt) => match &dt.base {
                    Some(b) if b.contains("claim") => return true,
                    Some(b) => cur = b.rsplit("::").next().unwrap_or(b).to_string(),
                    None => return false,
                },
                None => return false,
            }
        }
        false
    }

    /// Allocate `size` bytes from the model's address regions, first fit
    /// (PSS 24.8). Returns the absolute address.
    /// Allocate `size` bytes from a region whose trait values satisfy the
    /// claim's trait constraints (PSS 24.8.6). A region is a candidate when
    /// every trait the claim constrains matches the region's value; a region
    /// that does not set an attribute is not a candidate for it.
    fn alloc_claim(&mut self, size: i64, alignment: i64, want: &BTreeMap<String, i64>) -> Option<(i64, usize)> {
        if size <= 0 || !u64::try_from(alignment).ok()?.is_power_of_two() {
            return None;
        }
        self.claim_cursor.resize(self.model.addr_regions.len(), 0);
        for (index, region) in self.model.addr_regions.iter().enumerate() {
            if self.nonallocatable_regions.contains(&index)
                || !want.iter().all(|(attr, v)| region.traits.get(attr) == Some(v))
            {
                continue;
            }
            let used = self.claim_cursor[index];
            let Some(start) = region.base.checked_add(used) else { continue };
            let residue = start.rem_euclid(alignment);
            let padding = if residue == 0 { 0 } else { alignment - residue };
            let Some(address) = start.checked_add(padding) else { continue };
            let Some(end) = used.checked_add(padding).and_then(|n| n.checked_add(size)) else { continue };
            if end <= region.size && address.checked_add(size).is_some() {
                self.claim_cursor[index] = end;
                return Some((address, index));
            }
        }
        None
    }

    /// A declared type by name: the resolved key first, then any type whose
    /// leaf name matches.
    fn lookup_type(&self, name: &str) -> Option<&crate::ir::DataType> {
        let key = self.model.resolve(name);
        if let Some(dt) = self.model.types.get(&key) {
            return Some(dt);
        }
        let leaf = name.rsplit("::").next().unwrap_or(name);
        self.model
            .types
            .iter()
            .find(|(k, _)| k.rsplit("::").next() == Some(leaf))
            .map(|(_, v)| v)
    }

    /// `read_bytes(h, data, size)` and `read_struct(h, s)` — read from memory
    /// into the caller's argument (PSS 24.10.9.3, 24.10.9.4).
    fn exec_mem_read(&mut self, name: &str, args: &[Expr], values: &mut BTreeMap<String, i64>) {
        let method = name.rsplit_once('.').map(|(_, m)| m).unwrap_or(name);
        let arg = |k: usize| args.get(k).and_then(|a| eval_value(a, values, self.model, self.seed));
        let h = match arg(0) {
            Some(h) => h,
            None => return,
        };
        let base = match values.get(&format!("__h.{}.addr", h)).copied() {
            Some(a) => a,
            None => return,
        };
        let target = match args.get(1) {
            Some(Expr::Path(p)) => p.segments.join("."),
            _ => return,
        };
        let byte = |values: &BTreeMap<String, i64>, a: i64| {
            values.get(&format!("__mem.{}", a)).copied().unwrap_or(0) & 0xFF
        };
        match method {
            "read_bytes" => {
                let n = arg(2).unwrap_or(0).max(0);
                for i in 0..n {
                    let b = byte(values, base + i);
                    values.insert(format!("{}[{}]", target, i), b);
                }
                values.insert(format!("{}.size", target), n);
            }
            "read_struct" => {
                let ty = match self.var_type(&target) {
                    Some(t) => t,
                    None => return,
                };
                let fields = self.packed_fields(&ty);
                let total: i64 = fields.iter().map(|(_, o, w)| o + w).max().unwrap_or(0);
                let nbytes = (total + 7) / 8;
                let mut word: i64 = 0;
                for i in 0..nbytes {
                    word |= byte(values, base + i) << (8 * i);
                }
                for (fname, off, w) in &fields {
                    let mask = if *w >= 64 { -1i64 } else { (1i64 << w) - 1 };
                    values.insert(format!("{}.{}", target, fname), (word >> off) & mask);
                }
            }
            _ => {}
        }
    }

    /// The declared type of a variable, searched across the model's actions and
    /// components. Used to lay a packed struct out over memory.
    fn var_type(&self, path: &str) -> Option<String> {
        let leaf = path.rsplit('.').next().unwrap_or(path);
        for c in self.model.components.values() {
            for f in &c.fields {
                if f.name == leaf {
                    return Some(f.type_name.clone());
                }
            }
        }
        for a in self.model.actions.values() {
            for f in &a.fields {
                if f.name == leaf {
                    return Some(f.type_name.clone());
                }
            }
        }
        None
    }

    /// `(field name, offset, width)` for a packed struct, packed little-endian
    /// from the least-significant bit in declaration order (PSS 24.10.1).
    fn packed_fields(&self, type_name: &str) -> Vec<(String, i64, i64)> {
        let mut out = Vec::new();
        let dt = match self.lookup_type(type_name) {
            Some(d) => d,
            None => return out,
        };
        let mut off = 0i64;
        for f in &dt.fields {
            let w = f.bits.unwrap_or(1);
            out.push((f.name.clone(), off, w));
            off += w;
        }
        out
    }

    /// `write8` / `write16` / `write32` / `write64` / `write_bytes` / `write_struct`
    /// — store bytes little-endian at the handle's address (PSS 24.10.9.2-24.10.9.4).
    fn exec_mem_write(&mut self, name: &str, args: &[Expr], values: &mut BTreeMap<String, i64>) {
        let method = name.rsplit_once('.').map(|(_, m)| m).unwrap_or(name).to_string();
        let method = method.as_str();
        let arg = |k: usize| args.get(k).and_then(|a| eval_value(a, values, self.model, self.seed));
        let h = match arg(0) {
            Some(h) => h,
            None => return,
        };
        let base = match values.get(&format!("__h.{}.addr", h)).copied() {
            Some(a) => a,
            None => return,
        };
        // `write_struct(h, s)` lays the packed struct out and stores its bytes
        // (PSS 24.10.9.4).
        if method == "write_struct" {
            let vpath = match args.get(1) {
                Some(Expr::Path(p)) => p.segments.join("."),
                _ => return,
            };
            let ty = match self.var_type(&vpath) {
                Some(t) => t,
                None => return,
            };
            let fields = self.packed_fields(&ty);
            let mut word: i64 = 0;
            let mut total = 0i64;
            for (fname, off, w) in &fields {
                if let Some(v) = values.get(&format!("{}.{}", vpath, fname)).copied() {
                    let mask = if *w >= 64 { -1i64 } else { (1i64 << w) - 1 };
                    word |= (v & mask) << off;
                }
                total = total.max(off + w);
            }
            let nbytes = (total + 7) / 8;
            for i in 0..nbytes {
                values.insert(
                    format!("__mem.{}", base + i),
                    (word >> (8 * i)) & 0xFF,
                );
            }
            return;
        }
        let bytes: Vec<i64> = match method {
            "write8" => vec![arg(1).unwrap_or(0) & 0xFF],
            "write16" => (0..2).map(|i| (arg(1).unwrap_or(0) >> (8 * i)) & 0xFF).collect(),
            "write32" => (0..4).map(|i| (arg(1).unwrap_or(0) >> (8 * i)) & 0xFF).collect(),
            "write64" => (0..8).map(|i| (arg(1).unwrap_or(0) >> (8 * i)) & 0xFF).collect(),
            "write_bytes" => match args.get(1) {
                Some(Expr::List(items)) => items
                    .iter()
                    .filter_map(|i| eval_value(i, values, self.model, self.seed))
                    .map(|v| v & 0xFF)
                    .collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        for (i, b) in bytes.iter().enumerate() {
            values.insert(format!("__mem.{}", base + i as i64), *b);
        }
    }

    fn alloc_region_method(
        &mut self,
        receiver: &Path,
        method: &str,
        args: &[Expr],
        values: &mut BTreeMap<String, i64>,
    ) -> Option<i64> {
        if args.len() != 1 || receiver.segments.len() != 1
            || !matches!(method, "add_region" | "add_nonallocatable_region")
        {
            return None;
        }
        let component = self.model.component(self.exec_component.as_deref()?)?;
        let field = component.fields.iter().find(|f| f.name == receiver.segments[0])?;
        let base = field.type_name.split('<').next()?.rsplit("::").next()?;
        if !matches!(base, "contiguous_addr_space_c" | "transparent_addr_space_c") {
            return None;
        }
        self.alloc_handle(method, args, values)
    }

    /// Allocate an address handle: `add_region`, `add_nonallocatable_region`,
    /// `make_handle_from_claim` and `make_handle_from_handle` (PSS 24.7.1.2,
    /// 24.10.4). Returns the new handle's index.
    fn alloc_handle(
        &mut self,
        name: &str,
        args: &[Expr],
        values: &mut BTreeMap<String, i64>,
    ) -> Option<i64> {
        let arg = |k: usize| args.get(k).and_then(|a| eval_value(a, values, self.model, self.seed));
        let (addr, tag) = match name {
            "add_region" | "add_nonallocatable_region" => {
                let region = match args.first() {
                    Some(Expr::Path(p)) => p.segments.join("."),
                    _ => return None,
                };
                let leaf = region.rsplit('.').next().unwrap_or(&region);
                let runtime_base = values.get(&format!("{}.addr", region)).copied();
                let found = self.model.addr_regions.iter().position(|r| {
                    (r.name == region || r.name == leaf || r.name.ends_with(&format!(".{}", leaf)))
                        && runtime_base.map_or(true, |base| r.base == base)
                });
                let base = runtime_base.or_else(|| found.map(|i| self.model.addr_regions[i].base))?;
                if name == "add_nonallocatable_region" {
                    if let Some(index) = found {
                        self.nonallocatable_regions.insert(index);
                    }
                }
                (base, found.map(|i| i as i64).unwrap_or(0))
            }
            "make_handle_from_claim" => {
                let claim = match args.first() {
                    Some(Expr::Path(p)) => p.segments.join("."),
                    _ => return None,
                };
                let base = values
                    .get(&format!("{}.addr", claim))
                    .copied()
                    .or_else(|| {
                        let leaf = claim.rsplit('.').next().unwrap_or(&claim);
                        self.model
                            .addr_regions
                            .iter()
                            .find(|r| r.name == leaf)
                            .map(|r| r.base)
                    })
                    .unwrap_or(0);
                let region = values
                    .get(&format!("__claim.{}.region", claim))
                    .copied()
                    .unwrap_or(0);
                (base, region)
            }
            "make_handle_from_handle" => {
                let h = arg(0)?;
                (values.get(&format!("__h.{}.addr", h)).copied().unwrap_or(0), 0)
            }
            _ => return None,
        };
        let offset = match name {
            "make_handle_from_claim" | "make_handle_from_handle" => arg(1).unwrap_or(0),
            _ => 0,
        };
        let absolute = addr.checked_add(offset)?;
        let idx = self.handle_seq;
        self.handle_seq += 1;
        values.insert(format!("__h.{}.addr", idx), absolute);
        // PSS 21.13.7: `addr_value_abs` is a *boolean* — true when the absolute
        // address is available, which it is for a handle inside a transparent
        // region. The address itself is `__h.<n>.addr` (see `addr_value`).
        let absolute_known = values
            .get(&format!("__h.{}.abs", idx))
            .copied()
            .unwrap_or(0);
        values.insert(format!("__h.{}.abs", idx), absolute_known.max(1));
        values.insert(format!("__h.{}.tag", idx), tag);
        Some(idx)
    }

    /// The register component a path names, if it names a register
    /// (`reg_c<R, ACC, SZ>`, PSS 24.11.1).
    fn register_component(&self, path: &str) -> Option<&crate::ir::Component> {
        let leaf = path.rsplit('.').next().unwrap_or(path);
        let by_type = |ty: &str| -> Option<&crate::ir::Component> {
            let key = self.model.resolve(ty);
            self.model
                .components
                .get(&key)
                .filter(|rc| rc.reg_value_type.is_some())
        };
        for c in self.model.components.values() {
            // A register instance may be a sub-component or a plain field.
            for (name, ty) in &c.subcomponents {
                if name == leaf {
                    if let Some(rc) = by_type(ty) {
                        return Some(rc);
                    }
                }
            }
            for f in &c.fields {
                if f.name == leaf {
                    if let Some(rc) = by_type(&f.type_name) {
                        return Some(rc);
                    }
                }
            }
        }
        None
    }

    /// `(offset, width)` of a field within a register's value type, packed
    /// little-endian: the first declared field occupies the least-significant
    /// bits (PSS 24.10.1).
    fn register_field_layout(&self, path: &str, field: &str) -> Option<(i64, i64)> {
        let comp = self.register_component(path)?;
        let vtype = comp.reg_value_type.as_ref()?;
        let dt = self.lookup_type(vtype)?;
        let mut off = 0i64;
        for f in &dt.fields {
            let w = f.bits.unwrap_or(1);
            if f.name == field {
                return Some((off, w));
            }
            off += w;
        }
        None
    }

    /// `write`, `write_val`, `write_masked`, `write_val_masked`, `write_field`
    /// (PSS 24.11.1).
    fn exec_register_write(&mut self, name: &str, args: &[Expr], values: &mut BTreeMap<String, i64>) {
        let (recv, method) = match name.rsplit_once('.') {
            Some(parts) => parts,
            None => return,
        };
        let size = self
            .register_component(recv)
            .and_then(|c| c.reg_size)
            .unwrap_or(64);
        let full = if size >= 64 { -1i64 } else { (1i64 << size) - 1 };
        let arg = |k: usize| args.get(k).and_then(|a| eval_value(a, values, self.model, self.seed));
        let cur = values.get(recv).copied().unwrap_or(0);
        match method {
            "write" | "write_val" => {
                if let Some(v) = arg(0) {
                    values.insert(recv.to_string(), v & full);
                }
            }
            // REG_VAL(new) = (REG_VAL(current) & ~mask) | (val & mask)
            "write_masked" | "write_val_masked" => {
                if let (Some(m), Some(v)) = (arg(0), arg(1)) {
                    values.insert(recv.to_string(), (cur & !m) | (v & m));
                }
            }
            "write_field" => {
                let fname = match args.first() {
                    Some(Expr::Str(s)) => s.clone(),
                    _ => return,
                };
                let (off, width) = self.register_field_layout(recv, &fname).unwrap_or((0, size));
                let mask = if width >= 64 { -1i64 } else { (1i64 << width) - 1 };
                if let Some(v) = arg(1) {
                    values.insert(
                        recv.to_string(),
                        (cur & !(mask << off)) | ((v & mask) << off),
                    );
                }
            }
            "write_fields" => {
                // `write_fields(list<string>, list<bit[SZ]>)` — pairs from the
                // two collections the caller built.
                let names: Vec<String> = match args.first() {
                    Some(Expr::List(items)) => items
                        .iter()
                        .filter_map(|i| match i {
                            Expr::Str(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let vals: Vec<i64> = match args.get(1) {
                    Some(Expr::List(items)) => items
                        .iter()
                        .filter_map(|i| eval_value(i, values, self.model, self.seed))
                        .collect(),
                    _ => Vec::new(),
                };
                let mut reg = cur;
                for (fname, v) in names.iter().zip(vals.iter()) {
                    if let Some((off, width)) = self.register_field_layout(recv, fname) {
                        let mask = if width >= 64 { -1i64 } else { (1i64 << width) - 1 };
                        reg = (reg & !(mask << off)) | ((v & mask) << off);
                    }
                }
                values.insert(recv.to_string(), reg);
            }
            _ => {}
        }
    }

    /// One `exec` method call, e.g. `q.push_back(v)`.
    fn exec_call(&mut self, name: &str, args: &[Expr], values: &mut BTreeMap<String, i64>) {
        // Address-space write primitives (PSS 24.10.9.2, 24.10.9.3).
        // The primitives are free functions (`write32(h, v)`), not methods.
        if matches!(
            name.rsplit_once('.').map(|(_, m)| m).unwrap_or(name),
            "write8" | "write16" | "write32" | "write64" | "write_bytes" | "write_struct"
        ) {
            self.exec_mem_write(name, args, values);
            return;
        }

        // Read operations that write into their argument (PSS 24.10.9.3,
        // 24.10.9.4): `read_bytes(h, data, size)` and `read_struct(h, s)`.
        if matches!(
            name.rsplit_once('.').map(|(_, m)| m).unwrap_or(name),
            "read_bytes" | "read_struct"
        ) {
            self.exec_mem_read(name, args, values);
            return;
        }

        // Register access functions (PSS 24.11.1, Syntax 145).
        if matches!(
            name.rsplit_once('.').map(|(_, m)| m),
            Some("write")
                | Some("write_val")
                | Some("write_masked")
                | Some("write_val_masked")
                | Some("write_field")
                | Some("write_fields")
        ) {
            self.exec_register_write(name, args, values);
            return;
        }

        // Standard library messaging (PSS Syntax 106-110): recorded so the
        // scenario can report what the model asked to log.
        match name {
            "print" | "message" | "error" | "fatal" => {
                let text = self.render_call_args(args, values);
                let level = match name {
                    "error" => "ERROR",
                    "fatal" => "FATAL",
                    _ => "INFO",
                };
                self.messages.push(format!("{}: {}", level, text));
                return;
            }
            "file_open" | "file_close" | "file_write" | "file_write_lines"
            | "file_flush" | "file_read" | "file_read_lines" => {
                // File operations have no effect on the scenario.
                return;
            }
            _ => {}
        }
        let (recv, method) = match name.rsplit_once('.') {
            Some(parts) => parts,
            None => return,
        };
        if matches!(method, "add_region" | "add_nonallocatable_region") {
            let receiver = Path::new(recv.split('.').map(str::to_owned).collect());
            if self.alloc_region_method(&receiver, method, args, values).is_some() {
                return;
            }
        }
        let size_key = format!("{}.size", recv);
        let n = *values.get(&size_key).unwrap_or(&0);
        // The receiver's collection family decides whether a method numbers its
        // elements (array/list), ignores repeats (set) or keys its entries
        // (map). Without this the same method meant one thing for every
        // collection, and a map insert shifted entries the way a list does.
        let recv_segs: Vec<String> = recv.split('.').map(|s| s.to_string()).collect();
        let kind = self.coll_kind(&recv_segs);
        let elem = |i: i64| format!("{}[{}]", recv, i);
        let arg = |k: usize| args.get(k).and_then(|a| eval_value(a, values, self.model, self.seed));
        match method {
            "push_back" => {
                if let Some(v) = arg(0) {
                    // A set holds each value once, however many times it is
                    // pushed (PSS 4.8.2, 7.9.5).
                    let dup = kind == CollKind::Set
                        && (0..n).any(|i| values.get(&elem(i)).copied() == Some(v));
                    if !dup {
                        values.insert(elem(n), v);
                        values.insert(size_key, n + 1);
                    }
                }
            }
            "push_front" => {
                if let Some(v) = arg(0) {
                    let dup = kind == CollKind::Set
                        && (0..n).any(|i| values.get(&elem(i)).copied() == Some(v));
                    if !dup {
                        for i in (0..n).rev() {
                            if let Some(x) = values.get(&elem(i)).copied() {
                                values.insert(elem(i + 1), x);
                            }
                        }
                        values.insert(elem(0), v);
                        values.insert(size_key, n + 1);
                    }
                }
            }
            "pop_back" => {
                if n > 0 {
                    values.remove(&elem(n - 1));
                    values.insert(size_key, n - 1);
                }
            }
            "pop_front" => {
                if n > 0 {
                    for i in 1..n {
                        if let Some(x) = values.get(&elem(i)).copied() {
                            values.insert(elem(i - 1), x);
                        }
                    }
                    values.remove(&elem(n - 1));
                    values.insert(size_key, n - 1);
                }
            }
            "insert" => {
                if kind == CollKind::Map {
                    // `m.insert(k, v)` associates `v` with key `k` (PSS 7.9.4).
                    // An existing key keeps its place and takes the new value,
                    // so the size changes only for a key that was not there.
                    if let (Some(k), Some(v)) = (arg(0), arg(1)) {
                        let key = format!("{}[{}]", recv, k);
                        if !values.contains_key(&key) {
                            values.insert(size_key, n + 1);
                        }
                        values.insert(key, v);
                    }
                } else if let (Some(i), Some(v)) = (arg(0), arg(1)) {
                    if (0..=n).contains(&i) {
                        for j in (i..n).rev() {
                            if let Some(x) = values.get(&elem(j)).copied() {
                                values.insert(elem(j + 1), x);
                            }
                        }
                        values.insert(elem(i), v);
                        values.insert(size_key, n + 1);
                    }
                }
            }
            "delete" => {
                if let Some(i) = arg(0) {
                    if (0..n).contains(&i) {
                        for j in i..n - 1 {
                            if let Some(x) = values.get(&elem(j + 1)).copied() {
                                values.insert(elem(j), x);
                            }
                        }
                        values.remove(&elem(n - 1));
                        values.insert(size_key, n - 1);
                    }
                }
            }
            "clear" => {
                if kind == CollKind::Map {
                    // A map's keys are not `0..size`, so the entries have to be
                    // found by prefix.
                    let prefix = format!("{}[", recv);
                    let stale: Vec<String> = values
                        .keys()
                        .filter(|k| k.starts_with(&prefix))
                        .cloned()
                        .collect();
                    for k in stale {
                        values.remove(&k);
                    }
                } else {
                    for i in 0..n {
                        values.remove(&elem(i));
                    }
                }
                values.insert(size_key, 0);
            }
            "shuffle" => {
                // Deterministic permutation from the engine's seed.
                let mut rng = crate::solver::Rng::seeded(self.seed ^ (n as u64) ^ 0x5eed_5eed);
                let mut order: Vec<i64> = (0..n).collect();
                for k in (1..order.len()).rev() {
                    let j = (rng.next_u64() % (k as u64 + 1)) as usize;
                    order.swap(k, j);
                }
                let vals: Vec<i64> = order
                    .iter()
                    .filter_map(|&i| values.get(&elem(i)).copied())
                    .collect();
                for (i, v) in vals.into_iter().enumerate() {
                    values.insert(elem(i as i64), v);
                }
            }
            _ => {}
        }
    }

    /// Render a call's arguments for a log message: numeric arguments are
    /// shown as values, string literals as text.
    fn render_call_args(&self, args: &[Expr], values: &BTreeMap<String, i64>) -> String {
        args.iter()
            .map(|a| match a {
                Expr::Str(s) => s.clone(),
                other => match eval_value(other, values, self.model, self.seed) {
                    Some(v) => v.to_string(),
                    None => crate::solver::render_expr(other),
                },
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Resolve an executing component instance path to its declaration type.
    fn monitor_scope<'m>(&'m self, component: &'m str) -> Option<&'m str> {
        let mut path = component.split('.');
        let mut ty = path.next()?;
        for instance in path {
            let comp = self.model.component(ty)?;
            ty = comp.subcomponents.iter().find(|(name, _)| name == instance)?.1.as_str();
        }
        Some(ty)
    }

    fn find_monitor(&self, scope: Option<&str>, name: &str) -> Option<&crate::ast::Monitor> {
        if let Some((qualifier, leaf)) = name.rsplit_once("::") {
            return self.model.monitors.iter().find(|monitor| {
                monitor.name == leaf && monitor.component.as_deref() == Some(qualifier)
            });
        }
        scope.and_then(|scope| {
            self.model.monitors.iter().find(|monitor| {
                monitor.name == name && monitor.component.as_deref() == Some(scope)
            })
        }).or_else(|| {
            self.model.monitors.iter().find(|monitor| monitor.name == name && monitor.component.is_none())
        }).or_else(|| {
            // A package monitor may be imported by name or wildcard. A
            // collision cannot choose a monitor by declaration order.
            let imports = self.model.imports_for(scope);
            let mut candidates = self.model.monitors.iter().filter(|m| {
                m.name == name && m.component.as_ref().is_some_and(|pkg| {
                    self.model.packages.contains(pkg) && imports.iter().any(|path| {
                        path.rsplit_once("::").is_some_and(|(p, item)| p == pkg && (item == "*" || item == name))
                    })
                })
            });
            let candidate = candidates.next()?;
            candidates.next().is_none().then_some(candidate)
        })
    }

    fn match_nested_monitor(
        &self,
        monitor: &crate::ast::Monitor,
        handle: Option<&str>,
        condition: Option<&Expr>,
        from: usize,
        depth: usize,
        bindings: &mut BTreeMap<String, usize>,
        matched: &mut Vec<usize>,
    ) -> Option<(usize, usize)> {
        // Each traversal is a fresh instance. Child-local handles must not
        // overwrite equally named handles in the enclosing monitor.
        let mut checkpoint = from;
        while checkpoint <= self.steps.len() {
            let mut inner_bindings = BTreeMap::new();
            let mut inner_steps = Vec::new();
            let (start, end) = self.match_monitor(
                &monitor.pattern, monitor.component.as_deref(), checkpoint, depth + 1,
                &mut inner_bindings, &mut inner_steps,
            )?;
            let begin = inner_steps.iter().copied().min().unwrap_or(start);
            let mut inner_values = BTreeMap::new();
            for (name, index) in &inner_bindings {
                for (field, value) in &self.steps[*index].fields {
                    inner_values.insert(format!("{name}.{field}"), *value);
                }
            }
            if monitor.constraints.iter().all(|c| {
                eval_condition_opt(c, &inner_values, self.model, self.seed) == Some(true)
            }) {
                let mut inline_values = inner_values.clone();
                for (name, index) in bindings.iter() {
                    for (field, value) in &self.steps[*index].fields {
                        inline_values.insert(format!("{name}.{field}"), *value);
                    }
                }
                if let Some(handle) = handle {
                    for (field, value) in &inner_values {
                        inline_values.insert(format!("{handle}.{field}"), *value);
                    }
                }
                if condition.is_none_or(|c| {
                    eval_condition_opt(c, &inline_values, self.model, self.seed) == Some(true)
                }) {
                    if let Some(handle) = handle {
                        for (name, index) in inner_bindings {
                            bindings.insert(format!("{handle}.{name}"), index);
                        }
                    }
                    matched.extend(inner_steps);
                    return Some((begin, end));
                }
            }
            checkpoint = begin.max(checkpoint) + 1;
        }
        None
    }

    fn bind_monitor_traversal(
        &self,
        i: usize,
        action: &str,
        handle: Option<&str>,
        cond: Option<&Expr>,
        bindings: &mut BTreeMap<String, usize>,
    ) -> bool {
        let step = &self.steps[i];
        let (qualifier, leaf) = action.rsplit_once("::")
            .map_or((None, action), |(qualifier, leaf)| (Some(qualifier), leaf));
        if step.unresolved || step.action != leaf
            || qualifier.is_some_and(|owner| {
                let actual = self.monitor_scope(&step.component);
                actual != Some(owner) && !self.model.qual_index.get(action)
                    .and_then(|key| self.model.actions.get(key))
                    .is_some_and(|candidate| candidate.name == leaf && candidate.owner.as_deref() == actual)
            })
        {
            return false;
        }
        if let Some(cond) = cond {
            let mut ctx: BTreeMap<String, i64> = step.fields.iter().cloned().collect();
            for (h, idx) in bindings.iter() {
                if let Some(st) = self.steps.get(*idx) {
                    for (k, v) in &st.fields {
                        ctx.insert(format!("{}.{}", h, k), *v);
                    }
                }
            }
            if eval_condition_opt(cond, &ctx, self.model, self.seed) != Some(true) {
                return false;
            }
        }
        if let Some(h) = handle {
            bindings.insert(h.to_string(), i);
        }
        true
    }

    /// Match a monitor's activity pattern against the executed stream,
    /// starting at step `from`. Returns the half-open range of steps that
    /// realize the pattern (PSS 19.3).
    ///
    /// The base statements are: an action traversal picks the *earliest*
    /// matching step at or after the checkpoint (19.3.1); `sequence` requires
    /// the sub-scenarios to be contiguous, `concat` allows gaps between them
    /// (19.3.2, 19.3.3); `eventually` accepts a match from any checkpoint at or
    /// after the start (19.3.4); `overlap`/`schedule` match their branches
    /// concurrently (19.3.5, 19.3.8).
    fn match_monitor(
        &self,
        pat: &MonStmt,
        scope: Option<&str>,
        from: usize,
        depth: usize,
        bindings: &mut BTreeMap<String, usize>,
        matched: &mut Vec<usize>,
    ) -> Option<(usize, usize)> {
        if depth > 12 {
            return None;
        }
        let end = self.steps.len();
        match pat {
            MonStmt::Empty => Some((from, from)),
            MonStmt::Traverse { action, handle, cond } => {
                if let Some(monitor) = self.find_monitor(scope, action) {
                    return self.match_nested_monitor(
                        monitor, handle.as_deref(), cond.as_ref(), from, depth, bindings, matched,
                    );
                }
                for i in from..end {
                    if self.bind_monitor_traversal(i, action, handle.as_deref(), cond.as_ref(), bindings) {
                        matched.push(i);
                        return Some((i, i + 1));
                    }
                }
                None
            }
            // `sequence` (19.3.2): the sub-scenarios must be traversed in order
            // and may not overlap, but other concurrent traversals between them
            // do not invalidate the match — `idle` does not break
            // `write, read`. Requiring adjacency rejected exactly that.
            MonStmt::Sequence(items) => {
                let mut at = from;
                for it in items {
                    let (_, next) = self.match_monitor(it, scope, at, depth + 1, bindings, matched)?;
                    at = next;
                }
                Some((from, at))
            }
            // `concat` (19.3.3): the checkpoint of the next sub-scenario is the
            // matching point of the previous one, so no gap is allowed.
            MonStmt::Concat(items) => {
                let mut at = from;
                for it in items {
                    let (start, next) = self.match_monitor(it, scope, at, depth + 1, bindings, matched)?;
                    if start != at {
                        return None;
                    }
                    at = next;
                }
                Some((from, at))
            }
            MonStmt::Eventually(items) => {
                let mut at = from;
                for it in items {
                    let (_, next) = self.match_monitor(it, scope, at, depth + 1, bindings, matched)?;
                    at = next;
                }
                Some((from, at))
            }
            // A linearized trace is not timing evidence. The current engine
            // can prove a common start only for direct, resolved leaves of
            // distinct branches in one explicit parallel group. Composite and
            // fine-grained timing cases conservatively do not match.
            MonStmt::Overlap(items) => {
                if items.len() < 2 {
                    return None;
                }
                for group in &self.overlap_starts {
                    let mut chosen = Vec::new();
                    let mut probe = bindings.clone();
                    for item in items {
                        let MonStmt::Traverse { action, handle, cond } = item else {
                            return None;
                        };
                        // The bounded overlap engine has no duration evidence
                        // for a nested monitor realization.
                        if self.find_monitor(scope, action).is_some() {
                            return None;
                        }
                        let Some(i) = group.iter().copied().find(|&i| {
                            i >= from && !chosen.contains(&i)
                                && self.bind_monitor_traversal(
                                    i, action, handle.as_deref(), cond.as_ref(), &mut probe,
                                )
                        }) else {
                            break;
                        };
                        chosen.push(i);
                    }
                    if chosen.len() == items.len() {
                        let begin = *chosen.iter().min()?;
                        let end = *chosen.iter().max()? + 1;
                        *bindings = probe;
                        matched.extend(chosen);
                        return Some((begin, end));
                    }
                }
                None
            }
            // `schedule`: each sub-scenario matches
            // from the same checkpoint, and the realizations must be pairwise
            // **disjoint** — an action execution cannot be part of two of them.
            // Matching the branches independently let a match through that the
            // standard forbids.
            MonStmt::Concurrent(items) => {
                let mut last = from;
                let mut sets: Vec<Vec<usize>> = Vec::new();
                for it in items {
                    // A sub-scenario may have several realizations; the greedy
                    // first match can intersect an earlier branch, so retry from
                    // later checkpoints until one is disjoint (19.3.8).
                    let mut chosen: Option<(Vec<usize>, usize)> = None;
                    for start in from..=self.steps.len() {
                        let mut mine: Vec<usize> = Vec::new();
                        let mut probe_bindings = bindings.clone();
                        match self.match_monitor(it, scope, start, depth + 1, &mut probe_bindings, &mut mine) {
                            Some((_, next)) => {
                                if !sets.iter().any(|prev| prev.iter().any(|s| mine.contains(s))) {
                                    chosen = Some((mine, next));
                                    *bindings = probe_bindings;
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    let (mine, next) = match chosen {
                        Some(v) => v,
                        None => return None, // no disjoint realization
                    };
                    last = last.max(next);
                    sets.push(mine);
                }
                for set in sets {
                    matched.extend(set);
                }
                Some((from, last))
            }
            MonStmt::Select(arms) => {
                for (guard, body) in arms {
                    let hit = match guard {
                        None => true,
                        Some(g) => {
                            let ctx: BTreeMap<String, i64> = self
                                .steps
                                .get(from)
                                .map(|s| s.fields.iter().cloned().collect())
                                .unwrap_or_default();
                            eval_condition_opt(g, &ctx, self.model, self.seed) == Some(true)
                        }
                    };
                    if !hit {
                        continue;
                    }
                    let mut at = from;
                    let mut ok = true;
                    for it in body {
                        match self.match_monitor(it, scope, at, depth + 1, bindings, matched) {
                            Some((_, next)) => at = next,
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        return Some((from, at));
                    }
                }
                None
            }
            MonStmt::MonitorRef(name) => {
                let inner = self.find_monitor(scope, name)?;
                self.match_nested_monitor(inner, None, None, from, depth, bindings, matched)
            }
            // A monitor constraint does not affect which steps are matched.
            MonStmt::Constraint(_) => Some((from, from)),
        }
    }

    /// Sample a set of covergroups against one instance's values
    /// (PSS 18.3, 18.4).
    fn sample_covergroups(&mut self, cgs: &[Covergroup], solved: &BTreeMap<String, i64>) {
        for cg in cgs {
            // Values sampled for each labelled coverpoint, so a cross can
            // combine them.
            let mut sampled: BTreeMap<String, i64> = BTreeMap::new();
            for item in &cg.items {
                if let crate::ast::CoverItem::Coverpoint { label, expr, iff, bins } = item {
                    if let Some(cond) = iff {
                        if eval_condition_opt(cond, solved, self.model, self.seed) != Some(true) {
                            continue;
                        }
                    }
                    if let Some(v) = eval_value(expr, solved, self.model, self.seed) {
                        let point = match label {
                            Some(l) => format!("{}.{}", cg.name, l),
                            None => format!("{}.{}", cg.name, crate::solver::render_expr(expr)),
                        };
                        // A cross refers to a coverpoint by its label, or by the
                        // expression itself when the coverpoint is unlabelled
                        // (`coverpoint len;` is referred to as `len`).
                        let key = match label {
                            Some(l) => l.clone(),
                            None => crate::solver::render_expr(expr),
                        };
                        sampled.insert(key, v);
                        *self
                            .coverage
                            .entry(point.clone())
                            .or_default()
                            .entry(v.to_string())
                            .or_insert(0) += 1;
                        // Record the declared bins so coverage can be
                        // reported against them (18.3).
                        if !bins.is_empty() {
                            let decl = self.coverage_bins.entry(point).or_default();
                            if decl.len() != bins.len() {
                                decl.clear();
                                for (_, bexpr) in bins {
                                    decl.push(bin_values(bexpr, solved, self.model, self.seed));
                                }
                            }
                        }
                    }
                }
            }
            for item in &cg.items {
                if let crate::ast::CoverItem::Cross { label, refs, iff } = item {
                    if let Some(cond) = iff {
                        if eval_condition_opt(cond, solved, self.model, self.seed) != Some(true) {
                            continue;
                        }
                    }
                    // A cross needs every referenced coverpoint to have been
                    // sampled for this instance.
                    let mut parts = Vec::new();
                    for r in refs {
                        match sampled.get(r) {
                            Some(v) => parts.push(v.to_string()),
                            None => {
                                parts.clear();
                                break;
                            }
                        }
                    }
                    if parts.is_empty() {
                        continue;
                    }
                    let point = match label {
                        Some(l) => format!("{}.{}", cg.name, l),
                        None => format!("{}.cross({})", cg.name, refs.join(",")),
                    };
                    *self
                        .coverage
                        .entry(point)
                        .or_default()
                        .entry(parts.join(","))
                        .or_insert(0) += 1;
                }
            }
        }
    }

    fn record_step(
        &mut self,
        action: &Action,
        component: String,
        depth: usize,
        mode: StepMode,
        group: u32,
        extra: &[Expr],
        bindings: &BTreeMap<String, i64>,
    ) {
        if let Some(field) = action.fields.iter().find(|f|
            matches!(f.kind, FieldKind::Share | FieldKind::Lock)
                && matches!(&f.category, crate::ir::TypeCategory::Struct(name)
                    if self.model.types.get(name).is_some_and(|ty| ty.keyword == "state")))
        {
            self.warnings.push(format!("unsupported state claim `{}` in {}: state pool transition and action insertion not modeled", field.name, action.name));
            self.record_unresolved_step(&action.name, component, depth, mode, group);
            return;
        }
        if let Some(owner) = action.owner.as_ref().and_then(|o| self.model.components.get(o)) {
            if mutable::target_component_write(owner, action) {
                self.warnings.push(format!("illegal component mutation in {}: target exec must not update component data (PSS 9.1.6)", action.name));
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        }
        let target_lifecycle = action.execs.iter().any(|e| matches!(e.kind.as_str(), "run_start" | "run_end"));
        if self.native.is_none() && target_lifecycle {
            self.warnings.push(format!("unsupported target lifecycle on action {}: run_start/run_end not realized by planning backends", action.name));
        }
        if let Some(rt) = &mut self.native {
            if rt.failure.is_some() { return; }
            if mode != StepMode::Sequential {
                rt.failure = Some(format!("runtime unsupported: non-sequential realization of {}", action.name));
                return;
            }
            if let Some(block) = action.execs.iter().find(|e| !matches!(e.kind.as_str(), "pre_body" | "body" | "post_body")) {
                rt.failure = Some(format!("runtime unsupported: exec {} in action {}", block.kind, action.name));
                return;
            }
            // A realized action owns its string fields, not the next action.
            self.strings.clear();
        }
        let parts: Vec<_> = component.split('.').skip(1).map(String::from).collect();
        let specialized = parts.split_last().and_then(|(instance, parents)| {
            let widths = self.component_at(parents)?.instance_widths.get(instance)?.get(&action.name)?;
            let mut specialized = action.clone();
            for f in &mut specialized.fields {
                if let Some(bits) = widths.get(&f.name) { f.bits = Some(*bits); }
            }
            Some(specialized)
        });
        let action = specialized.as_ref().unwrap_or(action);
        let mutable_plan = match mutable::Plan::for_step(self.model, action, &component, mode, group) {
            Ok(plan) => plan,
            Err(reason) => {
                self.warnings.push(reason);
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        };
        // Each bounded planner has a distinct transactional assumption.
        // State inference performs speculative numeric solves and checked
        // replays; those cannot safely infer writes to solve-time mutable
        // component state. Reject mixed state/ownership before either
        // planner can publish a transition.
        if mutable_plan.is_some() && action.fields.iter().any(|f|
            self.lookup_type(&f.type_name).is_some_and(|ty| ty.keyword == "state")) {
            self.warnings.push(format!("unsupported mixed mutable component and state-object planning in {}", action.name));
            self.record_unresolved_step(&action.name, component, depth, mode, group);
            return;
        }
        let state_plan = match self.prepare_state(action, &component, depth, mode, group, extra, bindings) {
            Ok(p) => p,
            Err(why) => {
                self.warnings.push(format!("{}: state planning unresolved: {}", action.name, why));
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        };
        let bindings = state_plan.as_ref().unwrap_or(bindings);
        let foreign_calls_before = self.unavailable_foreign_calls;
        let outer_strings = self.strings.clone();
        for field in &action.fields {
            if field.type_name == "string" && field.kind == FieldKind::Plain {
                let initial = match &field.init { Some(Expr::Str(v)) => v.clone(), _ => String::new() };
                self.strings.insert(field.name.clone(), initial);
            }
        }

        // Remember the action so an `exec` `randomize` can re-solve it, and the
        // component so an unqualified function call resolves against its
        // imports (PSS 22.2).
        self.exec_action = Some(action.clone());
        self.exec_component = Some(component.clone());

        // `exec pre_solve` runs before the solver and its assignments to
        // non-random fields feed the solve (PSS 16.4.12).
        let mut pre: BTreeMap<String, i64> = self.globals.clone();
        if let Some(plan) = &mutable_plan {
            if let Err(reason) = plan.bind(self.model, action, &self.globals, &mut pre) {
                self.warnings.push(reason);
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        }
        for (k, v) in bindings {
            pre.insert(k.clone(), *v);
        }
        // Resolve inputs before solving. Object identity, address, and values
        // must all refer to the same preceding output. Selecting them after the
        // solve made inputs look bound while their data was re-randomized.
        let mut input_records = HashMap::new();
        let mut input_values = BTreeMap::new();
        let mut missing_input_prefixes = Vec::new();
        let mut initial_states = Vec::new();
        for f in action.fields.iter().filter(|f| f.kind == FieldKind::Input) {
            if self.needs_initial_state(action, f) {
                // Solve the initial payload with the first reader, including
                // type constraints such as "initial -> level == 0".
                input_values.insert(format!("{}.initial", f.name), 1);
                initial_states.push(f);
                continue;
            }
            let (record, object) = self.consume(f);
            if let Some(object) = object {
                for (key, value) in &object.values {
                    input_values.insert(format!("{}.{}", f.name, key), *value);
                }
            } else {
                missing_input_prefixes.push(format!("{}.", f.name));
            }
            input_records.insert(f.name.clone(), record);
        }
        pre.extend(input_values.clone());
        // A `chandle` attribute carries an opaque handle from the start, so it
        // is readable (and comparable) in `exec` before any assignment.
        self.seed_chandles(action, &mut pre);
        for e in action.execs.iter().filter(|e| e.kind == "pre_solve") {
            self.exec_stmts(&e.stmts, &mut pre);
        }
        pre.extend(input_values.clone());
        // Apply each directed goal as an additional hard solve constraint.
        // Never overwrite the generated assignment to manufacture a hit.
        let directed;
        let extra = if let Some(goals) = self.goals.filter(|g| !g.is_empty()) {
            let visit = self.visits.entry(action.name.clone()).or_default();
            let instance = format!("{}[{}]", action.name, *visit);
            *visit += 1;
            let all = goals.get(&action.name).into_iter().flatten();
            let one = goals.get(&instance).into_iter().flatten();
            directed = extra.iter().chain(all).chain(one).cloned().collect::<Vec<_>>();
            directed.as_slice()
        } else {
            extra
        };
        let report = solver::solve_with_text(
            self.model,
            action,
            self.seed ^ (self.steps.len() as u64),
            extra,
            &pre,
            &self.strings,
        );
        self.strings.extend(report.assignment.strings);
        if state_plan.is_some() && (report.satisfied != report.total || !report.unsupported.is_empty()
            || !report.unevaluated.is_empty() || !missing_input_prefixes.is_empty()
            || !solver::state_constraints_hold(self.model, action, self.seed ^ self.steps.len() as u64,
                extra, &pre, &report.assignment.values)) {
            self.warnings.push(format!("{}: fixed state constraint replay failed; no transition published", action.name));
            self.strings = outer_strings;
            self.record_unresolved_step(&action.name, component, depth, mode, group);
            return;
        }

        if let Some(rt) = &mut self.native {
            if report.satisfied != report.total || !report.unsupported.is_empty()
                || !report.unevaluated.is_empty() || !missing_input_prefixes.is_empty()
            {
                rt.failure = Some(format!("runtime solve_fail: action {} has unsatisfied constraints or unresolved inputs", action.name));
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        }

        // `exec post_solve` runs after the solver and sets non-random fields
        // from the solved values.
        let mut solved = report.assignment.values.clone();
        // Values an `exec` block established for things the solver does not own
        // (collection elements and lengths) must survive into the instance.
        for (k, v) in &pre {
            solved.entry(k.clone()).or_insert(*v);
        }
        solved.extend(input_values.clone());
        // Address claims declared on the action are allocated from an address
        // region (PSS 24.8), so the claimed address is visible to `post_solve`
        // and to `make_handle_from_claim`.
        for f in &action.fields {
            if self.is_executor_claim_type(&f.type_name) {
                self.warnings.push(format!(
                    "executor claim `{}`: executor selection not evaluated (PSS 21.7.2.1)",
                    f.name,
                ));
                continue;
            }
            let intrinsic = self.model.intrinsic_address_claim(&f.type_name);
            if intrinsic.is_none() && !self.is_claim_type(&f.type_name) {
                continue;
            }
            if intrinsic.is_some() && report.satisfied != report.total {
                self.warnings.push(format!(
                    "address claim `{}` not allocated: action constraints are unsatisfied", f.name,
                ));
                continue;
            }
            let size = solved.get(&format!("{}.size", f.name)).copied().unwrap_or(64);
            let alignment = solved.get(&format!("{}.alignment", f.name)).copied().unwrap_or(1);
            if size <= 0 || !u64::try_from(alignment).is_ok_and(u64::is_power_of_two) {
                self.warnings.push(format!(
                    "address claim `{}` has invalid size {} or alignment {}", f.name, size, alignment,
                ));
                continue;
            }
            // Traits the claim requires: `claim.trait.<attr> == k` (PSS 24.8.6).
            let mut want: BTreeMap<String, i64> = BTreeMap::new();
            for c in &action.constraints {
                collect_trait_equalities(&c.expr, &f.name, &mut want);
            }
            match self.alloc_claim(size, alignment, &want) {
                Some((addr, region_index)) => {
                    solved.insert(format!("{}.addr", f.name), addr);
                    solved.insert(format!("{}.size", f.name), size);
                    // Which region satisfied the claim, for `get_tag()`.
                    solved.insert(format!("__claim.{}.region", f.name), region_index as i64);
                }
                None => {
                    let why = if want.is_empty() {
                        "no region has enough free space".to_string()
                    } else {
                        let attrs: Vec<String> =
                            want.iter().map(|(k, v)| format!("{}={}", k, v)).collect();
                        format!(
                            "no region matches the claim's trait constraints {{{}}}",
                            attrs.join(", ")
                        )
                    };
                    self.warnings.push(format!(
                        "address claim `{}` could not be satisfied: {} (PSS 24.8)",
                        f.name, why
                    ));
                }
            }
        }

        if let Some(plan) = &mutable_plan {
            if report.satisfied != report.total || !report.unsupported.is_empty()
                || !report.unevaluated.is_empty() || !missing_input_prefixes.is_empty() {
                self.warnings.push(format!("mutable component solve failed: {}", action.name));
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
            match plan.advance(&solved) {
                Ok(updates) => self.globals.extend(updates),
                Err(reason) => {
                    self.warnings.push(reason);
                    self.record_unresolved_step(&action.name, component, depth, mode, group);
                    return;
                }
            }
        } else {
            for e in action.execs.iter().filter(|e| e.kind == "post_solve") {
                self.exec_stmts(&e.stmts, &mut solved);
            }
        }
        // `exec pre_body` is a solve-platform block evaluated after post_solve
        // and before the body is realized (PSS 22.1). The body itself is target
        // code, emitted by the backends rather than run here.
        if let Some(rt) = &mut self.native {
            if let Some(warning) = self.warnings.first() {
                rt.failure = Some(format!("runtime solve_fail: {warning}"));
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
            if let Err(error) = rt.execute(self.model, action, &mut solved, &mut self.strings, &mut self.messages) {
                rt.failure = Some(error);
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        } else {
            for e in action.execs.iter().filter(|e| e.kind == "pre_body") {
                self.exec_stmts(&e.stmts, &mut solved);
            }
        }

        if self.unavailable_foreign_calls != foreign_calls_before {
            self.strings = outer_strings;
            // No valid stimulus: do not publish outputs or sample coverage.
            self.record_unresolved_step(&action.name, component, depth, mode, group);
            return;
        }

        solved.extend(input_values);
        if let Some(fixed) = &state_plan {
            let changed = action.fields.iter().filter(|f| f.kind == FieldKind::Output
                && self.lookup_type(&f.type_name).is_some_and(|t| t.keyword == "state"))
                .any(|f| fixed.iter().filter(|(k,_)| k.starts_with(&format!("{}.",f.name)))
                    .any(|(k,v)| solved.get(k) != Some(v)));
            if changed {
                self.warnings.push(format!("{}: exec changed a solved state output; transition not published", action.name));
                self.strings = outer_strings;
                self.record_unresolved_step(&action.name, component, depth, mode, group);
                return;
            }
        }
        // An unresolved input must not present fabricated data as a bound
        // object's contents. The flow record and warning retain the failure.
        solved.retain(|key, _| !missing_input_prefixes.iter().any(|prefix| key.starts_with(prefix)));

        let mut fields: Vec<(String, i64)> = Vec::new();
        for (k, v) in &solved {
            if k.matches('.').count() <= 1 || (state_plan.is_some() && k.contains(".prev.")) {
                fields.push((k.clone(), *v));
            }
        }

        if self.goals.is_some() && report.soft_total > 0 {
            if !solver::state_constraints_hold(self.model, action, self.seed ^ self.steps.len() as u64,
                extra, &BTreeMap::new(), &solved) {
                self.warnings.push(format!("{}: failed or unknown hard constraint after preference solve", action.name));
            }
        } else if self.goals.is_some() {
            let mut env = Env::for_action(self.model, action);
            env.seed = self.seed ^ self.steps.len() as u64;
            let hard = action.constraints.iter().map(|c| &c.expr);
            for expr in hard.chain(extra) {
                if !solver::eval(expr, &solved, &env).is_some_and(|v| v != 0) {
                    self.warnings.push(format!("{}: failed or unknown constraint {}",
                        action.name, crate::backend::render_sv(expr)));
                }
            }
        }
        // Sample the model's coverpoints and crosses against this instance
        // (PSS 18.3, 18.4).
        if self.in_cover {
            let cgs = self.model.covergroups.clone();
            self.sample_covergroups(&cgs, &solved);
        }
        // Action-local instances sample once at traversal, including a leaf
        // selected as the root, independently of an activity cover block.
        self.sample_covergroups(&action.covergroup_instances, &solved);

        for f in initial_states {
            let mut record = self.allocate(f, &solved);
            record.direction = "input";
            input_records.insert(f.name.clone(), record);
        }
        // Publish outputs only after evaluation, so an action cannot consume
        // itself. Reinsert input records in the original declaration order.
        let mut flow = Vec::new();
        let mut claims = Vec::new();
        for f in &action.fields {
            match f.kind {
                FieldKind::Output => flow.push(self.allocate(f, &solved)),
                FieldKind::Input => {
                    if let Some(record) = input_records.remove(&f.name) {
                        flow.push(record);
                    }
                }
                FieldKind::Lock | FieldKind::Share => {
                    let exclusive = f.kind == FieldKind::Lock;
                    let inst = self.claim(&f.type_name, exclusive);
                    claims.push(Claim {
                        resource: f.type_name.clone(),
                        instance: inst,
                        exclusive,
                    });
                }
                _ => {}
            }
        }

        let idx = self.steps.len();
        self.steps.push(Step {
            index: idx,
            action: action.name.clone(),
            component,
            depth,
            mode,
            group,
            fields,
            strings: self
                .strings
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            label: self.current_label.clone(),
            replicated: self.current_replicated,
            satisfied: report.satisfied,
            total: report.total,
            soft_total: report.soft_total,
            soft_retained: report.soft_retained,
            unsatisfied: report.unsupported.clone(),
            unevaluated: report.unevaluated.clone(),
            flow,
            claims,
            unresolved: false,
        });
        self.strings = outer_strings;
    }

    /// Publish an output and retain the numeric payload for later traversals.
    fn allocate(&mut self, f: &Field, values: &BTreeMap<String, i64>) -> FlowRecord {
        let ty = f.type_name.clone();
        let state = self.lookup_type(&ty).is_some_and(|t| t.keyword == "state");
        let pool_index = self.port_pool(self.exec_action.as_ref(), f);
        let pool = pool_index.map(|i| self.pools[i].name.clone());
        let mut record = FlowRecord {
            field: f.name.clone(),
            direction: "output",
            type_name: ty.clone(),
            pool,
            obj_id: None,
            addr: None,
        };
        if let Some(i) = pool_index {
            if let Some(capacity) = self.pools[i].capacity {
                let need_slot = !state || self.pools[i].instances.is_empty();
                if need_slot && self.pools[i].instances.len() as i64 >= capacity {
                    self.warnings.push(format!(
                        "pool `{}` exhausted ({} objects); allocation of `{}` refused",
                        self.pools[i].name, capacity, f.name,
                    ));
                    return record;
                }
            }
        }
        let prefix = format!("{}.", f.name);
        let data: BTreeMap<String, i64> = values.iter()
            .filter_map(|(key, value)| key.strip_prefix(&prefix).map(|name| (name.to_owned(), *value)))
            .collect();
        let size = data.get("size").copied().unwrap_or(64).max(1);
        let prior_state = pool_index
            .filter(|_| state)
            .and_then(|i| self.pools[i].instances.first());
        let addr = match prior_state {
            Some(prior) => prior.addr,
            None => self.alloc_addr(size),
        };
        let object = std::rc::Rc::new(FlowObj { values: data, addr });
        let id = if let Some(i) = pool_index {
            if state && !self.pools[i].instances.is_empty() {
                // A state pool has one live slot. A transition updates that
                // slot instead of exhausting a one-object pool.
                self.pools[i].instances[0] = object.clone();
                0
            } else {
                let id = self.pools[i].instances.len();
                self.pools[i].instances.push(object.clone());
                id
            }
        } else {
            let id = self.flow_seq;
            self.flow_seq += 1;
            id
        };
        record.obj_id = Some(id);
        record.addr = addr;
        let entries = self.flow_produced.entry(ty).or_default();
        if state {
            entries.retain(|entry| entry.record.pool != record.pool);
        }
        entries.push(ProducedFlow { record: record.clone(), object, used: false });
        record
    }

    /// Allocate `size` bytes (64-byte aligned) from the first region with room.
    fn alloc_addr(&mut self, size: i64) -> Option<i64> {
        let need = (size.checked_add(63)? / 64).checked_mul(64)?;
        for (index, (cur, end)) in self.addr_cursors.iter_mut().enumerate() {
            if self.nonallocatable_regions.contains(&index) {
                continue;
            }
            if let Some(next) = cur.checked_add(need).filter(|next| *next <= *end) {
                let a = *cur;
                *cur = next;
                return Some(a);
            }
        }
        None
    }

    /// Select one preceding output. A stream is spent when read; a buffer
    /// can be read repeatedly; a state read observes the most recent write.
    fn consume(&mut self, f: &Field) -> (FlowRecord, Option<std::rc::Rc<FlowObj>>) {
        let ty = f.type_name.clone();
        let (stream, state) = self.lookup_type(&ty)
            .map(|t| (t.keyword == "stream", t.keyword == "state"))
            .unwrap_or_default();
        let pool_index = self.port_pool(self.exec_action.as_ref(), f);
        let pool = pool_index.map(|i| self.pools[i].name.clone());
        if let Some(records) = self.flow_produced.get_mut(&ty) {
            let mut matching = records.iter_mut().filter(|out| {
                out.record.pool == pool && !(stream && out.used)
            });
            let entry = if state {
                matching.next_back()
            } else if let Some(i) = pool_index.filter(|_| !stream) {
                // Retain the existing implicit pool selection order for
                // buffers, but attach exactly the object selected this way.
                let count = matching.count();
                if count == 0 {
                    None
                } else {
                    let pos = self.pools[i].read_cursor % count;
                    self.pools[i].read_cursor = self.pools[i].read_cursor.wrapping_add(1);
                    records.iter_mut().filter(|out| out.record.pool == pool).nth(pos)
                }
            } else {
                matching.next()
            };
            if let Some(entry) = entry {
                if stream {
                    entry.used = true;
                }
                let mut record = entry.record.clone();
                record.field = f.name.clone();
                record.direction = "input";
                return (record, Some(entry.object.clone()));
            }
        }
        let why = if stream {
            "has no unconsumed preceding output"
        } else {
            "has no preceding output"
        };
        self.warnings.push(format!(
            "flow-object ordering: input `{}` of type `{}` {} (PSS 13)",
            f.name, ty, why,
        ));
        (FlowRecord {
            field: f.name.clone(),
            direction: "input",
            type_name: ty,
            pool,
            obj_id: None,
            addr: None,
        }, None)
    }

    fn claim(&mut self, resource: &str, _exclusive: bool) -> usize {
        let st = self
            .resources
            .entry(resource.to_string())
            .or_insert(ResourceState {
                capacity: 1,
                next: 0,
            });
        let inst = st.next % st.capacity.max(1);
        st.next = st.next.wrapping_add(1);
        inst
    }

    /// Enforce resource exclusivity inside a parallel group: when exclusive
    /// claims exceed the instances available, the conflicting steps are
    /// serialised (moved out of the parallel group) and the decision reported.
    fn enforce_contention(&mut self, from: usize, group: u32) {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for st in &self.steps[from..] {
            if st.group != group {
                continue;
            }
            for c in &st.claims {
                if c.exclusive {
                    *counts.entry(c.resource.clone()).or_insert(0) += 1;
                }
            }
        }
        let mut over: Vec<String> = Vec::new();
        for (res, n) in &counts {
            let cap = self.resources.get(res).map(|r| r.capacity).unwrap_or(1);
            if *n > cap {
                over.push(res.clone());
            }
        }
        if over.is_empty() {
            return;
        }
        let mut serialised = 0usize;
        for st in self.steps[from..].iter_mut() {
            if st.group != group {
                continue;
            }
            if st.claims.iter().any(|c| c.exclusive && over.contains(&c.resource)) {
                st.mode = StepMode::Sequential;
                st.group = 0;
                serialised += 1;
            }
        }
        self.warnings.push(format!(
            "resource contention on {}: serialised {} step(s) in parallel group {}",
            over.join(", "),
            serialised,
            group
        ));
    }

    /// Port-specific bindings take priority over the wildcard for the type.
    fn port_pool(&self, action: Option<&Action>, port: &Field) -> Option<usize> {
        if let Some(a) = action {
            let target = format!("{}.{}", a.name, port.name);
            if let Some(name) = self.pool_binds.get(&target) {
                return self.pools.iter().position(|p| &p.name == name && p.type_name == port.type_name);
            }
        }
        self.pool_for_type(&port.type_name)
    }

    /// Select the wildcard binding, then the first pool of this type.
    fn pool_for_type(&self, ty: &str) -> Option<usize> {
        if let Some(name) = self.pool_binds.get(ty) {
            if let Some(i) = self.pools.iter().position(|p| &p.name == name) {
                return Some(i);
            }
        }
        self.pools.iter().position(|p| p.type_name == ty)
    }

    fn pool_index_for(&self, iter: &Expr) -> Option<usize> {
        if let Expr::Path(p) = iter {
            let leaf = p.segments.last()?;
            return self.pools.iter().position(|pool| &pool.name == leaf);
        }
        None
    }
}

/// Collect the `bind` statements of an activity body, at any depth.
fn collect_binds(activity: &Activity) -> Vec<(Path, Path)> {
    fn walk(a: &Activity, out: &mut Vec<(Path, Path)>) {
        let Activity::Sequence(stmts) = a;
        for st in stmts {
            match st {
                ActivityStmt::Bind { from, to } => {
                    if let Some(to) = to {
                        out.push((from.clone(), to.clone()));
                    }
                }
                ActivityStmt::Labeled { stmt, .. } => {
                    let one = Activity::Sequence(vec![(**stmt).clone()]);
                    walk(&one, out);
                }
                ActivityStmt::DoWith { body: Some(b), .. } => walk(b, out),
                ActivityStmt::Parallel { branches, .. }
                | ActivityStmt::Schedule { branches, .. } => {
                    for b in branches {
                        walk(b, out);
                    }
                }
                ActivityStmt::Select(branches) | ActivityStmt::Match { choices: branches, .. } => {
                    for (_, b) in branches {
                        walk(b, out);
                    }
                }
                ActivityStmt::Repeat { body, .. } | ActivityStmt::Foreach { body, .. } => {
                    walk(body, out)
                }
                ActivityStmt::Atomic(body) | ActivityStmt::Block(body) => walk(body, out),
                ActivityStmt::If { then, els, .. } => {
                    walk(then, out);
                    if let Some(e) = els {
                        walk(e, out);
                    }
                }
                ActivityStmt::Cover { body: Some(b), .. } => walk(b, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(activity, &mut out);
    out
}

/// Split `p2.out` into the instance (`p2`) and the port (`out`).
fn split_handle_port(p: &Path) -> Option<(String, String)> {
    let segs = &p.segments;
    if segs.len() < 2 {
        return None;
    }
    Some((segs[segs.len() - 2].clone(), segs[segs.len() - 1].clone()))
}

/// The (action type, occurrence) slot an action instance occupies: `p2` in
/// `P p1; P p2;` is the second `P` of the activity.
fn handle_slot(action: &Action, handle: &str) -> Option<(String, usize)> {
    let ty = action
        .fields
        .iter()
        .find(|f| f.name == handle)
        .map(|f| f.type_name.clone())?;
    let leaf = ty.rsplit("::").next().unwrap_or(&ty).to_string();
    let mut seen = 0usize;
    for f in &action.fields {
        let fl = f.type_name.rsplit("::").next().unwrap_or(&f.type_name);
        if fl != leaf {
            continue;
        }
        if f.name == handle {
            return Some((leaf, seen));
        }
        seen += 1;
    }
    None
}

/// Index of the `n`th step in `steps` that traverses `action_type`.
fn nth_step_of(steps: &[Step], action_type: &str, n: usize) -> Option<usize> {
    steps
        .iter()
        .filter(|s| s.action.rsplit("::").next().unwrap_or(&s.action) == action_type)
        .nth(n)
        .map(|s| s.index)
}

/// Rewrite an inline constraint set written against an action handle so it
/// names the handle's action's attributes directly.
///
/// `cfg with { cfg.slave_addr == 0x50; }` constrains the field `slave_addr` of
/// the action `cfg` dispatches, but the expression reaches the solver as the
/// path `cfg.slave_addr`, which matches no variable, so the constraint is
/// dropped and the field randomises. Stripping the leading `<handle>.` from
/// every path expression makes it `slave_addr`, which the solve owns.
///
/// A nested path is stripped only at the front (`cfg.a.b` -> `a.b`); anything
/// that does not start with the handle name — a constant, a global, a path
/// through another handle — is left exactly as written.
fn strip_handle_prefix(expr: &Expr, handle: &str) -> Expr {
    let strip = |p: &Path| -> Expr {
        if p.segments.len() > 1 && p.segments[0] == handle {
            Expr::Path(Path::new(p.segments[1..].to_vec()))
        } else {
            Expr::Path(p.clone())
        }
    };
    match expr {
        Expr::Path(p) => strip(p),
        Expr::Unary(op, e) => Expr::Unary(op.clone(), Box::new(strip_handle_prefix(e, handle))),
        Expr::Binary(op, l, r) => Expr::Binary(
            op.clone(),
            Box::new(strip_handle_prefix(l, handle)),
            Box::new(strip_handle_prefix(r, handle)),
        ),
        Expr::Ternary(c, t, f) => Expr::Ternary(
            Box::new(strip_handle_prefix(c, handle)),
            Box::new(strip_handle_prefix(t, handle)),
            Box::new(strip_handle_prefix(f, handle)),
        ),
        Expr::Call(name, args) => Expr::Call(
            name.clone(),
            args.iter().map(|a| strip_handle_prefix(a, handle)).collect(),
        ),
        Expr::Method(recv, name, args) => Expr::Method(
            Box::new(strip_handle_prefix(recv, handle)),
            name.clone(),
            args.iter().map(|a| strip_handle_prefix(a, handle)).collect(),
        ),
        Expr::InRange(e, lo, hi) => Expr::InRange(
            Box::new(strip_handle_prefix(e, handle)),
            Box::new(strip_handle_prefix(lo, handle)),
            Box::new(strip_handle_prefix(hi, handle)),
        ),
        Expr::InSet(e, items) => Expr::InSet(
            Box::new(strip_handle_prefix(e, handle)),
            items.iter().map(|i| strip_handle_prefix(i, handle)).collect(),
        ),
        Expr::Cast(ty, e) => Expr::Cast(ty.clone(), Box::new(strip_handle_prefix(e, handle))),
        Expr::Range(lo, hi) => Expr::Range(
            Box::new(strip_handle_prefix(lo, handle)),
            Box::new(strip_handle_prefix(hi, handle)),
        ),
        Expr::Foreach {
            vars,
            iter,
            body,
            bound,
        } => Expr::Foreach {
            vars: vars.clone(),
            iter: Box::new(strip_handle_prefix(iter, handle)),
            body: Box::new(strip_handle_prefix(body, handle)),
            bound: *bound,
        },
        Expr::Index(base, idx) => Expr::Index(
            Box::new(strip_handle_prefix(base, handle)),
            Box::new(strip_handle_prefix(idx, handle)),
        ),
        Expr::Slice(base, msb, lsb) => Expr::Slice(
            Box::new(strip_handle_prefix(base, handle)),
            Box::new(strip_handle_prefix(msb, handle)),
            Box::new(strip_handle_prefix(lsb, handle)),
        ),
        Expr::List(items) => Expr::List(
            items.iter().map(|i| strip_handle_prefix(i, handle)).collect(),
        ),
        // Literals, `sizeof_s<T>` and the captured-not-solved forms carry no
        // attribute path to rewrite.
        other => other.clone(),
    }
}

fn split_action_ref(path: &Path) -> (Option<String>, String) {
    let segs = &path.segments;
    if segs.len() >= 2 {
        let action = segs.last().unwrap().clone();
        let comp = segs[segs.len() - 2].clone();
        (Some(comp), action)
    } else {
        (None, segs.first().cloned().unwrap_or_default())
    }
}

/// Resolve a possibly-short component name against a dotted component path.
fn resolve_component(model: &Model, current: &str, want: &str) -> Option<String> {
    let want_leaf = want.rsplit("::").next().unwrap_or(want);
    let candidates = [current.to_string(), model.top.clone().unwrap_or_default()];
    for base in candidates.iter().filter(|b| !b.is_empty()) {
        if let Some(comp) = model.component(base.rsplit('.').next().unwrap_or(base)) {
            for (inst, ty) in &comp.subcomponents {
                if ty == want_leaf {
                    return Some(format!("{}.{}", base, inst));
                }
            }
        }
    }
    None
}

/// Gather the pools of a component and its sub-components.
fn collect_pools(model: &Model, top: &str) -> (Vec<PoolState>, HashMap<String, String>) {
    let mut out = Vec::new();
    let mut binds = HashMap::new();
    let mut seen = Vec::new();
    collect_pools_into(model, top, &mut out, &mut binds, &mut seen, 0);
    (out, binds)
}

fn collect_pools_into(
    model: &Model,
    name: &str,
    out: &mut Vec<PoolState>,
    binds: &mut HashMap<String, String>,
    seen: &mut Vec<String>,
    depth: usize,
) {
    if depth > 8 || seen.contains(&name.to_string()) {
        return;
    }
    seen.push(name.to_string());
    if let Some(c) = model.component(name) {
        for p in &c.pools {
            // Flow objects are created on demand as an `output` produces them,
            // so the pool starts empty and `capacity` bounds it. Pre-creating
            // them here made allocation append past the declared count.
            out.push(PoolState {
                name: p.name.clone(),
                type_name: p.type_name.clone(),
                capacity: p.count,
                instances: Vec::new(),
                read_cursor: 0,
            });
        }
        // `bind <pool> *;` — every object of the pool's element type is
        // allocated from that pool, not from whichever pool of the type came
        // first (PSS 14.3, Syntax 52). A named target (`bind <pool> <comp>;`)
        // scopes the directive to that component, which this engine does not
        // model separately, so it is applied to the type as well.
        for b in &c.binds {
            let pool = c.pools.iter().find(|p| p.name == b.pool);
            if let Some(pool) = pool {
                let key = b.target.as_ref().filter(|n| n.contains('.')).unwrap_or(&pool.type_name);
                binds.insert(key.clone(), pool.name.clone());
            }
        }
        for (_, ty) in &c.subcomponents {
            collect_pools_into(model, ty, out, binds, seen, depth + 1);
        }
    }
}

/// Estimate the number of exclusive instances available per resource type.
///
/// A resource type such as `pssm_executor_r` is served by component instances
/// of a matching family (`pssm_executor_c`); we count sub-components whose type
/// name shares the resource's stem. Types with no matching component default to
/// a single instance.
fn collect_resources(model: &Model, top: &str) -> HashMap<String, ResourceState> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut subcomponent_types: Vec<String> = Vec::new();
    let mut seen = Vec::new();
    gather_subcomponent_types(model, top, &mut subcomponent_types, &mut seen, 0);
    for ty in &subcomponent_types {
        *counts.entry(ty.clone()).or_insert(0) += 1;
    }
    // Map resource types seen anywhere in the model onto a capacity.
    let mut out = HashMap::new();
    for action in model.actions.values() {
        for f in &action.fields {
            if matches!(f.kind, FieldKind::Lock | FieldKind::Share) {
                let stem = resource_stem(&f.type_name);
                let cap = subcomponent_types
                    .iter()
                    .filter(|t| resource_stem(t) == stem)
                    .count()
                    .max(1);
                out.insert(
                    f.type_name.clone(),
                    ResourceState {
                        capacity: cap,
                        next: 0,
                    },
                );
            }
        }
    }
    out
}

fn gather_subcomponent_types(
    model: &Model,
    name: &str,
    out: &mut Vec<String>,
    seen: &mut Vec<String>,
    depth: usize,
) {
    if depth > 8 || seen.contains(&name.to_string()) {
        return;
    }
    seen.push(name.to_string());
    if let Some(c) = model.component(name) {
        for (_, ty) in &c.subcomponents {
            out.push(ty.clone());
            gather_subcomponent_types(model, ty, out, seen, depth + 1);
        }
    }
}

/// `pssm_executor_r` / `pssm_executor_c` -> `pssm_executor`.
fn resource_stem(name: &str) -> String {
    let leaf = name.rsplit("::").next().unwrap_or(name);
    leaf.trim_end_matches("_r")
        .trim_end_matches("_c")
        .trim_end_matches("_s")
        .to_string()
}

fn eval_count(e: &Expr, model: &Model, ctx: &BTreeMap<String, i64>) -> Option<i64> {
    let env = Env::new(model);
    if let Some(v) = solver::eval(e, ctx, &env) {
        return Some(v);
    }
    e.eval_const(&|n| model.constants.get(n).copied())
}

/// Evaluate a condition against the container action's solved values, if all
/// its references are known.
fn eval_condition_opt(
    expr: &Expr,
    ctx: &BTreeMap<String, i64>,
    model: &Model,
    seed: u64,
) -> Option<bool> {
    let mut env = Env::new(model);
    env.seed = seed;
    solver::eval(expr, ctx, &env).map(|v| v != 0)
}

/// Evaluate an expression to a value against the container action's values.
fn eval_value(expr: &Expr, ctx: &BTreeMap<String, i64>, model: &Model, seed: u64) -> Option<i64> {
    let mut env = Env::new(model);
    env.seed = seed;
    solver::eval(expr, ctx, &env)
}

/// Does a `match` choice's range contain `value`?
fn range_matches(range: &Expr, value: i64, ctx: &BTreeMap<String, i64>, model: &Model) -> bool {
    let env = Env::new(model);
    match range {
        Expr::InRange(_, lo, hi) => {
            let l = solver::eval(lo, ctx, &env).unwrap_or(i64::MIN);
            let h = solver::eval(hi, ctx, &env).unwrap_or(i64::MAX);
            value >= l && value <= h
        }
        Expr::InSet(_, items) => items.iter().any(|i| solver::eval(i, ctx, &env) == Some(value)),
        Expr::List(items) => items.iter().any(|i| range_matches(i, value, ctx, model)),
        other => solver::eval(other, ctx, &env) == Some(value),
    }
}

/// Evaluate a boolean expression against a solved assignment (used by
/// backends when they need to re-check an activity condition).
pub fn eval_condition(
    expr: &Expr,
    values: &std::collections::BTreeMap<String, i64>,
    model: &Model,
) -> bool {
    let env = Env::new(model);
    solver::eval(expr, values, &env).unwrap_or(0) != 0
}

/// Collect `claim.trait.<attr> == <const>` requirements for one claim field
/// (PSS 24.8.6).
fn collect_trait_equalities(e: &crate::ast::Expr, claim: &str, out: &mut BTreeMap<String, i64>) {
    use crate::ast::Expr;
    match e {
        Expr::Binary(op, a, b) if op == "&&" => {
            collect_trait_equalities(a, claim, out);
            collect_trait_equalities(b, claim, out);
        }
        Expr::Binary(op, l, r) if op == "==" => {
            let (path, val) = match (&**l, &**r) {
                (Expr::Path(p), Expr::Int(k)) => (p, *k),
                (Expr::Int(k), Expr::Path(p)) => (p, *k),
                _ => return,
            };
            let segs = &path.segments;
            if segs.len() == 3 && segs[0] == claim && segs[1] == "trait" {
                out.insert(segs[2].clone(), val);
            }
        }
        _ => {}
    }
}
