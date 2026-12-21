# Traversal compatibility and join planning

Satya accepts `do sub.action;` and `do sub.child.action;` as a
compatibility extension, not as proof of normative PSS 3.1 traversal
syntax. Each path segment names a real child instance relative to the
current component. The final action must belong to that child's type.
Unknown paths are unresolved rather than selecting an unrelated action
with the same unqualified name. Component-type syntax (`C::action`) and
action-handle traversal remain separate.

Fine-join trace and JSON output report a plan distinct from a flat
parallel group. Branch ranges and continuation ranges are half-open
zero-based step indices. Static policies record selected zero-based
branch indices; `join_first` records the solved count, not an invented
set of statically selected branches. The continuation retains the
surrounding scope's group, not the inner parallel block's group.

This is planning evidence, not proof of target runtime wake-up or wait
ordering. Existing executable exporters do not implement fine-grained
join runtime scheduling. Standard PSS conformance is not claimed.

The historical row 34 predicate is retained in Git at commit
`2f35968546314810bf22376b91e85db25446929d`
(`tests/feature_proof/proof-slice-2.sh`). It assumed fixed continuation
indices and required `join_none` and `join_first(1)` traces to be identical
despite testing two different dependencies. The corrected row keeps the
four original fixtures and verifies the JSON plan against the concrete
actions, branch and continuation ranges, group membership, policies,
completion count, and branch selection. An explicit `join_all` reference
also checks that the continuation follows both branches. Slice 2 uses Python 3 to
parse the structured JSON for this row. The proof covers planning only;
it does not certify executable target scheduling semantics.
