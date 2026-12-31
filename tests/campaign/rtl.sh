#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")"/../.. && pwd)
work=${1:?provide a new output directory}
mkdir -p "$work"
work=$(cd "$work" && pwd)
"${SATYA_BIN:-$root/target/release/satya}" campaign "$root/examples/campaign/dma.psf" \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges --skew-us -2,0,2 -o "$work/suite"
checker="$root/tests/campaign/rtl_coverage.py"
manifest="$work/suite/manifest.json"
python3 "$checker" "$manifest" --vectors "$work/vectors.txt"
"${VERILATOR:-verilator}" --binary --timing --Mdir "$work/obj" -j "${JOBS:-2}" \
  --top-module dma_rtl_tb -Wno-fatal "$root/tests/campaign/dma_rtl.sv" \
  > "$work/build.log" 2>&1 || { tail -80 "$work/build.log" >&2; exit 1; }
sim="$work/obj/Vdma_rtl_tb"
"$sim" "+vectors=$work/vectors.txt" > "$work/trace.txt"
python3 "$checker" "$manifest" --trace "$work/trace.txt" --report "$work/coverage.json"

# Remove one whole case and corrupt a readback in another case.
python3 - "$work" <<'PY'
from pathlib import Path
import sys
w=Path(sys.argv[1])
out=[]
changed=False
for line in (w/"trace.txt").read_text().splitlines():
    f=line.split()
    if f and f[0] in ("START","BEAT","DONE","MEM") and f[1]=="5":
        continue
    if f and f[0]=="MEM" and f[1]=="11" and not changed:
        f[-1]=str(int(f[-1])+1)
        line=" ".join(f)
        changed=True
    out.append(line)
assert changed
(w/"negative.txt").write_text("\n".join(out)+"\n")
PY
if python3 "$checker" "$manifest" --trace "$work/negative.txt" --report "$work/negative.json"; then
  echo "Monitor checker incorrectly credited missing/corrupted observations" >&2; exit 1
fi
python3 - "$work" <<'PY'
from pathlib import Path
import json,sys
w=Path(sys.argv[1])
r=json.loads((w/"negative.json").read_text())
assert r["pending_case_ids"]==[5,11],r
assert r["observed_cross_bins"]==22 and r["verified_lane_transfers"]==44,r
remaining=[line for line in (w/"negative.txt").read_text().splitlines()
           if line.split()[:1] and line.split()[0] in ("START","BEAT","DONE","MEM")
           and int(line.split()[1]) not in r["pending_case_ids"]]
(w/"replay.txt").write_text("\n".join(remaining)+"\n")
(w/"pending.txt").write_text("\n".join(map(str,r["pending_case_ids"]))+"\n")
PY
while read -r cid; do
  "$sim" "+vectors=$work/vectors.txt" "+case=$cid" >> "$work/replay.txt"
done < "$work/pending.txt"
python3 "$checker" "$manifest" --trace "$work/replay.txt" --report "$work/replay.json"

# Independent asymmetric lane controls; no extra bins are added to the 24-bin campaign.
python3 "$checker" "$manifest" --directed --vectors "$work/directed-vectors.txt"
"$sim" "+vectors=$work/directed-vectors.txt" > "$work/directed-trace.txt"
python3 "$checker" "$manifest" --directed --trace "$work/directed-trace.txt" --report "$work/directed.json"
# Mutate actual DUT source, compile each mutant, run pin observations and require
# a checker rejection. Build/simulator failures are not counted as killed mutants.
python3 "$root/tests/campaign/dma_mutation.py" "$work"
