#!/usr/bin/env python3
"""Check one isolated model per file with the built Satya CLI (Python 3.9+)."""
import argparse
import collections
import csv
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def run(args, log):
    proc = subprocess.run([str(x) for x in args], cwd=HERE, stdin=subprocess.DEVNULL,
                          capture_output=True, text=True, timeout=20)
    log.write_text(proc.stdout + proc.stderr, encoding="utf-8")
    if proc.returncode not in (0, 1) or "panicked at" in proc.stderr:
        raise RuntimeError(f"{args[0]} exited {proc.returncode}: {proc.stderr[:160]}")
    return proc


def required(args, log):
    proc = run(args, log)
    if proc.returncode:
        raise RuntimeError(f"{args[1]} failed: {proc.stderr[:180]}")
    return proc.stdout


def plan_order(steps, plan, issues):
    """Reorder within a parallel set only. Preserve sequence and repeated leaves."""
    ordered, groups = [], set()
    for wave in plan.split():
        names = wave.split("+")
        chunk = steps[len(ordered):len(ordered) + len(names)]
        if sorted(s["action"] for s in chunk) != sorted(names):
            issues.add("action order or count")
            return steps
        if len(names) == 1:
            if chunk[0]["mode"] != "sequential" or chunk[0]["group"] != 0:
                issues.add("expected sequential leaf")
        else:
            group = chunk[0]["group"]
            if (not group or group in groups or
                    any(s["mode"] != "parallel" or s["group"] != group for s in chunk)):
                issues.add("parallel membership")
            groups.add(group)
        for name in names:
            pos = next(i for i, s in enumerate(chunk) if s["action"] == name)
            ordered.append(chunk.pop(pos))
    if len(ordered) != len(steps):
        issues.add("extra actions")
    return ordered


def verify_flow(steps, case, issues):
    slots = set()
    for link in case.get("links", []):
        pool, *ports = link.split()
        objects = set()
        for j, port in enumerate(ports):
            number, field = port.split(".")
            i = int(number)
            records = [] if i >= len(steps) else [
                f for f in steps[i]["flow"] if f["field"] == field]
            if len(records) != 1:
                issues.add("missing port " + port)
                continue
            record = records[0]
            if (record["direction"] != ("input" if j else "output") or
                    record["pool"] != pool or record["object"] is None):
                issues.add("unbound or wrong port " + port)
            objects.add((record["type"], record["pool"], record["object"]))
        if len(objects) != 1:
            issues.add("object identity")
        slots.update(objects)
    if case.get("same_slot") and len(slots) != 1:
        issues.add("state slot reuse")

    for i, kind in enumerate(case.get("claims", [])):
        if i >= len(steps) or len(steps[i]["claims"]) != 1:
            issues.add("missing resource claim")
            continue
        s = steps[i]
        c = s["claims"][0]
        if (c["resource"] != "channel_r" or c["exclusive"] != (kind == "lock")
                or not 0 <= c["instance"] < case["capacity"]):
            issues.add("wrong resource claim")
        for previous in steps[:i]:
            if s["group"] and previous["group"] == s["group"]:
                for other in previous["claims"]:
                    if (other["instance"] == c["instance"]
                            and (other["exclusive"] or c["exclusive"])):
                        issues.add("lock conflict")


