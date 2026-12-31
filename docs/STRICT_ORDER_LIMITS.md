# Strict numeric order at 64-bit boundaries

The scalar constraint solver propagates inclusive bounds from strict
relations. Previously this used signed `v-1` or `v+1` on an i64
carrier, even for unsigned fields. On the debug build of main
`90d1ca297b27f26d3fbbc623d1dff8c007b44f70`, the following validly
parsed models caused Rust arithmetic-overflow panics (exit 101):

- signed `x > 9223372036854775807`;
- signed `x < (-9223372036854775807 - 1)`;
- `x > y` with a signed `y` constrained to `9223372036854775807`;
- an active implication forcing `x > 9223372036854775807`;
- valid unsigned `bit[64] x` constrained by `x > 0x7fffffffffffffff`.

The first four have no representable witness for the stated strict
relation. A debug panic (or wrapping arithmetic in an optimized build)
is not an acceptable solver outcome. The last relation has the entire
upper half of the unsigned 64-bit space as valid witnesses.

## Bounded fix

Use a checked predecessor/successor in the declaration's numeric order.
Unsigned adjacency crosses the sign bit of the i64 carrier normally, but
does not wrap from zero to the maximum or vice versa. A strict endpoint
with no representable neighbor marks a conflicting scalar domain rather
than overflowing. Variable-bound propagation, implication repair and
scalar repair share the same checked ordering rule. The numeric scalar
checker uses the assigned field's name-keyed domain, including equality
class aliases. The unsigned full-domain sentinel is recognized as the
exact pair of bounds, not each component separately, so ordinary
`0x8000000000000000` and `0x7fffffffffffffff` endpoints retain their
meaning. General signed strict repair uses checked arithmetic as well.

No unrelated parser, campaign planner, cross-action solving or enum
semantics changes are needed. Mixed-signedness ordering remains checked
at assignment rather than propagating a bound in an incompatible
numeric ordering. The solver is still a bounded propagation and repair
engine; this change does not introduce an SMT backend, full-width
disjoint unsigned range unions, complete mixed-type arithmetic semantics,
general UNSAT proofs, or full PSS 3.1 conformance.

## Verify

```sh
cargo test --locked --test strict_order_limits
cargo test --locked --all-targets
```

The directed regression uses independent signed and unsigned endpoint
expectations, seeded scenario executions, unsigned high-half variation,
two-variable strict propagation, equality aliases, active and inactive
implications, and actual CLI campaign acceptance/rejection. The
diagnostic `satya solve` retains its existing legacy ability to print
unsatisfied assignments; it does not establish a legal witness by exit
status alone. The strict `satya campaign` entry point rejects an
impossible model and does not emit an executable campaign for it, while
a legal neighbor at the signed maximum produces an accepted manifest.
