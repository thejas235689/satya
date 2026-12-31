# Running a portable stimulus campaign

Use `satya campaign` to turn a set of field and timing goals into one replayable
suite. The example uses the same [PSS actions and covergroup](../examples/campaign/dma_lib.pss)
at [IP](../examples/campaign/single_channel.pss) and
[subsystem](../examples/campaign/two_channel.pss) level.
The host driver copies data between memory banks and checks every word.
The UVM test checks stimulus delivery, concurrency, timing and completion on
two sequencers. Neither example contains an RTL DMA controller.

## Build and run the two-channel example

Run from the repository root on Linux with Rust, Python 3.9+ and a C11 compiler.
Choose a fresh output directory for each generation so stale traces stay separate.

```bash
cargo build --locked --release
S=target/release/satya
D=target/dma-suite
"$S" campaign examples/campaign/dma.psf --action test \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges \
  --skew-us -2,0,2 --seed 1 --tries 4 -o "$D"

cc -std=c11 -Wall -Wextra -Werror -pthread -I"$D" \
  "$D/campaign.c" examples/campaign/dma_host.c -o "$D/run"
"$D/run" > "$D/events.jsonl"
python3 "$D/coverage.py" "$D/manifest.json" "$D/events.jsonl" -o "$D/results"
```

Expect 24 cases from 4 beat counts (1, 2, 15, 16), 2 directions and 3 skews.
Each case resets both banks, launches two transfers and waits for both before
checking the contents. The legal offset must satisfy `offset_words + beats <= 16`.
A 16-beat transfer therefore forces offset zero. Check the manifest to see the
chosen offset for each channel.

| File | Purpose |
|---|---|
| `manifest.json` | Case IDs, original goals, chosen seed, generation method, step values, resource claims, branch ranges, launch delays, model samples and unresolved goals |
| `campaign.c` and `satya_campaign.h` | POSIX host scheduler and target callback contract |
| `campaign.sv` | UVM package with typed sequence items, one-item sequence and virtual campaign sequence |
| `coverage.py` | Standalone Python trace verifier and replay tool |
| `results/coverage.json` | Completed IDs, pending IDs, unfilled goals, attempt history and model samples for completed cases |

## Construct tests and reach corner cases

Repeat `--axis` to request the Cartesian product. Inputs may be a PSS file,
multiple files, a project with relative `-pss` paths, or a Satya JSON model.
Use unique action names. The switches below are Satya CLI options.

| Selector | Effect |
|---|---|
| `--axis move_dma.beats=1,4,16` | Require the same value at every occurrence of the action |
| `--axis 'move_dma[0].beats=16'` | Constrain just the first traversal, counting from zero in solved order |
| `--axis move_dma.beats=edges` | Take both endpoints and adjacent values of a constant inline range or unsigned 1–63 bit domain |
| `--axis move_dma.beats=bins` | Expand all distinct integer values from unconditional explicit bins on that action's field |
| `--skew-us -2,0,2` | Delay the first step of each branch by its rank times the absolute spacing. Negative spacing reverses rank. Zero releases the lanes together. |
| `--seed 1 --tries 4` | Try seeds 1 through 4 during sampling and again for each missing field tuple |

The solver first samples the unconstrained model, retaining the first witness
that satisfies each requested tuple. For uncovered tuples it adds equalities
to the existing solve constraints, then checks the resulting assignment and
the actual target occurrences. Timing variants share the same solved data.
The maximum is 4,096 cases, 256 tries per tuple and 1,000,000 microseconds of
spacing. The command records an unfilled goal and exits nonzero if a tuple has
no accepted witness. A bounded search failure leaves feasibility unknown.
An input or configuration error can stop generation before the manifest is written.

Try opposite directions and distinct burst sizes on two simultaneous channels.

```bash
"$S" campaign examples/campaign/dma.psf \
  --axis 'move_dma[0].write_en=1' --axis 'move_dma[1].write_en=0' \
  --axis 'move_dma[0].beats=1,16' --axis 'move_dma[1].beats=2,15' \
  -o target/asymmetric
```