def verify(case, data, trace):
    issues = set()
    root = case.get("root", "test")
    steps = data["steps"]
    if data["root_action"] != root or data["generator"] != "satya":
        raise ValueError("incorrect root or generator")
    if "blocked" in case:
        if steps or data["concrete_step_count"] or not any(
                case["blocked"] in w for w in data["warnings"]):
            issues.add("missing rejection of impossible schedule")
        return issues
    if not steps or data["concrete_step_count"] != len(steps) or data["step_count"] != len(steps):
        issues.add("incomplete scenario")
    if data["warnings"]:
        issues.add("scenario warning")
    if "not evaluated:" in trace:
        issues.add("unevaluated constraint")
    if "not satisfied:" in trace:
        issues.add("unsatisfied constraint")
    total = 0
    for step in steps:
        if step["unresolved"]:
            issues.add("unresolved step")
        con = step["constraints"]
        total += con["total"]
        if con["total"] != con["satisfied"]:
            issues.add("unsatisfied constraint")
    if total < case.get("min_constraints", 0):
        issues.add("missing constraint")
    if "alternatives" in case:
        if len(steps) != 1 or steps[0]["action"] not in case["alternatives"]:
            issues.add("selection cardinality or value")
    else:
        steps = plan_order(steps, case.get("plan", root), issues)
    if "paths" in case and [s["component"] for s in steps] != [
            "pss_top." + name for name in case["paths"]]:
        issues.add("component path")
    verify_flow(steps, case, issues)

    def get(key):
        index, dot, rest = key.partition(".")
        if not (dot and index.isdigit()):
            index, rest = "0", key
        if int(index) >= len(steps):
            return None
        s = steps[int(index)]
        return s["strings"].get(rest, s["fields"].get(rest))

    for key, expected in case.get("values", {}).items():
        actual = get(key)
        if type(expected) is not type(actual) or actual != expected:
            issues.add(f"{key} expected {expected!r}, got {actual!r}")
    for key, (lo, hi) in case.get("ranges", {}).items():
        v = get(key)
        if type(v) is not int or not lo <= v <= hi:
            issues.add(f"{key} outside [{lo}..{hi}]")
    for key, legal in case.get("one_of", {}).items():
        if get(key) not in legal:
            issues.add(f"{key} outside {legal!r}")
    for key, stride in case.get("aligned", {}).items():
        if type(get(key)) is not int or get(key) % stride:
            issues.add(f"{key} alignment")
    if "permutation" in case:
        if {get(key) for key in case["permutation"]} != {1, 2, 3}:
            issues.add("expected permutation of 1,2,3")
    if "relation" in case:
        bit, text = map(get, case["relation"])
        if (bit, text) not in [(1, "FOO"), (0, "BAR")]:
            issues.add("missing or incorrect bit/string pair")
    if "trace" in case and not re.search(case["trace"], trace):
        issues.add("missing coverage evidence")
    return issues


def native(satya, path, case, dest):
    # Only these self-contained C targets have explicit execution checks.
    bundle = dest / "c"
    required([satya, "emit", path, "--action", "test", "--seeds", "1", "-o", bundle],
             dest / "emit.log")
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / "scenario"
        required([os.environ.get("CC", "cc"), "-std=c11", bundle / "test_1.c", "-o", exe],
                 dest / "cc.log")
        lines = required([exe], dest / "native.log").splitlines()
    return [line for line in lines if line in case["native"]] == case["native"]


def evaluate(satya, path, case, dest):
    dest.mkdir(parents=True)
    check = run([satya, "check", path], dest / "check.log")
    if check.returncode:
        if path not in check.stderr or "cannot read" in check.stderr:
            raise RuntimeError(check.stderr[:160])
        diagnostic = check.stderr.split(path + ":")[-1].strip()
        if "reject" in case and re.search(case["reject"], diagnostic, re.I):
            return "REJECTED", [], 0, ""
        return "GAP", ["unexpected diagnostic: " + diagnostic], 0, ""
    count = case.get("seeds", 1)
    issues, failing = set(), []
    action = case.get("root", "test")
    for seed in range(1, count + 1):
        opts = [path, "--action", action, "--seed", str(seed)]
        trace = required([satya, "solve", *opts], dest / f"{seed}.trace")
        if "reject" in case:
            return "GAP", ["invalid input accepted"], seed, str(seed)
        raw = required([satya, "gen", *opts, "--backend", "json"], dest / f"{seed}.json")
        findings = verify(case, json.loads(raw), trace)
        if findings:
            failing.append(str(seed))
            issues.update(findings)
    if "native" in case and not native(satya, path, case, dest):
        issues.add("native C output")
        failing = ["1"]
    return "GAP" if issues else "MATCH", sorted(issues), count, ",".join(failing)


