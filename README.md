# Satya

Satya reads a Portable Test and Stimulus (PSS) model, solves its constraints and
generates tests for C, SystemVerilog/UVM and other targets. It implements a
[documented subset of PSS 3.1](docs/FEATURE_PROOF_SCOPE.md). Full standard
compliance and production DUT coverage remain unverified.

[Run a model](#run-a-model) · [Generate files](#generate-files) ·
[Run a threaded C campaign](#run-a-threaded-c-campaign) ·
[Run the UVM testbench](#run-the-uvm-testbench) ·
[Run regressions](#run-regressions) · [Troubleshooting](#troubleshooting)

## Key features

| Feature | Try it with the DMA example |
| --- | --- |
| [Seeded constraint solving](#run-a-model) | Run `satya solve examples/campaign/dma.psf --action test --seed 7` and check that the two parallel transfers use different channels. |
| [Multi-target generation](#generate-files) | Generate C and UVM sequences from the same model and seed. Use the JSON or text trace to inspect the planned steps. |
| [Threaded C campaigns](#run-a-threaded-c-campaign) | Vary burst length, transfer direction and launch timing across 24 cases with a host driver that checks copied data. |
| [Coverage and replay](#replay-one-case-and-fill-missing-cases) | Compare the campaign manifest with recorded events, identify pending cases and rerun a case by ID. |

## Build and run on Linux

Use Bash, Git and a current stable [Rust toolchain](https://rustup.rs/).
The Rust CLI uses only the standard library. The examples below also use a
C compiler with POSIX threads and Python 3.9 or newer. UVM is optional.

For a fresh checkout, start here. If your checkout already contains
`examples/native_smoke.pss`, start with the build block in the repository root.

```bash
git clone https://github.com/thejas235689/satya.git
cd satya
# Only needed until the new examples reach main.
if [ ! -f examples/native_smoke.pss ]; then
    git switch --track origin/work/portable-stimulus-campaigns
fi
```

Build once and run the built-in demo. Keep the same terminal open for the
following sections. The PATH setting applies only to this shell.

```bash
cargo build --locked --release
export PATH="$PWD/target/release:$PATH"
satya help
satya demo
satya backends
```

## Run a model

```bash
satya parse examples/campaign/dma.psf
satya check examples/campaign/dma.psf
satya solve examples/campaign/dma.psf --action test --seed 7
satya run examples/native_smoke.pss --action test --seed 7
```

| Command | What to look for |
|---|---|
| `parse` | Four actions under the `pss_top` component |
| `check` | Successful parsing and conversion to Satya's internal model |
| `solve` | Four concrete steps, zero warnings and two parallel transfers using different channels |
| `run` | The separate sequential example executes its portable `exec body` and prints `transfer beats=6 bytes=24` with seed 7 |

To run your own model, replace the path and `test` with the root action shown
by `satya parse`. Inputs can be a `.pss` source, a `.psf` project, multiple
PSS sources or a [Satya JSON model](#json-model-schema). For example, these
two sources are the complete two-channel project.

```bash
satya solve examples/campaign/dma_lib.pss examples/campaign/two_channel.pss --action test --seed 7
```

### Optional exact SMT solve

For a single action with explicitly bounded signed integers and Boolean fields,
install local Z3 and run:

```bash
satya solve-smt examples/smt/bounded_packet.pss --action packet
satya solve-smt examples/smt/contradiction.pss  # UNSAT, exit code 2
```

SAT witnesses are independently checked. UNSAT, UNKNOWN, backend errors and
unsupported inputs have distinct outcomes; this is not a general PSS solver or
a scheduled scenario. See [the exact fragment and exit codes](docs/SMT.md).

## Generate files

Each invocation below uses the same model, action and seed. Make a fresh output
directory so a new run cannot reuse old coverage logs.

```bash
OUT="$(mktemp -d "$PWD/target/satya.XXXXXX")"
echo "$OUT"
MODEL=examples/campaign/dma.psf
satya gen "$MODEL" --action test --seed 7 --backend uvm   -o "$OUT/sequences.sv"
satya gen "$MODEL" --action test --seed 7 --backend c     -o "$OUT/scenario.c"
satya gen "$MODEL" --action test --seed 7 --backend json  -o "$OUT/scenario.json"
satya gen "$MODEL" --action test --seed 7 --backend trace -o "$OUT/trace.txt"
satya gen "$MODEL" --action test --seed 7 --backend fw    -o "$OUT/firmware.md"
satya gen "$MODEL" --action test --seed 7 --backend bench -o "$OUT/bench.py"
cc -std=c11 "$OUT/scenario.c" -o "$OUT/scenario"
"$OUT/scenario"
```

The single-scenario C harness prints `Satya: scenario complete (4 steps)`.
It runs steps serially. Use the following campaign for concurrent execution.

## Run a threaded C campaign

This example uses the [DMA action library](examples/campaign/dma_lib.pss)
and a [host driver](examples/campaign/dma_host.c) that copies and checks
data in memory. Run the entire block again to create another independent suite.

```bash
WORK="$(mktemp -d "$PWD/target/dma.XXXXXX")"
D="$WORK/suite"
echo "$D"
satya campaign examples/campaign/dma.psf --action test \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges \
  --skew-us -2,0,2 --seed 1 --tries 4 -o "$D"
cc -std=c11 -Wall -Wextra -Werror -pthread -I"$D" \
  "$D/campaign.c" examples/campaign/dma_host.c -o "$D/run"
"$D/run" > "$D/events.jsonl"
python3 "$D/coverage.py" "$D/manifest.json" "$D/events.jsonl" -o "$D/results"
```

Expect **24/24 cases completed, 0 pending, 0 unfilled** from four burst
lengths, two directions and three launch offsets. Inspect `manifest.json` for
the test plan, `events.jsonl` for timestamps and driver results, and
`results/coverage.json` for completed and pending IDs. On Linux, add
`-DSATYA_PIN_CORES` to the compiler command to pin workers to distinct
logical CPUs when at least two are available.

### Replay one case and fill missing cases

```bash
"$D/run" 7 > "$D/case7.jsonl"
python3 "$D/coverage.py" "$D/manifest.json" "$D/case7.jsonl" \
  --fill "$D/run" --timeout 30 -o "$D/replay"
```

This keeps case 7 and runs the other 23 cases. For a single-channel IP
derivative, reuse the same actions with a different project and omit the skew.

```bash
satya campaign examples/campaign/ip.psf --action test \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges -o "$WORK/ip"
```

The IP project produces eight cases. See the [campaign guide](docs/CAMPAIGNS.md)
for per-channel goals, solver limits, timing and target integration.

## Run the UVM testbench

The [two-channel testbench](tests/campaign/uvm_tb.sv) exercises two sequencers
and drivers. It checks transfer values, launch spacing, overlap and completion.
Use a Linux system with Python 3.12, `venv`, Make and a C++ compiler to
reproduce the CI setup. This block installs Verilator in an isolated directory.

```bash
SIM="$(mktemp -d "$PWD/target/uvm.XXXXXX")"
python3.12 -m venv "$SIM/venv"
"$SIM/venv/bin/python" -m pip install "verilator==5.54.0"
git clone https://github.com/accellera-official/uvm-core.git "$SIM/uvm-core"
git -C "$SIM/uvm-core" checkout --detach 78c06547a2a0a29b3dc9dcafae62b75b2ff61544
UVM_SRC="$SIM/uvm-core/src" VERILATOR="$SIM/venv/bin/verilator-cli" \
  SATYA_BIN="$PWD/target/release/satya" bash tests/campaign/uvm.sh
```

Look for `CAMPAIGN_PASS`, zero UVM errors and fatals, and
`48 UVM transactions match the JSON manifest`. This configuration uses
`UVM_NO_DPI` and disables component-name checks. The example checks stimulus
delivery with a testbench. Connect your own DUT and scoreboard for RTL coverage.

## Run regressions

```bash
cargo test --locked
export SATYA_BIN="$PWD/target/release/satya"
python3 tests/campaign/run.py
sh tests/feature_proof/run_all.sh "$SATYA_BIN"
python3 examples/pss31/checks/run.py --satya "$SATYA_BIN" \
  --out "$(mktemp -d "$PWD/target/pss31.XXXXXX")/evidence"
```

The [feature checks](docs/FEATURE_PROOF_SCOPE.md) require 162 passes. The
[130 model checks](examples/pss31/checks/README.md) expect 117 matches and
13 deliberate rejections. See [upstream checks](docs/CORPUS.md) for the
separate parser and native runtime commands. The [full runtime matrix](docs/RUNTIME_MATRIX.md)
includes failures and unsupported cases outside the 236 selected CI runs.

## Troubleshooting

| Symptom | Action |
|---|---|
| `satya: command not found` | From the repository root run `export PATH="$PWD/target/release:$PATH"` again, or use `./target/release/satya help`. |
| Missing `campaign` command | Check `git branch --show-current` and `command -v satya`. Rebuild the checkout containing `examples/campaign/dma.psf`. Older [release binaries](https://github.com/thejas235689/satya/releases) may lack this command. |
| Output directory already exists | Repeat the `mktemp` step. The campaign generator creates the final suite directory itself. |
| Unfilled goals | Read `unfilled` in the manifest. Check the domain, constraints and occurrence numbers. Increase `--tries` for a wider seed search. |
| `runtime unsupported` | Check the native interpreter's [limits](#limitations). Use `solve` to inspect scheduling or a supported campaign adapter to execute concurrent tests. |

Satya is an independent open-source project. See [NOTICE.md](NOTICE.md)
for attribution and [the design notes](docs/DESIGN.md) for implementation details.

## How it works

Satya parses the input into an abstract syntax tree, lowers it into the
component model, then solves and schedules actions for the selected backend.

| Stage | Module | Responsibility |
|-------|--------|----------------|
| Lexer | `src/lexer.rs` | Tokenise PSS source (comments, literals, operators) |
| Parser | `src/parser.rs` | Recursive-descent parser for the PSS subset → AST |
| AST | `src/ast.rs` | Faithful surface syntax (names, not resolved symbols) |
| Lowering | `src/ir.rs` | Build the semantic model: components, actions, fields, constraints, pools, binds |
| Solver | `src/solver.rs` | Domain-propagation constraint solver with a seeded assignment step |
| Engine | `src/engine.rs` | Walk the activity graph, resolve `do`, solve, record a schedule |
| Backends | `src/backend/` | Emit one of six realizations from the schedule |
| JSON frontend | `src/frontend/json.rs` | Build a model from JSON |

### One model, six realizations

PSS is most valuable as a *single source of truth*: one model, several test
realizations that stay in sync. Satya makes that concrete — every backend
consumes the same solved scenario:

| Backend | Realization | Typical use |
|---------|-------------|-------------|
| `uvm` | UVM/SystemVerilog sequence classes | pre-silicon simulation |
| `c` | self-contained native C harness | host-processor / software-driven tests |
| `fw` | interface map, address map, C header | driver and firmware reference |
| `bench` | Python sequence over a pluggable transport | post-silicon (JTAG/SPI/I2C/UART) |
| `json` | portable scenario description | any other harness |
| `trace` | human-readable execution trace | debugging the model |

The C, firmware and bench backends correspond to the three realizations a
PSS-as-single-source-of-truth flow needs — native mode, UVM mode and firmware
reference mode — plus the pre-/post-silicon bridge.

See [`docs/DESIGN.md`](docs/DESIGN.md) for the detailed design,
[`docs/VERIFICATION.md`](docs/VERIFICATION.md) for the verification report
(checked against the PSS v3.1 standard and the DVCon 2025 workshop examples) and
[`docs/LRM-EXAMPLES.md`](docs/LRM-EXAMPLES.md) for the conformance run over
every code example in the standard itself, and
[`docs/OPENTITAN.md`](docs/OPENTITAN.md) for modelling a real IP (OpenTitan's
UART) with Satya, and [`docs/SEMANTICS.md`](docs/SEMANTICS.md) for what is
implemented per the standard's defined behaviour and what is only approximated,
and [`docs/FEATURES.md`](docs/FEATURES.md) for a per-construct feature matrix
covering all 146 syntax excerpts the standard defines, and
[`docs/FEATURE-AUDIT.md`](docs/FEATURE-AUDIT.md) for the behavioural re-test of
all 146 of them against v0.46.0, and
[`docs/CORPUS.md`](docs/CORPUS.md) for the result of running Satya against the
shared community [PSS corpus](https://github.com/psstools/pss-corpus).
[`CHANGELOG.md`](CHANGELOG.md) records what each release changed.

---

## The PSS subset

Satya parses a substantial, pragmatic subset of PSS v3.1. Constructs it
understands:

* Packages, wildcard imports and selected named imports, including reusable
  coverage declarations and imported monitors
* Explicit enum values and extensions, including component enum names shared
  with unrelated package enums
* Annotation types and uses retained in the Rust model as source metadata
* Sized scalars, arrays and supported packed structures in `sizeof_s`
* `struct` / `resource` / `buffer` / `state` with inheritance, template
  parameters and `extend`
* `component` with sub-component instances, `extend component`
* `action` (including `abstract action`) with inheritance and templates
* members: `rand`, `input`, `output`, `lock`, `share`, plain, `bit[N]`,
  template-typed (`data_buf<>`, `executor_c<T>`)
* inline ranges: `rand int in [1..1024] n;` (and the lenient
  `rand int n in [1..1024];`)
* `constraint` blocks: named, `default`, `forall`, and expression-form
  (`constraint x <= 10;`) — `forall` is parsed but not expanded (audit row 58)
* `activity` blocks: `do`, `do … with { … }`, `do … { }`, `parallel`
  (with `join_none` / `join_branch` / `join_select` / `join_first`),
  `schedule`, `select` (with branch guards), `repeat`, `foreach`,
  `replicate`, `if/else`, `atomic`, `sequence`, nested blocks, and
  single-statement bodies (`repeat (n) do X;`) — the four join forms differ in
  emission order but the joined statement is still tagged with the concurrent
  group's id (row 34), the `sequence` scheduling constraint is not honoured
  (row 62), and `repeat … while` never re-evaluates its condition (row 37)
* `bit[N]` and ranged `bit[msb:lsb]` widths — parsed and sized, but the declared
  width is not enforced on solved values (audit row 9)
* repeat/replicate **index binding**: `repeat (i: 4) do B with { size == i*10; }`
* activity-level `constraint { … }`
* `pool`, `pool [N] T p;`, `bind p *;` — `bind p *;` is parsed and ignored
  (audit row 52)
* `static const`, `compile if (…) { … } else { … }`
* multi-file models and `.psf` project files
* `exec` bodies parsed into statements (assignments, calls, `if`/`else`) and
  translated into the C and UVM backends — only plain `=` and braced block
  bodies take effect; `{ }` blocks, `+=`/`|=`, array-element assignment and
  single-statement `repeat`/`if` bodies are dropped or mis-executed (audit
  rows 89, 91, 94, 97)
* address regions declared in `exec` blocks (`region.addr = …; region.size = …;`)

A bullet above means the syntax is parsed and lowered. It does **not** mean the
construct behaves as the standard requires. The parenthetical row references
in this historical list refer to the earlier audit. Consult the current
[proof scope](docs/FEATURE_PROOF_SCOPE.md) for updated evidence.

Constructs outside the modelled subset are *accepted but skipped*, so a real
`.pss` file still parses and its modelled parts remain usable: raw `exec`
bodies (SystemVerilog), unsupported task and coverage options,
`match` arms outside the exact-value braced form, and `super`. Skipped
constructs are noted in the verification report and the design document.

### Constraints solved

The solver handles the constraints that dominate real models:

| Construct | Example |
|-----------|---------|
| Equality / inequality | `data_buf_out.size == size`, `a != b` |
| Ordering | `size <= 512`, `num_trans >= 1` |
| Membership | `x in [1..1024]`, `mode in {SYS_MEM, LOCAL}` |
| Conjunction | `a == b && c <= 10` |
| Implication | `a == 1 -> b == 2` |
| Boolean negation | `!state.initial` |
| Enum values | explicit constants and implicit increments |
| Arithmetic on one unknown | `x + y == 100`, `y * 2 == z` (single-unknown inversion) |

Arithmetic relations are solved by a repair pass that inverts a single unknown
(`x + y == 100` re-solves one operand); a relation that stays unsatisfiable
within the declared domains is reported in the satisfied/total count rather
than hidden.

The audit qualifies this table: a solved value is not always a *correct* one.
Multi-unknown relations (`a*b <= 20`, `a < b`) are violated on a substantial
fraction of seeds, and membership over a literal list
(`mode in {SYS_MEM, LOCAL}`) is not evaluated at all — the constraint is still
counted satisfied (audit rows 21, 54). The satisfied/total counter reflects the
constraints *seen*, not the constraints *met*.

---

## JSON model schema

```json
{
  "packages": ["demo_pkg"],
  "constants": { "CACHELINE": 64 },
  "enums": { "mem_block_e": ["SYS_MEM", "LOCAL"] },
  "types": {
    "data_buf": {
      "fields": [
        { "name": "size", "kind": "rand", "type": "bit", "bits": 16 },
        { "name": "mem_block", "kind": "rand", "type": "mem_block_e" }
      ],
      "constraints": ["size >= 1"]
    }
  },
  "components": {
    "pss_top": {
      "subcomponents": { "P": "Producer_c" },
      "actions": {
        "test": {
          "activity": [
            { "do": "Producer_c::produce" },
            { "parallel": [ { "do": "consume" }, { "repeat": [ { "do": "consume" } ], "count": 2 } ] }
          ]
        },
        "produce": {
          "fields": [
            { "name": "data_buf_out", "kind": "output", "type": "data_buf" },
            { "name": "size", "kind": "rand", "type": "int", "in": [1, 1024] }
          ],
          "constraints": ["data_buf_out.size == size", "data_buf_out.size <= 512"]
        }
      }
    }
  },
  "top": "pss_top"
}
```

* `kind` is one of `rand`, `plain`, `input`, `output`, `lock`, `share`.
* `type` is a built-in (`int`, `bit`, `bool`), an enum, a type, or a component.
* `bits` sets the width of a `bit` field.
* `in` is an inline `[lo, hi]` range.
* `constraints` is a list of expression strings, parsed by the same expression
  parser used for PSS.

See [`examples/demo.json`](examples/demo.json) for a complete example.

---

## Library use

```rust
use satya::{compile_pss, engine};
use satya::backend::{get, BackendOptions};

let model = compile_pss(MODEL_SRC)?;
let scenario = engine::run_scenario(&model, "test", /* seed */ 1);
let sv = get("uvm").unwrap().emit(&model, &scenario, &BackendOptions::default())?;
println!("{}", sv);
```

---

## Limitations

Satya is a working engine, not a certified PSS implementation, and it does not
replace any commercial tool — see [`NOTICE.md`](NOTICE.md). Known limits:

* **Name resolution is partial.** Use qualified names for cross-package
  references. Some declarations still use a single leaf-name index, including
  covergroup types. Give reusable types distinct names across projects.
* **Annotation handling preserves metadata.** Applications record argument
  expressions and source positions. Complete annotation type checks and
  enforcement of solve and target platform boundaries remain open.
* **No automatic foreign solve bindings.** A direct solve-time call to a
  declared foreign prototype, imported class method, or target-template
  function is reported as unavailable. The affected leaf action has no
  concrete stimulus in the trace or JSON. Portable PSS function bodies still
  execute; target-language template text is retained, not evaluated as PSS.
* **Unknown types are opaque.** A type not defined in the model (typically from
  a methodology package such as `addr_reg_pkg`) is treated as an opaque handle;
  constraints referring to its fields are not solved.
* **Resource arbitration is enforced by serialisation.** When a parallel group
  makes more exclusive `lock` claims than there are instances, the conflicting
  steps are moved out of the group (serialised) and the decision reported; there
  is no queuing or priority.
* **Pools are allocated and consumed**, `foreach` over a pool iterates its
  objects, and a pool's declared count is enforced — an allocation beyond it is
  refused and reported. Concurrent lockers on a multi-instance pool now get
  **distinct** instances (0 and 1 on a 4-instance pool) and do not contend
  (rows 49, 50 — fixed in 0.69.0, verified on 0.75.0).
* **Coverage has a defined scope.** Supported action instances of covergroups
  sample positional and named ports. Use the [campaign guide](docs/CAMPAIGNS.md)
  for the subset that can drive generation. Model samples alone cannot
  establish DUT coverage.
* **Native `exec body` execution is opt-in and partial.** Use
  `satya run model.pss --action pss_top::A --seed 1` to execute supported
  procedural bodies. Ordinary solve and generation do not execute them.
  See the [external runtime gate](docs/CORPUS.md#native-runtime-gate).
  Foreign functions still require an external binding; C and SystemVerilog
  target bodies are not executed by the native interpreter.
* **The native C realization truncates wide values.** Every action field is
  declared `int32_t` (chandles `uint64_t`), so a `float64` field's 64-bit image
  is assigned into an `int32_t` and the generated file warns that the value
  changes — the compiled harness prints `0` where JSON prints
  `4618441417868443648`. Use the JSON or trace backend when the value matters.
* **A component-scope attribute initializer is dropped** — `int t = 1;` at
  component scope reads 0 inside an action's `exec`, while an `exec init_up`
  assignment to the same field, or an action-scope `int t = 1;`, reads 1.
* **`fatal()` does not fail the run.** It stops the rest of its `exec` block and
  records a `FATAL:` message, but the process still exits 0.
* **`match` executes range arms** (`[4..7]` on 5 gives 2, and unbraced arms
  work too — row 98, fixed in 0.69.0), but when several arms match the first is
  taken where 11.4.6.d chooses one at random. `select` index expressions are
  parsed but ignored.

---

## Repository layout

```
satya/
  Cargo.toml
  README.md
  CHANGELOG.md       what each release changed
  NOTICE.md          relationship to commercial tools; trademarks
  docs/DESIGN.md
  src/
    lib.rs           crate root and pipeline entry point
    error.rs         diagnostics
    lexer.rs         tokeniser
    ast.rs           abstract syntax tree
    parser.rs        recursive-descent parser
    ir.rs            semantic model and lowering
    solver.rs        constraint solver
    engine.rs        scenario engine / scheduler
    backend/
      mod.rs         Backend trait, registry, shared rendering
      uvm.rs         UVM/SystemVerilog emitter
      json.rs        portable JSON emitter
      trace.rs       human-readable trace emitter
    frontend/
      mod.rs
      json.rs        JSON model frontend
    bin/satya.rs     command-line interface
  examples/
    demo.pss         example PSS model
    demo.json        the same model in JSON
    pss_mini.rs      single-file library walkthrough
    lrm/             213 code examples extracted from the PSS v3.1 standard
    opentitan/       PSS models of OpenTitan's UART and AES IPs
  tools/
    pss_corpus_check.py   runs Satya against the shared PSS corpus
    lrm_extract.py   extract examples from the LRM PDF text
    lrm_examples.py  run Satya over every extracted example
  tests/
    integration.rs   end-to-end tests
```

See `docs/ROADMAP.md` for what is planned and what each item buys.

## License

Apache License 2.0 — see `LICENSE`.
