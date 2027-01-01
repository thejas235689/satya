# Full pinned native runtime audit

## Latest complete language audit (5c28c9f2)

The final immutable language candidate `5c28c9f2a76f484ed2e3790c01146ff4a0b15c49`
was run against the same pinned upstream corpus and the exact 1,279 unique
(test, revision, seed) keys in the `dd1930038` audit below. The integrated
roadmap source retains **byte-identical** CLI/solver/interpreter source,
Cargo manifest/lock and corpus runtime adapter to this candidate; its
additional DMA/UVM/coverage changes affect test fixtures, not native language
execution.

| Verdict | dd1930038 rerun | 5c28c9f2 exact |
|---|---:|---:|
| Pass | 332 | 382 |
| Fail | 410 | 361 |
| Unsupported | 537 | 536 |
| Total | 1,279 | 1,279 |

The final checker reported L0 trust true and 50 of 197 models passed every
seed. The audit improved 49 failing and one unsupported seeded executions
to passing, with **zero adverse verdict transitions**. Remaining 361 failures
and 536 unsupported runs are retained; this is not a green full PSS runtime
suite or a conformance percentage.

| Model with changed verdicts | Improved seeded runs |
|---|---:|
| constraint.soft_priority_decl.001 | 16 FAIL -> PASS |
| constraint.soft_priority_extension.001 | 16 FAIL -> PASS |
| constraint.soft_priority_with.001 | 16 FAIL -> PASS |
| proc.expr.cast.precedence.001 | 1 UNSUPPORTED -> PASS |
| types.cast.constraint.001 | 1 FAIL -> PASS (63 still fail) |

[All per-seed baseline/candidate verdicts](5c28c9f2-comparison.tsv),
SHA-256 `b52828150cd3f74dcda9954575d283d64556d990f0e247bd271b6ab576bc9068` (LF-normalized from original
CRLF evidence SHA-256 `a62b59c3a7afd1b1cb62c34280bd44e2b2649c82ef0058e4af0f4c131343aabc`).
[Changed verdict summary](5c28c9f2-delta.tsv),
SHA-256 `0b569588a5667432e9a48d0d68437ae576580b273446fed5ccc8370edfd419ac` (LF-normalized from original
CRLF evidence SHA-256 `8714b802240d906616024d0f5a53eaf74209864fea9c3ec9e1dc9814febb3896`).
Immutable tested CLI binary SHA-256
`3e6491f9b33dfcd4898a4a2753db82419b5334c4c86414c397a4a21ddc26c43c`
before/after. Raw final checker report JSON SHA-256
`dafe7cd7cc01c10813711403e35c6623bd2e5e7eee1794598fb84c98ba8575c0`.
The full audit may exit nonzero due to recorded failures; the selected
236-seed runtime gate remains a separate required green check.

## Prior pinned baseline audit (dd1930038)

The audit ran the public Satya release build at
`dd1930038a721057b6c5eeec800ea9c3f26ff82a` against the unmodified upstream
`psstools/pss-corpus` revision
`c8d5f37400fa77fde22a1a52455936f990c142a1`, on the Dot cloud Linux machine,
using the upstream checker 0.1.0. The DMA mutation change touches only test
stimulus, oracle, CI evidence and documentation, not the native interpreter.

**197 models; 1,279 unique test/seed runs; 332 PASS, 410 FAIL, 537 UNSUPPORTED;
46 models passed every seed.** All 1,279 verdicts were recorded, no duplicate
pairs or infrastructure verdicts. The external checker exited 1 due to
its failing runtime expectations; this is a completed audit, not a green
runtime suite. L0 trust was reported true by the checker, which does not
make the remaining unsupported tests pass.

The compact [per-seed verdict data](dd1930038.tsv) is extracted from the
unmodified checker report. Its SHA-256 is
`473e4b191e44cd535909087ea14ebfc6002ce66f1b19dd6fb427ee844402d48d`.
The originating checker report JSON SHA-256 is
`9626a4c80f884d071bf496a3b5e60eab1e86c5afd586ee657abfc9c0298cb0c5`.
Reproduce with the pinned corpus and the command in
[CORPUS.md](../CORPUS.md#native-runtime-gate); the complete report is generated
under the selected output directory. These hashes are provenance of this
run, not an assertion that a future report's timestamps will match.

| Area | Pass | Fail | Unsupported |
|---|---:|---:|---:|
| L0-protocol | 12 | 0 | 4 |
| L0-tap | 0 | 0 | 4 |
| act | 239 | 94 | 81 |
| comp | 1 | 1 | 6 |
| constraint | 64 | 103 | 49 |
| cov | 0 | 40 | 16 |
| exec | 0 | 0 | 20 |
| flow | 0 | 24 | 120 |
| mem | 0 | 0 | 34 |
| neg | 0 | 1 | 6 |
| proc | 16 | 3 | 72 |
| resource | 0 | 16 | 40 |
| sync | 0 | 0 | 3 |
| types | 0 | 128 | 82 |
| **Total** | **332** | **410** | **537** |

## Comparison with the previously published full matrix

The historical report in [RUNTIME_MATRIX.md](../RUNTIME_MATRIX.md) contained
334 pass, 376 fail, and 569 unsupported. The current comparison found:

| Model | Previous pass/fail/unsupported | Current pass/fail/unsupported |
|---|---:|---:|
| act.lookahead.sub.001 | 2/30/0 | 0/32/0 |
| act.uid.001 | 0/0/8 | 0/8/0 |
| flow.state.basic.001 | 0/0/8 | 0/8/0 |
| resource.comp.pool.001 | 0/0/8 | 0/8/0 |
| resource.lock.pool.001 | 0/0/8 | 0/8/0 |

All other 192 model-level aggregate counts are unchanged. Moving an
unsupported construct to a failing result is not a success. These gaps
belong to native execution; they are separate from observed DMA RTL,
generated C and generated UVM regressions.