def report(rows):
    lines = ["## PSS 3.1 examples", "",
             "| Chapter | Models | Matched | Correctly rejected | Gaps | Errors |",
             "|---|---:|---:|---:|---:|---:|"]
    for ch in sorted({r["case"].split("/")[0] for r in rows}) + ["Total"]:
        subset = [r for r in rows if ch == "Total" or r["case"].startswith(ch + "/")]
        cnt = collections.Counter(r["status"] for r in subset)
        lines.append(f'| {ch} | {len(subset)} | {cnt["MATCH"]} | {cnt["REJECTED"]} | '
                     f'{cnt["GAP"]} | {cnt["ERROR"]} |')
    lines.extend(["", "Gaps remain open even when the regression comparison succeeds.",
                  "Scheduling checks examine generated plans. Only the two marked C models execute native code.",
                  "", "| Model | Section | Observation |", "|---|---|---|"])
    for r in rows:
        if r["issues"]:
            message = " / ".join(r["issues"]).replace("|", "&#124;").replace("\n", " ")
            lines.append(f'| {r["case"]} | {r["section"]} | {message} |')
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--satya", default=os.getenv("SATYA", "satya"))
    parser.add_argument("--out", type=Path, required=True, help="new directory for logs")
    parser.add_argument("--case", help="single filename stem, for example ex08_uart")
    parser.add_argument("--regression", action="store_true",
                        help="compare every observed issue with the reviewed gaps")
    args = parser.parse_args()
    exe = shutil.which(args.satya)
    if not exe:
        parser.error("supply --satya /path/to/satya")
    binary = Path(exe).resolve()
    out = args.out.resolve()
    if out.exists() and (not out.is_dir() or any(out.iterdir())):
        parser.error("choose an empty or new output directory")
    out.mkdir(parents=True, exist_ok=True)
    cases = json.loads((HERE / "cases.json").read_text())
    if not cases or set(cases) != {p.relative_to(HERE).as_posix() for p in HERE.glob("*/*.pss")}:
        parser.error("case inventory differs from cases.json")
    if args.case:
        cases = {k: v for k, v in cases.items() if Path(k).stem == args.case}
        if len(cases) != 1:
            parser.error("no unique case with that stem")
    rows = []
    for path, case in cases.items():
        try:
            state, issues, count, failed = evaluate(binary, path, case, out / path[:-4])
        except (OSError, subprocess.TimeoutExpired, KeyError, TypeError, ValueError, RuntimeError) as exc:
            state, issues, count, failed = "ERROR", [str(exc)], 0, ""
        print(f"{state:8} {path} {' / '.join(issues)}")
        rows.append(dict(case=path, section=case["section"], status=state, issues=issues,
                         solves=count, failing_seeds=failed))
    (out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
    with (out / "results.csv").open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=list(rows[0]))
        writer.writeheader()
        for row in rows:
            writer.writerow(dict(row, issues=" / ".join(row["issues"])))
    summary = report(rows)
    (out / "summary.md").write_text(summary)
    print(summary.split("Gaps remain")[0])
    print(f"Ran {len(rows)} models and {sum(r['solves'] for r in rows)} solve commands")
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as handle:
            handle.write(summary)
    if any(r["status"] == "ERROR" for r in rows):
        return 2
    gaps = {r["case"]: {"issues": r["issues"], "failing_seeds": r["failing_seeds"]}
            for r in rows if r["status"] == "GAP"}
    if args.regression:
        expected = json.loads((HERE / "known_gaps.json").read_text())
        if args.case:
            expected = {k: v for k, v in expected.items() if k in cases}
        changed = [k for k in sorted(set(expected) | set(gaps)) if expected.get(k) != gaps.get(k)]
        for k in changed:
            print(f"Changed: {k} / expected {expected.get(k)} / observed {gaps.get(k)}")
        if not changed:
            print(f"No changes to the {len(gaps)} recorded gaps. These remain open.")
        return int(bool(changed))
    return int(bool(gaps))


if __name__ == "__main__":
    sys.exit(main())
