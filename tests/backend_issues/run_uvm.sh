#!/usr/bin/env bash
set -euo pipefail
: "${SATYA_BIN:?Set absolute SATYA_BIN}"
: "${UVM_SRC:?Set absolute official UVM src directory}"
fixture=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd -- "$work"
"$SATYA_BIN" gen "$fixture/dma.pss" --action transfer_test_a --backend uvm -o generated.sv
# Repeated independent processes catch the old randomized HashMap inheritance order bug.
for i in $(seq 1 20); do
    "$SATYA_BIN" gen "$fixture/dma.pss" --action transfer_test_a --backend uvm -o repeat.sv
    cmp generated.sv repeat.sv
done
if ! "${VERILATOR:-verilator}" --binary --timing -j "${JOBS:-2}" \
        --output-groups "${OUTPUT_GROUPS:-12}" \
        -MAKEFLAGS "OPT_FAST=-O0 OPT_SLOW=-O0 OPT_GLOBAL=-O0" \
        --top-module run_tb -Wno-fatal +define+UVM_NO_DPI \
        "+incdir+$UVM_SRC" +incdir+. "$UVM_SRC/uvm_pkg.sv" "$fixture/run_tb.sv" > compile.log 2>&1; then
    cat compile.log >&2
    exit 1
fi
./obj_dir/Vrun_tb | tee simulation.log
grep -q 'SATYA_TYPES_PASS.*Package, inheritance, three directions and procedural body checked' simulation.log
grep -Eq 'UVM_ERROR[[:space:]]*:[[:space:]]*0[[:space:]]*$' simulation.log
grep -Eq 'UVM_FATAL[[:space:]]*:[[:space:]]*0[[:space:]]*$' simulation.log
ulimit -c 0
set +e
./obj_dir/Vrun_tb +WRONG_EXPECTATION > negative.log 2>&1
status=$?
set -e
# The reference UVM implementation can call $finish on UVM_FATAL, which
# some simulators report as exit 0. Check the actual UVM verdict, not just
# a raw process code; never accept a run with both a pass and fatal marker.
grep -q 'SATYA_TYPES_MISMATCH' negative.log
grep -Eq 'UVM_FATAL[[:space:]]*:[[:space:]]*1[[:space:]]*$' negative.log
if grep -q 'SATYA_TYPES_PASS' negative.log; then
    echo "negative test unexpectedly reported PASS" >&2
    exit 1
fi
printf 'SATYA_UVM_TYPES_PASS: 20 deterministic generations; positive real runtime passed; negative UVM_FATAL=1 (raw simulator exit %s)\n' "$status"
