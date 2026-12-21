#!/usr/bin/env python3
"""Run Satya natively under the upstream pss-corpus checker."""
import argparse
import json
import os
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["run"])
    parser.add_argument("--root", required=True)
    parser.add_argument("--seed", required=True, type=int)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("sources", nargs="+", type=Path)
    args = parser.parse_args()

    out = args.out
    out.mkdir(parents=True, exist_ok=True)
    binary = os.environ.get("SATYA_BIN", "satya")
    status = "infra_error"
    detail = ""
    seed_honored = False
    cmd = [
        binary, "run", *(str(source.resolve()) for source in args.sources),
        "--action", args.root, "--seed", str(args.seed),
    ]
    with (out / "log.txt").open("wb") as log:
        try:
            result = subprocess.run(cmd, stdout=log, stderr=subprocess.PIPE, timeout=20, check=False)
        except subprocess.TimeoutExpired as exc:
            status = "timeout"
            detail = "Satya exceeded the 20-second per-case limit."
            log.write(exc.stderr or b"")
        except OSError as exc:
            detail = str(exc)
        else:
            log.write(result.stderr)
            seed_honored = True
            if result.returncode == 0:
                status = "ok"
            elif result.returncode > 0:
                error = result.stderr.lstrip().removeprefix(b"error: ")
                if error.startswith(b"runtime unsupported:"):
                    status = "unsupported"
                elif error.startswith(b"runtime solve_fail:"):
                    status = "solve_fail"
                else:
                    status = "runtime_error"
                detail = f"Satya exited {result.returncode}; see the unedited tool output."
            else:
                detail = f"Satya was terminated by signal {-result.returncode}."
    (out / "outcome.json").write_text(json.dumps({
        "schema": "pss-corpus/outcome/1.0",
        "tool": "satya",
        "target": "native",
        "seed_honored": seed_honored,
        "outcome": status,
        "detail": detail,
    }) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
