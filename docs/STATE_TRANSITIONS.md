# Bounded sequential state transitions

Satya models a constrained subset of PSS 3.1 state objects (sections 9.3.3,
12.5 and 13.3): a single-slot pool bound to concrete action input/output
ports, an implicit initial object, explicit committed writes, stable
read-only snapshots and the previous instance inside state-type constraints.

Run the example:

```sh
cargo build --locked
target/debug/satya solve examples/state/power_transition.pss --action pss_top::reg_stress_test --seed 7 -o /tmp/power-state.txt
cargo test --locked --test state_transitions
```

The trace should contain exactly one inferred `power_up` followed by five
`reg_access` steps. `curr.initial=1`, `curr.mode=0`, `next.initial=0`,
`next.mode=2`, and every read sees mode 2; the flow records share one
pool and object identifier. The previous version is exposed in trace fields
for diagnosis, not as an extra PSS action-side reference.

For example, the state type may impose the following sequencing constraint:

```pss
state count_s {
    rand bit[4] value;
    constraint initial -> value == 0;
    constraint value == prev.value + 1;
};
```

The initial object has no predecessor; sequencing constraints using `prev`
are vacuous there. A write is checked against its pool's current payload
before that payload can be replaced. An input sees the same version until a
successful write. A dry bounded search can insert preceding leaf actions from
the same component/pool when the requested action's demand is not met.
Candidate solves do not record speculative steps or writes; the chosen path
is replayed with pinned numeric assignments. Unresolved transitions are
reported, not committed. Search is limited to four preceding actions and
128 candidate/goal solves, trying up to four seeds per edge; exhaustion is
not a proof of unsatisfiability. The numerical solver is not complete.

The original issue #4 sample used nonstandard `exec init`, state
`inout`/`share` fields, and action-side `pwr.prev.mode` and
`pwr.next.mode`. PSS 3.1 requires state flow objects through input/output
ports; `prev` is scoped inside the state definition; `next` can be chosen
as the name of an output port but is not an implicit state reference.
Component initialization uses `init_down`/`init_up`; it cannot assign
directly to a pool as a state value. Use `initial` constraints instead.

Limits: only direct scalar numeric/enum state payloads, top-component pool
ownership, an unambiguous explicit bind, one state pool per action, and
sequential leaf actions (no pre_solve side effects) and simple parallel
join_all leaf readers of a pre-existing state. Writes and transition inference
inside concurrent groups are rejected. Multiple top-level
pools of the same type may be explicitly bound to distinct action ports.
Mixed state/non-state flows and resource claims, general concurrent state ownership, hierarchical/repeated component ownership,
nested payloads, simultaneous solve-time mutable component state and state-object
planning, and native target execution are not covered by this subset.
The generated trace is planning evidence, not execution on a DUT and not
full PSS 3.1 conformance.
