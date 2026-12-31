#!/usr/bin/env bash
set -euo pipefail
: "${UVM_SRC:?point UVM_SRC at the official Accellera UVM src directory}"
root=$(cd "$(dirname "$0")"/../.. && pwd)
work=${1:?provide a new output directory}
mkdir -p "$work"
work=$(cd "$work" && pwd)
test ! -e "$work/suite"
"${SATYA_BIN:-$root/target/release/satya}" campaign "$root/examples/campaign/dma.psf" \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges --skew-us -2,0,2 -o "$work/suite"
manifest="$work/suite/manifest.json"
oracle="$root/tests/campaign/uvm_rtl_check.py"
python3 "$oracle" "$manifest" --plan "$work/expected.txt"
"${VERILATOR:-verilator}" --binary --timing --Mdir "$work/obj" -j "${JOBS:-2}" \
  --output-groups "${OUTPUT_GROUPS:-24}" -MAKEFLAGS "OPT_FAST=-O0 OPT_SLOW=-O0 OPT_GLOBAL=-O0" \
  --top-module dma_uvm_rtl_tb -Wno-fatal +define+UVM_NO_DPI "+incdir+$UVM_SRC" \
  "$UVM_SRC/uvm_pkg.sv" "$work/suite/campaign.sv" \
  "$root/tests/campaign/dma_rtl.sv" "$root/tests/campaign/uvm_rtl_tb.sv" \
  > "$work/build.log" 2>&1 || { tail -100 "$work/build.log" >&2; exit 1; }
sim="$work/obj/Vdma_uvm_rtl_tb"
"$sim" "+expected=$work/expected.txt" > "$work/positive.log" 2>&1
grep -q 'DMA_RTL_UVM_PASS.*cases=24 commands=48 busy_rejections=48 beats=408 completions=48 readback_words=1536 overlap_cycles=176 forward_nonzero=204 reverse_nonzero=204' "$work/positive.log"
for severity in UVM_FATAL UVM_ERROR; do
  grep -Eq "$severity[[:space:]]*:[[:space:]]*0[[:space:]]*$" "$work/positive.log"
done
python3 "$oracle" "$manifest" --trace "$work/positive.log" --report "$work/positive.json"
# Same executable, actual corruption/drop/duplicate at the DUT observation
# wires (and wrong command before the DUT); no editing of positive logs.
ulimit -c 0
for fault in command corrupt missing duplicate; do
  set +e
  "$sim" "+expected=$work/expected.txt" "+fault=$fault" > "$work/$fault.log" 2>&1
  status=$?
  set -e
  # Official UVM can finish with raw simulator status 0 after a fatal.
  case "$fault" in
    command) expected_fatal=DMA_SB_COMMAND ;;
    corrupt|duplicate) expected_fatal=DMA_SB_BEAT ;;
    missing) expected_fatal=DMA_SB_DONE ;;
  esac
  grep -q "UVM_FATAL.*\[$expected_fatal\]" "$work/$fault.log"
  grep -Eq 'UVM_FATAL[[:space:]]*:[[:space:]]*1[[:space:]]*$' "$work/$fault.log"
  if grep -q 'DMA_RTL_UVM_PASS' "$work/$fault.log"; then
    echo "fault $fault wrongly produced PASS" >&2; exit 1
  fi
  if python3 "$oracle" "$manifest" --trace "$work/$fault.log" --report "$work/$fault.json"; then
    echo "fault $fault wrongly passed external pin oracle" >&2; exit 1
  fi
  echo "DMA_UVM_NEGATIVE_PASS $fault expected=$expected_fatal raw_status=$status"
done
python3 - "$work/positive.json" <<'PY'
import json,sys
r=json.load(open(sys.argv[1]))
expected={"ok": True, "verified_cases":24, "verified_lane_transfers":48,
          "observed_cross_bins":24, "accepted_commands":48, "blocked_probes":48,
          "observed_beats":408, "observed_completions":48,
          "observed_readback_words":1536, "observed_overlap_cycles":176}
assert all(r[key]==val for key,val in expected.items()),r
print("DMA_UVM_RTL_VERIFIED: 24/24 cases, 48 accepted + busy-rejected commands each, 408 nonzero beats (204 per direction), 1536 words, 24/24 observed bins, 4/4 negative controls")
PY