## Constrain several transfers together

When an enclosing action constrains named leaf handles, the solver can plan
their random scalar fields together. For instance, declare `emit a, b, c;`,
constrain `a.val < b.val` and `b.val < c.val`, and traverse the three handles.
For 4-bit fields, goals `emit[0].val=13` and `emit[1].val=14` force the last
value to 15. A goal of 5 for the second value leaves the tuple unfilled.
The [regression](../tests/campaign/run.py) checks both cases. Use distinct
handles for independently constrained occurrences. Nested compound handles,
arrayed handles and arbitrary lookahead through conditional paths are outside
this joint solve. Repeated visits can reuse the same planned assignment.

## Debug a failure and refill coverage

Run a single case by passing its decimal ID to the generated executable.
The adapter should write diagnostics to stderr and reserve stdout for JSON.
The runtime emits start, done, error, failed and covered events. A driver
returns zero only when the operation finishes successfully. A worker failure
stops that branch, joins the other workers and blocks the continuation.

```bash
"$D/run" 7 > "$D/seven.jsonl"
python3 "$D/coverage.py" "$D/manifest.json" "$D/seven.jsonl" \
  --fill "$D/run" --timeout 30 -o "$D/replay"
```

This reuses case 7 and runs each of the other 23 cases once. Pass additional
logs in chronological order. The latest attempt for a case wins. Supply at
most one attempt per case per file. A marker without a complete matching
trace earns no credit. The verifier checks case IDs, seed, skew, step order,
lane, action, fields, claims, acknowledgments and exit status during replay.
Missing, failed and mismatched cases remain pending unless replay succeeds.
Malformed input stops verification. Never mix results from different DUT
builds or adapters, even when the stimulus matches.

Model coverpoints and crosses are sampled during solving. The report only
aggregates those samples for completed traces. Check actual DUT behavior
with independent monitors, scoreboards and functional coverage. A planned
delay is a request to the host OS. Compare recorded monotonic timestamps for
actual dispatch times and use simulated time for reproducible skew assertions.

## Port to a derivative or a new target

* For single-channel IP, replace `dma.psf` with `ip.psf`, omit `--skew-us`
  and choose another output directory. The example driver handles both designs.
* Copy a generated suite as a unit to preserve the exact assignments. Replace
  [dma_host.c](../examples/campaign/dma_host.c) with a thread-safe
  `satya_execute` implementation for your memory map and completion protocol.
  Compile the scheduler as C. The header exposes the callback with C linkage
  for C++ adapters. Add `-DSATYA_PIN_CORES` on Linux to pin worker lanes to
  distinct allowed logical CPUs. Insufficient CPUs fail the case. Logical CPUs
  can be hardware threads of one physical core.
* In UVM, compile the Accellera library first, then `campaign.sv`, then your
  testbench. Import `satya_campaign_pkg::*`. Create a `satya_campaign_seq`,
  set `case_id`, push one `uvm_sequencer #(satya_request)` into `lanes` per
  branch in order, and start the virtual sequence on null. The driver maps
  `action`, `component_path`, `fields`, `claims` and `exclusive` to the IP's
  protocol, sets `req.ok` after successful completion, then calls `item_done()`.
  Sequential steps use lane zero. See [the runnable testbench](../tests/campaign/uvm_tb.sv).
* For a different engine, consume the JSON case and preserve the branch ranges,
  lane order and join. An emulator, FPGA, or silicon target needs its own adapter.
  The generated UVM classes and POSIX threads are host code.

## Verification and scope

```bash
python3 tests/campaign/run.py
# UVM_SRC must be the absolute path to the Accellera UVM src directory.
export UVM_SRC=/absolute/path/to/uvm-core/src
bash tests/campaign/uvm.sh
```

