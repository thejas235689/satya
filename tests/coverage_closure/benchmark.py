#!/usr/bin/env python3
"""Closed-loop target coverage on actual RTL pin observations, with Satya solving."""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
MODEL = HERE / "alu.pss"
RTL = HERE / "alu.sv"
# Output bins (not PSS coverage labels). Each operation has one of these
# mutually exclusive classes according to the response value and flag.
CLASSES = ("zero", "edge", "flag", "ordinary")
GOALS = tuple(f"{operation}:{bucket}" for operation in ("add", "sub") for bucket in CLASSES)
MUTANTS = {"drop": (1, "sub:edge"), "corrupt": (2, "add:edge")}

# Inverse stimulus constraints for each semantic goal. They are not sampled
# or credited directly; only actual pin evidence and independent checking is.
INVERSE = {
    "add:zero": "op == 0 && (a + b == 0 || a + b == 256)",
    "add:edge": "op == 0 && a + b == 255",
    "add:flag": "op == 0 && a + b > 256",
    "add:ordinary": "op == 0 && a + b > 0 && a + b < 255",
    "sub:zero": "op == 1 && a == b",
    "sub:edge": "op == 1 && (a - b == 255 || b - a == 1)",
    "sub:flag": "op == 1 && b - a > 1",
    "sub:ordinary": "op == 1 && a > b && a - b < 255",
}


@dataclass(frozen=True)
class Vector:
    op: int
    a: int
    b: int

    @classmethod
    def from_fields(cls, fields):
        if set(fields) != {"op", "a", "b"} or any(type(v) is not int for v in fields.values()):
            raise ValueError("solver must return exactly three integer fields")
        vector = cls(**fields)
        if not (0 <= vector.op <= 1 and 0 <= vector.a <= 255 and 0 <= vector.b <= 255):
            raise ValueError("solver returned an out-of-domain field")
        return vector

    def to_dict(self):
        return {"op": self.op, "a": self.a, "b": self.b}


def classify(op, result, flag):
    """Classify actual observed output bits; precedence makes bins disjoint."""
    category = "zero" if result == 0 else "edge" if result == 255 else "flag" if flag else "ordinary"
    return ("sub" if op else "add") + ":" + category


def evaluate(vector, lines):
    """Independent arithmetic and handshake scoreboard. No goal or PSS data."""
    req, resp = [], []
    for line in lines:
        words = line.split()
        if not words or words[0] not in ("REQ", "RESP"):
            continue
        try:
            fields = [int(x) for x in words[1:]]
            if words[0] == "REQ" and len(fields) == 4:
                req.append(fields)
            elif words[0] == "RESP" and len(fields) == 3:
                resp.append(fields)
            else:
                raise ValueError("invalid record length")
        except ValueError:
            return {"ok": False, "error": "malformed pin trace", "bin": None}
    if len(req) != 1 or req[0][1:] != [vector.op, vector.a, vector.b]:
        return {"ok": False, "error": "missing, duplicated or incorrect accepted request", "bin": None}
    if len(resp) != 1:
        return {"ok": False, "error": "missing or duplicated DUT response", "bin": None}
    cycle, value, flag = resp[0]
    if (not 0 <= value <= 255 or flag not in (0, 1)
            or req[0][0] < 1 or cycle != req[0][0] + 1):
        return {"ok": False, "error": "invalid response payload or latency", "bin": None}
    # Independent oracle computes using host integers, not the RTL implementation.
    arithmetic = vector.a - vector.b if vector.op else vector.a + vector.b
    expected = (arithmetic % 256, int(arithmetic < 0 if vector.op else arithmetic > 255))
    if (value, flag) != expected:
        return {"ok": False, "error": "DUT response differs from independent arithmetic oracle",
                "observed": [value, flag], "expected": list(expected), "bin": None}
    return {"ok": True, "error": None, "observed": [value, flag],
            "bin": classify(req[0][1], value, flag)}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def command(argv, cwd, stdout, timeout):
    """Preserve full subprocess output and exact status plus wall-clock seconds."""
    start = time.perf_counter()
    stderr = stdout.with_suffix(stdout.suffix + ".stderr")
    with stdout.open("w", encoding="utf-8") as out, stderr.open("w", encoding="utf-8") as err:
        try:
            proc = subprocess.run([str(x) for x in argv], cwd=cwd, stdout=out, stderr=err,
                                  timeout=timeout, check=False)
            rc, failure = proc.returncode, None
        except subprocess.TimeoutExpired:
            rc, failure = None, "timeout"
        except OSError as exc:
            rc, failure = None, str(exc)
    return {"argv": [str(x) for x in argv], "returncode": rc,
            "process_error": failure, "seconds": round(time.perf_counter()-start, 6),
            "stdout_sha256": sha(stdout), "stderr_sha256": sha(stderr)}


