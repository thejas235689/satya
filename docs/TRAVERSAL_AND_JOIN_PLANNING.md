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

The historical proof-slice-2 check for row 34 has two independent test
defects: it checks step index 1 as if it were always the continuation, and
it requires `join_none` and `join_first(1)` trace strings to be identical
despite describing different dependencies. It is left unchanged for
baseline comparison. The join-dependency regression tests assert the
separate policies and membership directly.
