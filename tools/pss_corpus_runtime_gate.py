#!/usr/bin/env python3
"""Run a pinned, explicit subset with the upstream checker and require every result."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys


# These are external instrumented PSS models, not Satya-authored expectations.
# This subset must not be mistaken for the full L0 tier.
SINGLE_SEED = {
    "L0.act.single.001",
    "L0.bool.n.001",
    "L0.dec.int32.001",
    "L0.dec.int64.001",
    "L0.hex.001",
    "L0.multi.001",
    "L0.nopad.001",
    "L0.percent.001",
    "L0.str.s.001",
    "L0.udec.001",
    "proc.assign.basic.001",
    "proc.expr.arith.001",
    "proc.expr.logic.001",
    "proc.field.rw.001",
    "proc.if.else.001",
    "proc.if.elseif.001",
    "proc.if.unbraced.001",
    "proc.repeat.count.001",
    "proc.repeat.zero.001",
    "proc.repeat_while.001",
}


# Each direct-handle model must run every seed declared upstream, including
# assignments near the edge of the domain. Check exact membership below.
EXPECTED = {model: 1 for model in SINGLE_SEED}
EXPECTED.update({
    "act.constraint.001": 128,
    "act.lookahead.001": 32,
    "act.solve.order.001": 8,
    "act.solve.reset.001": 16,
    "act.traverse.bodiless.001": 16,
    "act.with.order.001": 16,
})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=Path, help="path to the pinned corpus checkout")
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path, help="directory for native logs and reports")
    args = parser.parse_args()
    adapter = Path(__file__).with_name("pss_corpus_runtime_adapter.py").resolve()
    result = subprocess.run([
        "pss-corpus", "--root", str(args.corpus.resolve() / "compliance"), "run",
        "--adapter", shlex.join([sys.executable, str(adapter)]),
        "--out", str(args.output.resolve()), "--verbose", *sorted(EXPECTED),
    ], env={**os.environ, "SATYA_BIN": str(args.binary.resolve())}, check=False)

    # Upstream treats zero matched cases as success. Require exact membership
    # and one successful execution of each case, not just a zero exit code.
    if result.returncode:
        return result.returncode
    report = json.loads((args.output / "report" / "report.json").read_text(encoding="utf-8"))
    rows = report["results"]
    ids = [row["job"] for row in rows]
    expected = {f"{model}/seed-{seed}" for model, count in EXPECTED.items()
                for seed in range(1, count + 1)}
    if len(ids) != len(expected) or set(ids) != expected:
        print(f"wrong selection: missing {sorted(expected - set(ids))}, "
              f"unexpected {sorted(set(ids) - expected)}, "
              f"duplicates {len(ids) - len(set(ids))}", file=sys.stderr)
        return 1
    if any(row["verdict"] != "PASS" for row in rows):
        print("runtime gate reported a result other than PASS", file=sys.stderr)
        return 1
    print(f"External Satya runtime gate: {len(rows)}/{len(expected)} passed across {len(EXPECTED)} models")
    return 0


if __name__ == "__main__":
    sys.exit(main())