def require_success(record, stage):
    if record["returncode"] != 0:
        raise RuntimeError(f"{stage} failed (exit={record['returncode']}, {record['process_error']}); inspect artifacts")


def parse_random(path):
    scenario = json.loads(path.read_text())
    steps = scenario["steps"]
    if (len(steps) != 1 or steps[0]["action"].split("::")[-1] != "txn"
            or steps[0]["unresolved"] or steps[0]["constraints"]["satisfied"] != steps[0]["constraints"]["total"]
            or steps[0]["unevaluated_constraints"] or steps[0]["unsatisfied_constraints"]
            or scenario.get("warnings")):
        raise ValueError("random Satya scenario is unresolved or malformed")
    return Vector.from_fields(steps[0]["fields"])


def parse_smt(path):
    rows = path.read_text().splitlines()
    if len(rows) != 4 or rows[0] != "SAT":
        raise ValueError("expected exact Satya SMT SAT witness")
    fields = {}
    for row in rows[1:]:
        if not re.fullmatch(r"(op|a|b)=-?\d+", row):
            raise ValueError("invalid SMT field record")
        key, value = row.split("=")
        if key in fields:
            raise ValueError("duplicate SMT field")
        fields[key] = int(value)
    return Vector.from_fields(fields)


def generate(args, folder, seed, goal, previous):
    """Run actual Satya CLI. Directed constraint generated only after a miss."""
    folder.mkdir()
    source = folder / "model.pss"
    base = MODEL.read_text()
    if goal is None:
        source.write_text(base)
        record = command([args.satya, "gen", source, "--action", "txn", "--backend", "json",
                          "--seed", seed, "--strict"], folder, folder / "solver.txt", args.timeout)
        require_success(record, "random Satya solve")
        vector = parse_random(folder / "solver.txt")
    else:
        constraint = f"constraint {{ {INVERSE[goal]}; }}"
        # If a target previously failed to yield a valid observed response,
        # block each failed witness; retry an alternate actual solver solution.
        for prev in previous:
            constraint += f"\n        constraint !(op == {prev.op} && a == {prev.a} && b == {prev.b});"
        source.write_text(base.replace("// TARGET_CONSTRAINTS", constraint))
        record = command([args.satya, "solve-smt", source, "--action", "txn",
                          "--z3", args.z3, "--timeout-ms", 5000],
                         folder, folder / "solver.txt", args.timeout)
        # A rare bin may have exactly one witness. No witness is not coverage.
        if record["returncode"] == 2 and (folder / "solver.txt").read_text().strip() == "UNSAT":
            vector = None
        else:
            require_success(record, "directed Satya exact solve")
            vector = parse_smt(folder / "solver.txt")
    return vector, record


def attempt(args, simulator, folder, seed, goal=None, previous=()):
    vector, solver = generate(args, folder, seed, goal, previous)
    row = {"seed": seed if goal is None else None, "goal": goal,
           "solver": solver, "model_sha256": sha(folder / "model.pss"), "vector": None}
    if vector is None:
        row["verdict"] = {"ok": False, "error": "UNSAT after excluding previous witnesses", "bin": None}
    else:
        row["vector"] = vector.to_dict()
        record = command([simulator, f"+op={vector.op}", f"+a={vector.a}", f"+b={vector.b}"],
                         folder, folder / "trace.txt", args.timeout)
        row["simulation"] = record
        if record["returncode"] == 0:
            row["verdict"] = evaluate(vector, (folder / "trace.txt").read_text().splitlines())
        else:
            row["verdict"] = {"ok": False, "error": "simulator exit/timeout", "bin": None}
    row["target_hit"] = None if goal is None else (
        row["verdict"]["ok"] and row["verdict"]["bin"] == goal)
    save(folder / "attempt.json", row)
    return row