The native tests include a rendezvous that would fail under serial execution,
a multi-step branch, an injected failure, corrupt logs, selective replay,
resource contention, infeasible and missing goals, and a relocated suite.
The UVM regression uses Accellera UVM 2020.3.1 with Verilator 5.054 and
`UVM_NO_DPI`. With the Python wheel set `VERILATOR=verilator-cli`.
It compares all 48 observed DMA transactions with the manifest and checks
the simulated launch spacing, overlap and join. The no-DPI configuration
disables the library's component-name checks.

Campaigns use a bounded subset of the [Accellera PSS 3.1 standard](https://www.accellera.org/images/downloads/standards/pss/Portable_Test_Stimulus_Standard_v3.1.pdf).
Use hard constraints on integer fields representable in signed 64 bits,
sequential actions, counted repeats, simple guards, and non-nested
`parallel` with implicit join-all and 2–64 branches. A branch may contain
multiple ordered steps. Avoid mixing unsupported constructs anywhere in a
campaign model. Validation checks all declared actions. The general Satya
parser is permissive and can omit unmodeled syntax.

The campaign path rejects unsupported waits, ambiguous resource conflicts,
unresolved steps, solver warnings, missing goal occurrences and incomplete
constraint evaluations. It excludes flow payloads, foreign calls, embedded
exec blocks, soft or conditional coverage goals, and arbitrary scheduling.
The separate `gen` and `run` commands retain their existing behavior.
The [feature proof](FEATURE_PROOF_SCOPE.md), [model checks](../examples/pss31/checks/README.md)
and [target runtime limitations](../examples/pss31/README.md) document the
remaining scope. Full PSS compliance, all possible interleavings, external
engine throughput and production DUT coverage remain unverified.

## Independent DMA RTL coverage regression

Run the reference RTL simulation separately from the UVM request-delivery
demonstration. The synthesizable two-lane DUT has two memory banks per lane
and copies 1, 2, 15 or 16 words in either direction.

```bash
cargo build --locked --release
python3 -m pip install "verilator==5.54.0"
VERILATOR=verilator-cli bash tests/campaign/rtl.sh target/dma-rtl-evidence
```

The monitor samples actual DUT start, beat and completion pins, and reads back all
32 words per lane, including untouched words. The independent Python
scoreboard compares those observations with the campaign manifest.
Coverage credit requires both lanes to pass command acceptance, exact first-beat latency, data, address, order, completion, readback and measured skew checks. The denominator is fixed at 24
(4 lengths × 2 directions × 3 launch spacings, measured in simulation cycles),
with 48 verified lane transfers. The negative test removes a case and corrupts
a memory record, requiring two bins to be removed. Replay reruns only those
two case IDs using the same manifest and must recover all 24 bins.

The independent RTL driver opts into distinct nonzero source words in BOTH
banks, with distinct values by case, lane and word. The original zero-filled
reverse bank made a hardwired-zero reverse transfer observationally
indistinguishable from a correct copy. Four supplemental asymmetric cases
exercise opposite directions, unequal lengths, boundary addresses and skew;
they are checked independently and never inflate the 24 campaign bins.
The checker also requires the first beat exactly one cycle after the
pin-observed accepted command, so a common delay across both lanes cannot
hide behind a correct relative skew.

The regression additionally compiles and runs six independently mutated
copies of the DUT: reverse data forced to zero, omitted forward memory
write, lane data aliasing, wrong offset, early completion, and common
first-beat latency. Each mutant must build and execute successfully, emit a
complete command/readback inventory, and fail the independent checker for
a concrete case. A compile error, timeout, malformed trace or missing
output is an infrastructure failure, never a mutation kill. The generated
`mutation.json` records each verdict and concrete case evidence; the CI
artifact includes all mutation build and pin-trace logs. This measures the
reference fixture, not arbitrary DUT mutation coverage or full PSS/UVM
conformance.
The reports preserve the pending IDs and explicit errors.

This is a small synthetic reference DUT, not an AXI DMA implementation or
production UVM integration. The RTL harness consumes the same generated
manifest as the existing UVM example but is plain SystemVerilog, not a UVM
agent. The timing bins measure cycle skew, not physical or emulation timing.
