#!/usr/bin/env python3
"""Fill explicit Satya model-sample goals with a bounded number of checked native cases."""
import argparse
import hashlib
import json
import math
from pathlib import Path
import shutil
import subprocess
import sys

from campaign_coverage import read_traces, validate

GOALS_SCHEMA = "satya-model-goals-1"
REPORT_SCHEMA = "satya-model-goal-fill-1"
VALIDATOR = Path(__file__).with_name("campaign_coverage.py")


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024*1024), b""):
            h.update(chunk)
    return h.hexdigest()


def write(path, obj):
    with path.open("x", encoding="utf-8") as stream:
        json.dump(obj, stream, indent=2, sort_keys=True)
        stream.write("\n")


def load_json(path):
    raw = path.read_bytes()
    return json.loads(raw), hashlib.sha256(raw).hexdigest()


def manifest_data(path):
    manifest, identity = load_json(path)
    require(manifest.get("schema") == "satya-campaign-1", "wrong campaign schema")
    rows, unfilled = manifest["cases"], manifest["unfilled"]
    require(isinstance(rows, list) and isinstance(unfilled, list), "invalid campaign lists")
    require(0 < len(rows) <= 4096, "need 1–4096 generated cases")
    cases = {}
    for row in rows:
        key = row["id"]
        require(type(key) is int and key >= 0 and key not in cases, "invalid or duplicate case ID")
        samples = row["model_samples"]
        require(isinstance(samples, dict), "invalid model samples")
        for point, values in samples.items():
            require(isinstance(point, str) and isinstance(values, dict), "invalid sample point")
            require(all(isinstance(bin_name, str) and type(hits) is int and hits >= 0
                        for bin_name, hits in values.items()), "invalid sample count")
        cases[key] = row
    require(type(manifest["planned"]) is int and type(manifest["requested"]) is int
            and manifest["planned"] == len(cases)
            and manifest["requested"] == len(cases) + len(unfilled), "inconsistent campaign counts")
    return manifest, cases, identity


def parse_goals(path):
    obj, identity = load_json(path)
    require(obj.get("schema") == GOALS_SCHEMA, "wrong goal file schema")
    rows = obj["goals"]
    require(isinstance(rows, list) and 1 <= len(rows) <= 4096, "need 1–4096 explicit bin goals")
    goals = {}
    for row in rows:
        point, bin_name, hits = row["point"], row["bin"], row["min_hits"]
        require(isinstance(point, str) and bool(point) and isinstance(bin_name, str)
                and bool(bin_name) and type(hits) is int and hits > 0, "invalid bin goal")
        key = point, bin_name
        require(key not in goals, f"duplicate bin goal: {point} / {bin_name}")
        goals[key] = hits
    return goals, identity


def sample_contributions(case, goals):
    return {(point, bin_name): hits
            for point, values in case["model_samples"].items()
            for bin_name, hits in values.items()
            if hits > 0 and (point, bin_name) in goals}


def make_goals(args):
    _, cases, _ = manifest_data(args.manifest)
    require(args.min_hits > 0, "minimum hits must be positive")
    require(len(set(args.point)) == len(args.point), "duplicate goal point")
    rows = []
    for point in sorted(args.point):
        values = sorted({bin_name for case in cases.values()
                         for bin_name, hits in case["model_samples"].get(point, {}).items()
                         if hits > 0})
        require(values, f"no positive model samples for point {point!r}")
        rows.extend({"point": point, "bin": value, "min_hits": args.min_hits}
                    for value in values)
    require(len(rows) <= 4096, "too many bin goals")
    write(args.out, {"schema": GOALS_SCHEMA, "goals": rows})
    print(f"{len(rows)} goals derived from generated model-sample witnesses (not all declared bins)")
    return 0


def verify_case(case, path, status, returncode):
    if status == "timeout":
        return "timeout"
    if status == "launch_error":
        return "launch error"
    if returncode != 0:
        return f"exit {returncode}"
    try:
        with path.open(encoding="utf-8") as stream:
            traces = read_traces(stream, {case["id"]: case})
        if set(traces) != {case["id"]}:
            return "missing case trace"
        return validate(case, traces[case["id"]])
    except (ValueError, KeyError, TypeError, AttributeError) as error:
        return f"invalid trace: {error}"


