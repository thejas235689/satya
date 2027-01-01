# Generated Satya UVM sequences connected to the DMA reference RTL

Satya's generated `satya_campaign_seq` is now exercised directly against
two instances of the existing `dma_lane` reference RTL in
`tests/campaign/uvm_rtl_tb.sv`. This is a distinct end-to-end test, not
a replacement for the original abstract-driver UVM campaign or
independent vector-driven RTL campaign.

## How it works

1. `satya campaign examples/campaign/dma.psf` generates the original
   portable 24-case cross of transfer lengths 1, 2, 15 and 16, two
   directions, and relative skew -2, 0 and +2 microseconds.
2. Generated request items start real lane-specific UVM sequencers/drivers.
   The driver converts each item's solved length, direction, offset and
   lane lock into actual `start`, `direction`, `count`, and `offset`
   pins. It waits for actual DUT completion before item_done.
3. A separate UVM monitor samples command acceptance at the rising edge
   before nonblocking updates and samples registered beat/data/address and
   completion pins after updates settle. It uses an analysis port; it never
   receives a sequence item or expected plan.
4. An independent UVM scoreboard consumes monitor observations and compares
   them against a manifest-derived expectation file. That file is never
   routed to the driver. It checks exactly one accepted command per lane,
   one intentionally blocked conflicting start while busy, every ordered
   beat value/address/direction, exact completion timing, both memory banks
   including untouched words, actual command skew and overlapping busy
   intervals. The 1 us clock period maps generated 2 us skew to two actual
   cycles. Busy overlap is calculated from actual DUT behavior, not presumed
   for all skewed cases.
5. A separate Python checker reads only the manifest and emitted pin records
   to verify the same expected values independently and credit the 24
   observed cross bins. A generated request or model-sampled bin alone never
   earns DUT coverage credit.

## Independent negative controls

The same compiled simulator is rerun with four fault modes, exercising real
interface wiring (no post-processing changes to the positive log).

- Wrong valid command direction driven before the DUT accepts the request.
- Corrupt one observed DUT beat's data through the test-only output-wire mux.
- Suppress a DUT beat-valid observation through the test-only output-wire mux.
- Extend beat-valid after completion to inject a duplicate observation.

Each must produce the corresponding scoreboard UVM_FATAL, no positive
marker, and fail the independent external pin oracle. The reference UVM
implementation can finish on UVM_FATAL with raw process exit zero, so the
regression requires the actual semantic verdict instead of trusting exit
status alone. The busy probe uses a deliberately conflicting command; a DUT
that incorrectly restarts or alters the active command is detected by the
ordered beat, completion and full readback checks.

## Run

With Rust, a compatible Verilator and the unmodified official Accellera
UVM source available:

```sh
cargo build --release --locked
UVM_SRC=/absolute/path/to/uvm-core/src VERILATOR=verilator \
    bash tests/campaign/uvm_rtl.sh target/dma-uvm-rtl-evidence
```

The CI gate uses Verilator 5.054 (wheel 5.54.0) and pinned official Accellera
UVM 2020.3.1, DPI disabled. The script requires 24/24 cases, 48 accepted
commands, 48 rejected busy-cycle probes, 408 beats, 48 completions, 1536
individual bank-word checks, 176 overlapping busy cycles, all 24 independently
observed cross bins, 204 nonzero beats per direction and all four negative controls rejected. The results and
build log are saved under the supplied output directory.

## Scope and limits

This is a small two-lane reference DMA with command-busy backpressure.
There is no beat-ready input or AXI protocol in this DUT; the test does not
claim AXI, beat-level ready/valid stalls, arbitration fairness, outstanding
multiple requests per lane, or production DUT signoff. The integrated UVM fixture enables the reference DUT's opt-in NONZERO_B
parameter so both directions carry independently address-, lane- and case-
distinct nonzero source data. The oracle checks 204 nonzero forward and 204
nonzero reverse beats in addition to unchanged full-bank readback coverage. The
test-only boundary mux mutations are distinct from internal DUT mutation
testing. No full PSS 3.1 or universal UVM compatibility claim is made.
