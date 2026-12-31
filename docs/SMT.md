# Optional exact SMT solver (bounded action-local fragment)

Satya now offers a separate, opt-in command for exact satisfiability solving
through a local Z3 executable. It does **not** replace the existing seeded
domain-propagation solver, run action activities, generate C or UVM, nor claim
full PSS 3.1 conformance.

Install Z3 from your normal OS package source, then run:

```sh
satya solve-smt examples/smt/bounded_packet.pss --action packet
satya solve-smt examples/smt/contradiction.pss
```

Use `--z3 /absolute/path/to/z3` to select a local executable explicitly.
`--timeout-ms N` sets a per-query timeout (1–60,000 ms, default 5,000).
The backend executes up to two queries (status, then a fresh status/model
query on SAT); each has its own deadline and 1-second wall-clock grace.
No shell or remote solver is used. Generated SMT symbols are internal names,
not interpolated PSS identifiers.

## Accepted scope

Exactly one action, standalone or within a single otherwise-empty component.
Fields are explicitly bounded signed `rand int in [lo..hi] name;` or
`rand bool name;`. Decimal bounds and literals only (no leading zero except
zero). Boolean expressions are typed; numeric expressions cannot be used as
Boolean tests or vice versa. Constraints are either a single expression or a
named/unnamed block of semicolon-terminated expressions.

Supported expressions:
- Signed decimal literals, field references, `true`, `false`, parentheses.
- Integer unary plus/minus, addition/subtraction/multiplication.
- Integer comparisons and same-sort equality/inequality.
- Boolean negation, conjunction, disjunction and implication.

All arithmetic must be provably in the signed 32-bit range using conservative
interval analysis of the declared field bounds. Expressions with possible
overflow are rejected even if other constraints might exclude the problematic
bounds. This preserves exact mathematical integer semantics without silently
assuming wraparound or a specific expression coercion.

The restricted parser rejects arrays, structs, sized/unsigned fields and
literals, enums, floating point, references, initialization, soft/default or
dynamic constraints, component attributes, activity, inheritance, exec bodies,
imports, packages, arbitrary function calls, division/modulo, bitwise
operators, casts, unknown declarations, and every other unimplemented form.
The existing full frontend is intentionally lenient; using a separate strict
subset parser prevents omitted unsupported syntax from being advertised as
exact SAT/UNSAT. Limits: 64 fields, 128 constraints, 4,096 tokens, depth 64,
64 KiB source and 1 MiB solver output.

## Outcome

| Exit | Output | Meaning |
|---|---|---|
| 0 | SAT and field assignments | Local solver returned a complete witness independently checked against field bounds, types and every constraint |
| 2 | UNSAT | Local solver returned UNSAT for the bounded encoded fragment; not an independently checked proof certificate |
| 3 | UNKNOWN | Local solver could not decide within its configured limits |
| 1 | error diagnostic on stderr | Unsupported input, missing or failed solver, wall-clock timeout, malformed response or invalid witness |

There is no fallback from backend error or UNKNOWN to an apparent solve.
Protecting against corrupted SAT witnesses is not the same as proving an
arbitrary executable's UNSAT claims; use a trusted installed Z3 executable.

## Verification

```sh
SATYA_REQUIRE_Z3=1 cargo test --locked --test smt_solver
```

The real backend tests include a nonlinear bounded SAT example, contradictory
integer parity and Boolean conditions, exhaustive small-domain oracle
comparisons, signed endpoint and CLI status checks. Independent controls reject
missing/incorrect/out-of-domain/duplicate/extra witness values, malformed
responses, failing/missing backend, wall-clock timeout and unsupported syntax.
Without Z3 only the backend-independent controls run; the dedicated CI job
requires real Z3.
