#!/usr/bin/env bash
set -euo pipefail
: "${UVM_SRC:?point UVM_SRC at the Accellera UVM src directory}"
root=$(cd "$(dirname "$0")"/../.. && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
"${SATYA_BIN:-$root/target/release/satya}" campaign "$root/examples/campaign/dma.psf" \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges --skew-us -2,0,2 -o "$work/suite"
"${VERILATOR:-verilator}" --binary --timing --Mdir "$work/obj" -j "${JOBS:-2}" \
  --output-groups "${OUTPUT_GROUPS:-24}" -MAKEFLAGS "OPT_FAST=-O0 OPT_SLOW=-O0 OPT_GLOBAL=-O0" \
  --top-module campaign_tb -Wno-fatal +define+UVM_NO_DPI "+incdir+$UVM_SRC" \
  "$UVM_SRC/uvm_pkg.sv" "$work/suite/campaign.sv" "$root/tests/campaign/uvm_tb.sv" \
  > "$work/build.log" 2>&1 || { tail -100 "$work/build.log" >&2; exit 1; }
"$work/obj/Vcampaign_tb" | tee "$work/uvm.log"
grep -q 'CAMPAIGN_PASS.*24 DMA cases checked' "$work/uvm.log"
for severity in UVM_FATAL UVM_ERROR; do
  grep -Eq "$severity[[:space:]]*:[[:space:]]*0[[:space:]]*$" "$work/uvm.log"
done
python3 - "$work/suite/manifest.json" "$work/uvm.log" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    cases = json.load(f)["cases"]
expected = {(case["id"], st["index"]): st["fields"]
            for case in cases for st in case["scenario"]["steps"] if st["action"] == "move_dma"}
with open(sys.argv[2]) as f:
    for line in f:
        if line.startswith("DMA_OBS "):
            case, step, beats, write_en, offset = map(int, line.split()[1:])
            if expected.pop((case, step), None) != dict(beats=beats, write_en=write_en, offset_words=offset):
                sys.exit(f"Duplicate or incorrect transaction in case {case}, step {step}")
if expected:
    sys.exit(f"Missing {len(expected)} transactions")
print("48 UVM transactions match the JSON manifest")
PY
