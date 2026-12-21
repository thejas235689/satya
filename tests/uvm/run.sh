#!/usr/bin/env bash
# Requires a recent Verilator with class/timing support, a built Satya, and
# the unmodified Accellera UVM reference implementation (tested 2020.3.1).
set -euo pipefail
: "${SATYA_BIN:?Set SATYA_BIN to the built Satya executable}"
: "${UVM_SRC:?Set UVM_SRC to the official UVM src directory}"
case "$SATYA_BIN:$UVM_SRC" in
    /*:/*) ;;
    *) echo "Use absolute SATYA_BIN and UVM_SRC paths" >&2; exit 2 ;;
esac
fixture=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd -- "$work"
"$SATYA_BIN" gen "$fixture/control.pss" --action control --backend uvm -o generated.sv
if ! "${VERILATOR:-verilator}" --binary --timing -j "${JOBS:-2}" \
        --output-groups "${OUTPUT_GROUPS:-12}" \
        -MAKEFLAGS "OPT_FAST=-O0 OPT_SLOW=-O0 OPT_GLOBAL=-O0" \
        --top-module run_tb -Wno-fatal +define+UVM_NO_DPI \
        "+incdir+$UVM_SRC" +incdir+. "$UVM_SRC/uvm_pkg.sv" \
        "$fixture/run_tb.sv" > compile.log 2>&1; then
    cat compile.log >&2
    exit 1
fi
./obj_dir/Vrun_tb | tee simulation.log
grep -q 'SATYA_CONTROL_PASS.*Generated sequence reached v=13' simulation.log
grep -Eq 'UVM_ERROR[[:space:]]*:[[:space:]]*0[[:space:]]*$' simulation.log
grep -Eq 'UVM_FATAL[[:space:]]*:[[:space:]]*0[[:space:]]*$' simulation.log
