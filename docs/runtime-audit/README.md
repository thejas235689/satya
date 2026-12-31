# Full pinned native runtime audit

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
