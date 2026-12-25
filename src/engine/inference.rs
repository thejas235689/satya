//! Resolve unambiguous flow dependencies of direct leaf traversals.
//! Preserve the source order of explicit sequential statements. An omitted
//! buffer writer is a predecessor, while a stream peer is a parallel branch.
use super::*;

fn direct(stmt: &ActivityStmt) -> Option<&Path> {
    match peel_label(stmt).0 {
        ActivityStmt::Do(path) | ActivityStmt::DoConstrained { action: path, .. } => Some(path),
        _ => None,
    }
}

fn traversal(action: &Action) -> ActivityStmt {
    ActivityStmt::Do(Path::simple(&action.name))
}

impl Engine<'_> {
    fn connected(&self, a: &Action, x: &Field, b: &Action, y: &Field) -> bool {
        x.type_name == y.type_name && x.kind != y.kind
            && self.port_pool(Some(a), x) == self.port_pool(Some(b), y)
    }

    fn peer<'m>(&'m self, a: &Action, port: &Field) -> Option<&'m Action> {
        let mut candidates = self.model.actions.values().filter(|b| {
            b.name != a.name && a.owner == b.owner && !b.is_abstract && b.activity.is_none()
                && b.flow_fields().any(|p| self.connected(a, port, b, p))
        });
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first)
    }

    fn buffer_sources(&self, action: &Action, explicit: &HashSet<String>,
        visiting: &mut HashSet<String>, planned: &mut Vec<ActivityStmt>) -> bool {
        if visiting.len() >= MAX_NESTING || !visiting.insert(action.name.clone()) {
            return false;
        }
        for port in action.flow_fields().filter(|p| p.kind == FieldKind::Input) {
            if !self.lookup_type(&port.type_name).is_some_and(|t| t.keyword == "buffer") {
                continue;
            }
            let Some(pool) = self.port_pool(Some(action), port) else { continue };
            if self.flow_produced.get(&port.type_name).is_some_and(|outputs| outputs.iter()
                .any(|o| o.record.pool.as_ref() == Some(&self.pools[pool].name))) {
                continue;
            }
            let Some(source) = self.peer(action, port) else { continue };
            if explicit.contains(&source.name) || planned.iter().filter_map(direct)
                .any(|p| p.last() == source.name) { continue; }
            if !self.buffer_sources(source, explicit, visiting, planned) { return false; }
            planned.push(traversal(source));
        }
        visiting.remove(&action.name);
        true
    }

    pub(super) fn infer_sequence(&self, statements: &[ActivityStmt]) -> Option<Vec<ActivityStmt>> {
        if !statements.iter().filter_map(direct).filter_map(|p| self.model.action(p.last()))
            .any(|a| a.flow_fields().next().is_some()) {
            return None;
        }
        let explicit: HashSet<_> = statements.iter().filter_map(direct).map(Path::leaf).collect();
        let mut planned = Vec::new();
        let mut changed = false;
        for stmt in statements {
            let Some(action) = direct(stmt).and_then(|p| self.model.action(p.last()))
                .filter(|a| a.activity.is_none()) else {
                planned.push(stmt.clone());
                continue;
            };
            let before = planned.len();
            if !self.buffer_sources(action, &explicit, &mut HashSet::new(), &mut planned) {
                // Never emit part of a cyclic chain as a valid solution.
                planned.truncate(before);
            }
            changed |= planned.len() != before;
            let mut branches = vec![Activity::Sequence(vec![stmt.clone()])];
            for port in action.flow_fields() {
                if self.port_pool(Some(action), port).is_none() ||
                    !self.lookup_type(&port.type_name).is_some_and(|t| t.keyword == "stream") {
                    continue;
                }
                if let Some(peer) = self.peer(action, port) {
                    if !explicit.contains(&peer.name) {
                        branches.push(Activity::Sequence(vec![traversal(peer)]));
                    }
                }
            }
            if branches.len() > 1 {
                planned.push(ActivityStmt::Parallel { branches, join: JoinSpec::All });
                changed = true;
            } else {
                planned.push(stmt.clone());
            }
        }
        changed.then_some(planned)
    }

    // A parallel block has no lexical producer-first guarantee. Evaluate
    // stream data dependencies in topological order within the same group.
    pub(super) fn stream_order(&self, branches: &[Activity]) -> Option<Vec<usize>> {
        let actions: Vec<_> = branches.iter().map(|Activity::Sequence(stmts)| {
            if stmts.len() != 1 { return None; }
            self.model.action(direct(&stmts[0])?.last())
        }).collect::<Option<_>>()?;
        let mut deps = vec![Vec::new(); actions.len()];
        for (i, a) in actions.iter().enumerate() {
            for input in a.flow_fields().filter(|p| p.kind == FieldKind::Input) {
                if !self.lookup_type(&input.type_name).is_some_and(|t| t.keyword == "stream") { continue; }
                for (j, b) in actions.iter().enumerate() {
                    if i != j && b.flow_fields().any(|p| self.connected(a, input, b, p)) {
                        deps[i].push(j);
                    }
                }
            }
        }
        if deps.iter().all(Vec::is_empty) { return None; }
        let mut done = vec![false; actions.len()];
        let mut order = Vec::new();
        while order.len() < actions.len() {
            let next = (0..actions.len()).find(|&i| !done[i] && deps[i].iter().all(|&j| done[j]))?;
            done[next] = true;
            order.push(next);
        }
        Some(order)
    }

    pub(super) fn needs_initial_state(&self, action: &Action, field: &Field) -> bool {
        if !self.lookup_type(&field.type_name).is_some_and(|t| t.keyword == "state") { return false; }
        let Some(i) = self.port_pool(Some(action), field) else { return false };
        self.pools[i].instances.is_empty()
    }
}
