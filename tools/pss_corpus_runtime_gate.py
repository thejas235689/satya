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
EXPECTED = {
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
    ids = [row["job"].rsplit("/seed-", 1)[0] for row in rows]
    if len(ids) != len(EXPECTED) or set(ids) != EXPECTED:
        print(f"wrong runtime gate selection: expected {sorted(EXPECTED)}, got {ids}", file=sys.stderr)
        return 1
    if any(row["verdict"] != "PASS" for row in rows):
        print("runtime gate reported a result other than PASS", file=sys.stderr)
        return 1
    print(f"External Satya runtime gate: {len(rows)}/{len(EXPECTED)} passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
