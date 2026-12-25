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

- [Example 8](07_types/ex08_uart.pss) uses explicit UART mode encodings. With UNKNOWN excluded, the only legal values are 10, 20, 35 and 40. Seeds 9, 13 and 15 previously produced an illegal 1. Each run now checks the selected value against the legal set.
- [Example 9](07_types/ex09_string.pss) adds an action to observe the data structure. A one bit selects FOO and a zero bit selects BAR. The runner checks the bit and its matching JSON string together on every seed. [The flat version](07_types/ex09_flat.pss) isolates the same relation without a structure.
- [Native DMA output](20_realization/target_c.pss) and [native call order](06_scheduling/target_order.pss) compile and execute generated C. The latter checks that ARMED precedes DRAINED. Review target code before running modified models.

## Run all models

Use a new or empty output directory for each run. Set `CC` to select a C compiler.

```sh
python3 "$D/run.py" --satya "$S" --out target/pss31-strict
```

The runner exits 0 when every expectation holds, 1 for a discrepancy and 2 for a setup or execution error. CI uses this strict command and checks the total counts. A rejected model passes only when it produces the expected diagnostic. The job uploads the traces even on failure.

### Regression results

The [original run](https://github.com/thejas235689/satya/actions/runs/51744370064) exposed 55 discrepancies. The updated engine uses the same 130 models and unchanged [expectations](cases.json). After the fixes, 13 invalid inputs stop at the checker. The other 117 models account for 371 solver invocations per build.

| Result | Models | Interpretation |
|---|---:|---|
| MATCH | 117 | Specified observations held for every selected seed, including a blocked cyclic schedule. |
| REJECTED | 13 | Invalid inputs produced the required diagnostics. |
| GAP | 0 | Every tested observation agreed. |
| ERROR | 0 | No crash, timeout or harness failure. |

Examples cover buffers, streams, state, shared and locked channels, hierarchy, scheduling, the nine integer declarations from section 7.2.2, floating point, enums, strings, aggregates, expressions, templates, pools, constraints, inference, coverage, inheritance, packages, conditional code, realization and core library functions. The original 162 feature checks remain independent.

### Reading the evidence

- `summary.md`, `results.csv` and `results.json` report outcomes by model. Each model has a folder with check output, seed-specific solve traces and JSON scenarios for positive cases. Native checks also retain the C, compiler log and stdout.
- Each manifest entry has the same relative path as its model. Unless specified, the root is `test` and the only seed is 1. A seed count N tests seeds 1 through N. Membership checks do not require every legal value to appear.
- In a plan, spaces separate consecutive groups and `+` joins parallel peers. The comparator ignores listing order within a parallel group. A field path such as `1.rx.tag` refers to the second step in the expected plan. Unindexed fields belong to step zero. Flow checks compare port direction, pool, object identity and selected fields. Resource checks compare lock mode, capacity and conflicts inside each parallel group.
- JSON verifies typed values and concrete actions. The trace adds unsatisfied or unevaluated constraints and coverage observations. A missing coverage report means insufficient evidence of sampling. It does not establish the internal counter value. Floating-point cases use exact binary values and compare the bit representation printed by Satya.
- A plan or trace does not establish target timing, runtime synchronization, UVM simulation, or DUT behavior. This is a focused regression suite. It does not establish full language compliance.

### Limits of the checks

- Flow inference handles direct traversals with a unique compatible peer in the same component and pool. Ambiguous producer choices and cyclic dependencies are left unresolved. A parallel stream is evaluated in data-dependency order within its original group.
- Random strings use a finite set of bound values and literals. Repeat formatting supports numeric expressions and bounded iterations. These checks do not cover every string directive or arbitrary symbolic string expression.
- Component widths use numeric template arguments and defaults. Coverage records the sampled values and monitor matches observed by the scenario engine.
