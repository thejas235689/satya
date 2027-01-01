# Observed RTL functional coverage closure benchmark

This benchmark demonstrates **bounded automatic closure from actual DUT output
observations**, not from Satya's model-sample counts. It complements
`tools/campaign_goal_fill.py` (coverage of model samples for checked campaign
cases) and `tests/campaign/rtl.sh` (full DMA reference campaign, missing/corrupt
trace rejection and selective replay). Neither existing tool is modified.

## Reproduce

With Rust, Python 3.12, a C++ compiler and make installed:

```sh
cargo build --locked --release
python3 -m pip install 'verilator==5.54.0' 'z3-solver==4.15.4.0'
python3 tests/coverage_closure/test_benchmark.py
python3 tests/coverage_closure/benchmark.py --verilator verilator-cli \
  --out observed-evidence
python3 tests/coverage_closure/benchmark.py --verilator verilator-cli \
  --variant healthy --seeds 1 --out observed-repeat
python3 tests/coverage_closure/compare_repeat.py \
  observed-evidence/healthy-1 observed-repeat/healthy-1 --out repeat.json
```

Use `--satya /path/to/satya`, `--verilator /path/to/verilator` and
`--z3 /path/to/z3` to select installed tools. Output directories must be new.
Default seeds are 1, 100, 1000; baseline is six independent Satya random
witnesses per seed. The targeted stage attempts at most two rounds of missing
bins. The runner accepts 1–8 seeds, 1–16 baseline attempts, 1–3 rounds and a
bounded per-process timeout. The real simulator is compiled separately for the
healthy DUT and each of two RTL mutations.

## Exact target bins, checker and algorithm

The small synthetic handshake DUT consumes a single unsigned 8-bit ADD or SUB
operation and responds one cycle after acceptance with result and carry
(ADD)/borrow (SUB). For each opcode, response classes are disjoint and
reachable:

| Class | Actual response bits |
| --- | --- |
| zero | result = 0, regardless of flag |
| edge | result = 255, regardless of flag |
| flag | flag = 1 and result is neither 0 nor 255 |
| ordinary | flag = 0 and result is neither 0 nor 255 |

The target is all eight opcode × response-class bins, minimum one verified hit
each. The scoreboard records the actual accepted input pins and output pins
and checks exactly one request, one correctly timed response, independently
computed arithmetic and flag. Only a verified observation can be credited;
missing, wrong, duplicated, malformed or mistimed responses get **no** credit.
No covergroup result, requested goal, generated plan, simulator pass message,
or solver SAT answer establishes an observed bin.

1. Run the baseline using Satya's actual `gen --backend json --strict` and
   execute each generated vector on Verilator.
2. Derive the missing bins only from the independent pin scoreboard.
3. Choose a missing bin and add its inverse stimulus constraint to a copy of
   the PSS model. Run Satya's actual `solve-smt` against Z3 to find a legal
   witness (not a fixed lookup vector).
4. Execute that witness on RTL, check and classify the observed response, and
   recompute misses before each next target. On a failed response, exclude the
   previous witness when retrying, still requiring genuine observed progress.
5. Stop at closure or the bounded round limit. Separately continue the same
   baseline with an equal number of random attempts, using subsequent seeds,
   to compare coverage for the same test-count budget.

## Measured reference result

The original exact public Satya base was
`dd1930038a721057b6c5eeec800ea9c3f26ff82a`. Local cloud runs used
Verilator 5.054 (package 5.54.0) and actual Z3 4.15.4. The benchmark's
reproduction evidence is saved by the dedicated **Observed RTL coverage
closure** CI workflow, including the actual PSS models, witness results,
pin traces, per-attempt verdict, tool/version and source/binary hashes,
and runtime measurements.

| Seed | Observed baseline (6 tests) | Added targeted tests | Final observed closure | Equal-budget random |
| --- | ---: | ---: | ---: | ---: |
| 1 | 4/8 | 4 | 8/8 (10 total) | 4/8 (10 total) |
| 100 | 3/8 | 5 | 8/8 (11 total) | 4/8 (11 total) |
| 1000 | 4/8 | 4 | 8/8 (10 total) | 4/8 (10 total) |

All 31 closed-loop healthy transactions were verified; the 13 added
goal-directed attempts hit their actual requested missing bin. The comparator
is a test-count comparison, not a speed claim: exact SMT can take longer per
witness than random generation. Each JSON summary records solver and
simulator subprocess wall time separately, and the build record records
compilation time. Absolute time varies with machine load.

Two separately compiled RTL fault controls on seed 1 each reached only 7/8
bins after the bounded retry: the dropped SUB edge response left
`sub:edge` uncovered, and the corrupted ADD edge output (255 expected, 254
observed) left `add:edge` uncovered. Each target was attempted twice with
different solver witnesses; neither faulty response got credit.
The default suite succeeds only if healthy closure and both expected negative
controls hold. Standalone `--variant drop` or `--variant corrupt` exits
nonzero even when the intended defect is detected. A repeated independent
healthy run compares normalized model hashes, vectors, target selection,
per-case verdicts and actual request/response pin records; wall times and
performance messages are intentionally excluded from equality.

## Boundary

This is an eight-bin, synthetic, single-transaction functional-coverage
benchmark and a reusable closed-loop example, not generic automatic inversion
of arbitrary user covergroups, CPU/DMA/UVM signoff, full PSS conformance,
hardware verification, simulator code coverage, or a claim that every
real-world coverage goal is satisfiable. The inverse constraints are an
explicit hand-authored adapter for these eight response classes. Unsatisfiable,
failed, timed-out or invalid witnesses never earn a coverage credit. Broader
production use requires independent DUT monitors, specified coverage targets,
appropriate target constraints and project-specific validation.