def metrics(rows):
    counts = Counter(row["verdict"]["bin"] for row in rows if row["verdict"]["ok"])
    if set(counts) - set(GOALS):
        raise AssertionError("unexpected observed goal")
    return {"covered": len(counts), "required": len(GOALS), "hits": dict(sorted(counts.items())),
            "missing": [goal for goal in GOALS if not counts[goal]],
            "attempts": len(rows), "verified": sum(row["verdict"]["ok"] for row in rows),
            "failed": sum(not row["verdict"]["ok"] for row in rows),
            "goal_mismatches": sum(row["goal"] is not None and row["verdict"]["ok"]
                                   and not row["target_hit"] for row in rows),
            "rtl_runs": sum("simulation" in row for row in rows),
            "solver_seconds": round(sum(row["solver"]["seconds"] for row in rows), 6),
            "simulation_seconds": round(sum(row.get("simulation", {}).get("seconds", 0) for row in rows), 6)}


def close(args, simulator, directory, seed, compare):
    """Execute seeded baseline, derive misses, target one at a time, resample."""
    directory.mkdir()
    baseline = [attempt(args, simulator, directory / f"baseline-{i:02d}", seed+i)
                for i in range(args.baseline)]
    directed = []
    previous = {goal: [] for goal in GOALS}
    for round_number in range(args.rounds):
        initial = metrics(baseline + directed)
        if not initial["missing"]:
            break
        for goal in initial["missing"]:
            if goal not in metrics(baseline + directed)["missing"]:
                continue
            index = len(directed)
            row = attempt(args, simulator, directory / f"directed-{index:02d}", None,
                          goal, previous[goal])
            # Do not credit merely solving or targeting the intended bin.
            # A correct but differently classified output can only contribute
            # its actual bin, which is then used for the next decision.
            directed.append(row)
            if row["vector"] is not None:
                previous[goal].append(Vector.from_fields(row["vector"]))
    equal_budget = []
    if compare:
        equal_budget = [attempt(args, simulator, directory / f"random-extra-{i:02d}",
                                seed+args.baseline+i) for i in range(len(directed))]
    result = {"seed": seed, "baseline": metrics(baseline), "directed_only": metrics(directed),
              "closed_loop": metrics(baseline + directed),
              "random_equal_budget": metrics(baseline + equal_budget) if compare else None,
              "directed_goals": [row["goal"] for row in directed],
              "failed_attempts": [{"goal": row["goal"], "vector": row["vector"], "verdict": row["verdict"]}
                                  for row in baseline + directed if not row["verdict"]["ok"]]}
    save(directory / "summary.json", result)
    return result


def compile_target(args, output, name, mutation):
    folder = output / f"build-{name}"
    folder.mkdir()
    record = command([args.verilator, "--binary", "--timing", "--top-module", "closure_tb",
                      "--Mdir", folder / "obj", "-j", "2", f"-GMUTATION={mutation}", RTL],
                     folder, folder / "build.txt", 180)
    save(folder / "build.json", record)
    require_success(record, f"Verilator {name} build")
    simulator = folder / "obj/Vclosure_tb"
    return simulator, {"sha256": sha(simulator), "seconds": record["seconds"]}