def paths(directory, case_id):
    return directory / f"case_{case_id}.jsonl", directory / f"case_{case_id}.stderr"


def identity_for(manifest_hash, executable, goal_hash, target):
    require(isinstance(target, str) and bool(target.strip()) and len(target) <= 256,
            "invalid target identity")
    return {"manifest_sha256": manifest_hash, "executable_sha256": digest(executable),
            "goals_sha256": goal_hash, "target": target,
            "validator_sha256": digest(VALIDATOR), "filler_sha256": digest(Path(__file__))}


def resume_records(directory, identity, cases):
    prior, _ = load_json(directory / "report.json")
    require(prior.get("schema") == REPORT_SCHEMA, "invalid prior report schema")
    require(prior.get("identity") == identity, "prior run has a different manifest, binary, goals, target or tool")
    records, seen = [], set()
    require(isinstance(prior["attempts"], list), "invalid prior attempt list")
    for row in prior["attempts"]:
        case_id, status, rc = row["id"], row["status"], row["returncode"]
        require(type(case_id) is int and case_id in cases and case_id not in seen,
                "duplicate or unknown case in prior report")
        require((status == "exited" and type(rc) is int)
                or (status in ("timeout", "launch_error") and rc is None),
                "invalid prior process status")
        seen.add(case_id)
        path, stderr = paths(directory, case_id)
        require(digest(path) == row["events_sha256"] and digest(stderr) == row["stderr_sha256"],
                f"prior evidence digest mismatch in case {case_id}")
        # Recompute verdict; don't trust the prior summary or reported failure field.
        records.append({"id": case_id, "status": status, "returncode": rc,
                        "events_sha256": row["events_sha256"], "stderr_sha256": row["stderr_sha256"],
                        "failure": verify_case(cases[case_id], path, status, rc)})
    return records


def execute_case(executable, case, directory, timeout):
    case_id = case["id"]
    path, stderr = paths(directory, case_id)
    status, returncode = "exited", None
    with path.open("xb") as stream, stderr.open("xb") as errors:
        try:
            proc = subprocess.run([executable, str(case_id)], stdout=stream, stderr=errors,
                                  timeout=timeout, check=False)
            returncode = proc.returncode
        except subprocess.TimeoutExpired:
            status = "timeout"
        except OSError as error:
            status = "launch_error"
            errors.write(str(error).encode("utf-8"))
    return {"id": case_id, "status": status, "returncode": returncode,
            "events_sha256": digest(path), "stderr_sha256": digest(stderr),
            "failure": verify_case(case, path, status, returncode)}


def best_case(available, contributions, deficits):
    best, best_score = None, (0, 0, 0)
    for case_id in available:
        gains = [min(deficits[key], hits) for key, hits in contributions[case_id].items()
                 if deficits[key] > 0]
        # First spread across missing bins, then reduce hit deficit; tie-break by ID.
        score = len(gains), sum(gains), -case_id
        if gains and score > best_score:
            best, best_score = case_id, score
    return best


