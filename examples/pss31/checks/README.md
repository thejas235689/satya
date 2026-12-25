# PSS 3.1 example checks

These **130 standalone models** exercise selected concepts in Chapters 4–21 of the November 2026 Portable Test and Stimulus Standard. Sections 5 through 7.6 have the most examples. Each file includes its section number. The suite uses Python 3.9+ and a C11 compiler in addition to the Satya CLI. It needs no Python packages or copy of the standard.

## Try a case

From the repository root, build Satya and inspect a complete buffer transfer.

```sh
cargo build --locked --release
S=./target/release/satya
D=examples/pss31/checks
"$S" solve "$D/05_modeling/buffer_fanout.pss" --action test --seed 1
python3 "$D/run.py" --satya "$S" --out target/buffer-run --case buffer_fanout
```

The sender sets tag 37. The two readers must receive that same tag from the same object in pool `packets`. They should appear in the same parallel group after the sender. Compare [stream_pair](05_modeling/stream_pair.pss) with [stream_reverse](05_modeling/stream_reverse.pss) to see what happens when the reader is listed first in a parallel block.

## Reproduce the two data-type examples

```sh
"$S" solve "$D/07_types/ex08_uart.pss" --action configure --seed 9
"$S" solve "$D/07_types/ex09_string.pss" --action test --seed 1
```

- [Example 8](07_types/ex08_uart.pss) uses explicit UART mode encodings. With UNKNOWN excluded, the only legal values are 10, 20, 35 and 40. Version 0.88.0 reported 1 on seeds 9, 13 and 15 of 16, even with a satisfied inequality.
- [Example 9](07_types/ex09_string.pss) adds an action to observe the data structure. A one bit selects FOO and a zero bit selects BAR. The text field was missing from the JSON. [The flat version](07_types/ex09_flat.pss) isolates the same relation without a structure.
- [Native DMA output](20_realization/target_c.pss) and [native call order](06_scheduling/target_order.pss) compile and execute generated C. The latter checks that ARMED precedes DRAINED. Review target code before running modified models.

## Run all models

Use a new or empty output directory for each run. Set `CC` to select a C compiler.

```sh
python3 "$D/run.py" --satya "$S" --out target/pss31-strict
python3 "$D/run.py" --satya "$S" --out target/pss31-comparison --regression
```

The first command is strict. Exit 0 means all expectations held, 1 means a difference was observed and 2 means a setup or execution error. The second checks for differences from [the reviewed observations](known_gaps.json). CI uses the second mode and writes every discrepancy to the job summary. A successful comparison can include open issues. A new issue, changed list of failed seeds, changed diagnostic category, or disappearance of a recorded issue requires review. When a fix is verified, remove its resolved entry from the reviewed list. Preserve the expectation in [cases.json](cases.json).

### Reference run on Satya 0.88.0

At [51505c1](https://github.com/thejas235689/satya/tree/51505c1aec9eae5dc935975397b7b277d2a9f143), debug and release runs agreed over 381 solve invocations. All 130 models were checked. Three inputs stopped at the checker, including two expected rejections and an unexpected rejection of a binding list.

| Result | Models | Interpretation |
|---|---:|---|
| MATCH | 73 | Specified observations held for every selected seed, including a blocked cyclic schedule. |
| REJECTED | 2 | The invalid input produced the required diagnostic. |
| GAP | 55 | One or more expectations differed. These remain open. |
| ERROR | 0 | No crash, timeout or harness failure. |

Examples cover buffers, streams, state, shared and locked channels, hierarchy, scheduling, the nine integer declarations from section 7.2.2, floating point, enums, strings, aggregates, expressions, templates, pools, constraints, inference, coverage, inheritance, packages, conditional code, realization and core library functions. The original 162 feature checks remain independent.

### Reading the evidence

- `summary.md`, `results.csv` and `results.json` report outcomes by model. Each model has a folder with check output, seed-specific solve traces and JSON scenarios for positive cases. Native checks also retain the C, compiler log and stdout.
- Each manifest entry has the same relative path as its model. Unless specified, the root is `test` and the only seed is 1. A seed count N tests seeds 1 through N. Membership checks do not require every legal value to appear.
- In a plan, spaces separate consecutive groups and `+` joins parallel peers. The comparator ignores listing order within a parallel group. A field path such as `1.rx.tag` refers to the second step in the expected plan. Unindexed fields belong to step zero. Flow checks compare port direction, pool, object identity and selected fields. Resource checks compare lock mode, capacity and conflicts inside each parallel group.
- JSON verifies typed values and concrete actions. The trace adds unsatisfied or unevaluated constraints and coverage observations. A missing coverage report means insufficient evidence of sampling. It does not establish the internal counter value. Floating-point cases use exact binary values and compare the bit representation printed by Satya.
- A plan or trace does not establish target timing, runtime synchronization, UVM simulation, or DUT behavior. This is a focused regression suite. It does not establish full language compliance.