def tool_path(value):
    executable = shutil.which(value)
    if not executable:
        raise ValueError(f"required executable missing: {value}")
    return Path(executable).resolve()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="new output/evidence directory")
    parser.add_argument("--satya", default=str(ROOT / "target/release/satya"))
    parser.add_argument("--verilator", default="verilator")
    parser.add_argument("--z3", default="z3")
    parser.add_argument("--seeds", default="1,100,1000")
    parser.add_argument("--baseline", type=int, default=6)
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--timeout", type=int, default=15)
    parser.add_argument("--variant", choices=("suite", "healthy", "drop", "corrupt"), default="suite",
                        help="suite requires positive closure AND both expected mutation failures")
    args = parser.parse_args(argv)
    try:
        seeds = list(map(int, args.seeds.split(",")))
        if (not 1 <= len(seeds) <= 8 or len(set(seeds)) != len(seeds)
                or not all(0 <= s <= 2**64-100 for s in seeds)
                or not 1 <= args.baseline <= 16 or not 1 <= args.rounds <= 3
                or not 1 <= args.timeout <= 60):
            raise ValueError("seed or bounded benchmark options out of range")
        for item in ("satya", "verilator", "z3"):
            setattr(args, item, tool_path(getattr(args, item)))
        output = args.out.resolve()
        output.mkdir(parents=True, exist_ok=False)
        report = {"schema": "satya-rtl-observed-closure-1", "goal_bins": list(GOALS),
                  "minimum_observed_hits": 1, "seeds": seeds, "baseline_attempts": args.baseline,
                  "max_rounds": args.rounds,
                  "identity": { "satya_sha256": sha(args.satya), "pss_sha256": sha(MODEL),
                                "rtl_sha256": sha(RTL), "checker_sha256": sha(Path(__file__))},
                  "tools": {}, "builds": {}, "healthy": [], "mutants": {}}
        for key, exe, flag in (("verilator", args.verilator, "--version"), ("z3", args.z3, "--version")):
            value = command([exe, flag], output, output / f"{key}.version.txt", args.timeout)
            require_success(value, key)
            report["tools"][key] = (output / f"{key}.version.txt").read_text().strip()
        variants = ("healthy", "drop", "corrupt") if args.variant == "suite" else (args.variant,)
        healthy_ok = True
        mutant_controls = True
        for name in variants:
            simulator, build = compile_target(args, output, name, 0 if name == "healthy" else MUTANTS[name][0])
            report["builds"][name] = build
            if name == "healthy":
                for seed in seeds:
                    result = close(args, simulator, output / f"healthy-{seed}", seed, True)
                    report["healthy"].append(result)
                    final = result["closed_loop"]
                    healthy_ok &= final["missing"] == [] and final["failed"] == 0 and final["goal_mismatches"] == 0
                    print(f"seed {seed}: observed {result['baseline']['covered']}/8 -> "
                          f"{final['covered']}/8, {result['directed_only']['attempts']} directed attempts; "
                          f"equal-budget random {result['random_equal_budget']['covered']}/8", flush=True)
            else:
                result = close(args, simulator, output / name, seeds[0], False)
                target = MUTANTS[name][1]
                final = result["closed_loop"]
                exact_rejection = any(row["goal"] == target and
                                     ("missing or duplicated DUT response" in row["verdict"]["error"] if name == "drop"
                                      else "differs from independent arithmetic oracle" in row["verdict"]["error"])
                                     for row in result["failed_attempts"])
                result["expected_missing"] = target
                result["detected"] = (final["missing"] == [target] and exact_rejection
                                      and final["goal_mismatches"] == 0)
                report["mutants"][name] = result
                mutant_controls &= result["detected"]
                print(f"{name}: observed {final['covered']}/8, missing {final['missing']}, detected={result['detected']}", flush=True)
        report["healthy_closure_pass"] = healthy_ok if "healthy" in variants else None
        report["mutation_controls_pass"] = mutant_controls if args.variant != "healthy" else None
        # Standalone mutated runs fail regardless of whether expected defect was
        # detected. Suite success means positive closure and mutation sensitivity.
        report["ok"] = healthy_ok and mutant_controls if args.variant == "suite" else (
            healthy_ok if args.variant == "healthy" else False)
        save(output / "report.json", report)
        return 0 if report["ok"] else 1
    except (OSError, ValueError, RuntimeError, KeyError, AssertionError) as exc:
        print(f"coverage benchmark refused: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