def fill(args):
    manifest, cases, manifest_hash = manifest_data(args.manifest)
    goals, goal_hash = parse_goals(args.goals)
    require(0 <= args.max_cases <= 4096, "invalid new-case budget")
    require(math.isfinite(args.timeout) and args.timeout > 0, "invalid timeout")
    executable = args.executable.resolve()
    identity = identity_for(manifest_hash, executable, goal_hash, args.target)
    records = resume_records(args.resume, identity, cases) if args.resume else []
    contributions = {key: sample_contributions(case, goals) for key, case in cases.items()}
    achieved = dict.fromkeys(goals, 0)
    available = set(cases) - {record["id"] for record in records}

    def credit(record):
        if record["failure"] is None:
            for key, hits in contributions[record["id"]].items():
                achieved[key] += hits

    # All input and any prior artifact checks happen before creating the fresh output.
    args.out.mkdir(parents=True, exist_ok=False)
    for row in records:
        for source, dest in zip(paths(args.resume, row["id"]), paths(args.out, row["id"])):
            shutil.copyfile(source, dest)
        credit(row)
    reused = len(records)
    for _ in range(args.max_cases):
        deficits = {key: max(0, goal - achieved[key]) for key, goal in goals.items()}
        case_id = best_case(available, contributions, deficits)
        if case_id is None:
            break
        available.remove(case_id)
        record = execute_case(executable, cases[case_id], args.out, args.timeout)
        records.append(record)
        credit(record)
        label = "checked" if record["failure"] is None else record["failure"]
        print(f"case {case_id}: {label}")

    # Prevent a rebuild between selecting and executing the witnesses from mixing identities.
    require(digest(executable) == identity["executable_sha256"], "executable changed during fill")
    result_goals = []
    for key, threshold in sorted(goals.items()):
        point, bin_name = key
        potential = sum(contributions[c].get(key, 0) for c in cases)
        remaining = sum(contributions[c].get(key, 0) for c in available)
        result_goals.append({"point": point, "bin": bin_name, "min_hits": threshold,
                             "checked_model_hits": achieved[key], "planned_model_hits": potential,
                             "unattempted_witness_hits": remaining,
                             "pending_hits": max(0, threshold-achieved[key])})
    pending = [goal for goal in result_goals if goal["pending_hits"]]
    passed = sorted(row["id"] for row in records if row["failure"] is None)
    target_met = not pending
    stop = ("target_met" if target_met else
            "new_case_budget" if best_case(available, contributions,
                                          {key: max(0, goal-achieved[key]) for key, goal in goals.items()})
            is not None else "no_unattempted_witness")
    report = {"schema": REPORT_SCHEMA, "identity": identity, "goals": result_goals,
              "requested_bin_goals": len(goals), "met_bin_goals": len(goals)-len(pending),
              "target_goals_met": target_met, "stop_reason": stop,
              "planned_cases": len(cases), "requested_cases": manifest["requested"],
              "unfilled_manifest": manifest["unfilled"],
              "full_campaign_checked": len(passed) == len(cases) and not manifest["unfilled"],
              "reused_attempts": reused, "new_attempts": len(records)-reused,
              "checked_cases": passed, "unexecuted_cases": sorted(available),
              "failed_cases": sorted(row["id"] for row in records if row["failure"] is not None),
              "attempts": records}
    write(args.out / "report.json", report)
    print(f"{report['met_bin_goals']}/{len(goals)} targeted bin goals met; "
          f"{len(passed)}/{len(cases)} planned cases checked; "
          f"{len(report['failed_cases'])} failed cases; "
          f"{len(manifest['unfilled'])} manifest goals unfilled")
    # Alternative witnesses may satisfy a bin target but do not erase an actual
    # failed execution. Keep the command nonzero while failures remain recorded.
    return int(bool(pending or manifest["unfilled"] or report["failed_cases"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    goals = commands.add_parser("goals", help="derive known-witness bins from selected points")
    goals.add_argument("manifest", type=Path)
    goals.add_argument("--point", action="append", required=True)
    goals.add_argument("--min-hits", type=int, default=1)
    goals.add_argument("-o", "--out", type=Path, required=True)
    run = commands.add_parser("fill", help="execute a goal-directed subset")
    run.add_argument("manifest", type=Path)
    run.add_argument("executable", type=Path)
    run.add_argument("--goals", type=Path, required=True)
    run.add_argument("--target", required=True)
    run.add_argument("--max-cases", type=int, default=4096,
                     help="maximum new case attempts (including failures)")
    run.add_argument("--timeout", type=float, default=30)
    run.add_argument("--resume", type=Path, help="prior output directory with matching identity")
    run.add_argument("-o", "--out", type=Path, required=True)
    args = parser.parse_args()
    return {"goals": make_goals, "fill": fill}[args.command](args)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        sys.exit(f"cannot fill campaign goals: {error}")
