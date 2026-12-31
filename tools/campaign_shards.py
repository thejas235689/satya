#!/usr/bin/env python3
"""Partition a Satya POSIX campaign and verify receipts from independent workers.

This is an offline batch protocol, not a remote scheduler or a signed attestation.
See docs/CAMPAIGN_SHARDS.md.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys

from campaign_coverage import read_traces, validate

PLAN_SCHEMA = "satya-campaign-shards-1"
RECEIPT_SCHEMA = "satya-campaign-shard-receipt-1"
VALIDATOR = Path(__file__).with_name("campaign_coverage.py")


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def load(path):
    return json.loads(path.read_text())


def write(path, data):
    # Refuse to overwrite evidence, including on retries.
    with path.open("x", encoding="utf-8") as stream:
        json.dump(data, stream, indent=2, sort_keys=True)
        stream.write("\n")


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def sha(value):
    return (isinstance(value, str) and len(value) == 64
            and all(ch in "0123456789abcdef" for ch in value))


def manifest_data(path):
    raw = path.read_bytes()
    manifest = json.loads(raw)
    require(manifest.get("schema") == "satya-campaign-1", "wrong campaign schema")
    rows, unfilled = manifest["cases"], manifest["unfilled"]
    require(isinstance(rows, list) and isinstance(unfilled, list), "invalid campaign lists")
    ids = [row["id"] for row in rows]
    require(all(type(i) is int and i >= 0 for i in ids)
            and len(set(ids)) == len(ids), "invalid or duplicate case IDs")
    require(type(manifest["planned"]) is int and type(manifest["requested"]) is int
            and manifest["planned"] == len(ids)
            and manifest["requested"] == len(ids) + len(unfilled), "inconsistent campaign counts")
    require(0 < len(ids) <= 4096, "need 1–4096 generated cases")
    return manifest, {row["id"]: row for row in rows}, hashlib.sha256(raw).hexdigest()


def partition(cases, count):
    require(type(count) is int and 1 <= count <= min(256, len(cases)), "invalid shard count")
    ids = sorted(cases)
    return [ids[i::count] for i in range(count)]


def target_name(target):
    require(isinstance(target, str) and bool(target.strip()) and len(target) <= 256,
            "target identity must be a nonempty label (max 256 characters)")
    return target


def make_plan(args):
    _, cases, manifest_hash = manifest_data(args.manifest)
    shards = partition(cases, args.shards)
    plan = {"schema": PLAN_SCHEMA,
            "manifest_sha256": manifest_hash,
            "executable_sha256": digest(args.executable),
            "validator_sha256": digest(VALIDATOR),
            "sharder_sha256": digest(Path(__file__)),
            "target": target_name(args.target),
            "shards": shards}
    write(args.out, plan)
    print(f"{len(cases)} generated cases assigned to {len(shards)} shards")
    return 0


def verify_plan(manifest_path, plan_path):
    manifest, cases, manifest_hash = manifest_data(manifest_path)
    raw_plan = plan_path.read_bytes()
    plan = json.loads(raw_plan)
    require(plan.get("schema") == PLAN_SCHEMA, "invalid shard plan schema")
    require(plan.get("manifest_sha256") == manifest_hash, "manifest digest mismatch")
    require(sha(plan.get("executable_sha256")), "invalid executable digest")
    require(plan.get("validator_sha256") == digest(VALIDATOR), "validator digest mismatch")
    require(plan.get("sharder_sha256") == digest(Path(__file__)), "sharder digest mismatch")
    target_name(plan["target"])
    shards = plan["shards"]
    require(isinstance(shards, list) and all(isinstance(ids, list) for ids in shards),
            "invalid partition")
    require(all(type(i) is int for ids in shards for i in ids)
            and shards == partition(cases, len(shards)), "shard membership mismatch")
    return manifest, cases, plan, hashlib.sha256(raw_plan).hexdigest()


def event_result(case, path, status, returncode):
    """Never credit a case from a receipt status alone; recheck the target trace."""
    if status == "timeout":
        return "timeout"
    if status == "launch_error":
        return "launch error"
    if returncode != 0:
        return f"exit {returncode}"
    try:
        with path.open(encoding="utf-8") as stream:
            groups = read_traces(stream, {case["id"]: case})
        if set(groups) != {case["id"]}:
            return "missing case trace"
        return validate(case, groups[case["id"]])
    except (ValueError, KeyError, TypeError, AttributeError) as error:
        return f"invalid trace: {error}"


def run_shard(args):
    _, cases, plan, plan_hash = verify_plan(args.manifest, args.plan)
    require(0 <= args.shard < len(plan["shards"]), "invalid shard index")
    require(math.isfinite(args.timeout) and args.timeout > 0, "invalid timeout")
    require(args.target == plan["target"], "target identity mismatch")
    executable = args.executable.resolve()
    require(digest(executable) == plan["executable_sha256"], "executable digest mismatch")
    args.out.mkdir(parents=True, exist_ok=False)
    records, failures = [], 0
    for case_id in plan["shards"][args.shard]:
        event_path = args.out / f"case_{case_id}.jsonl"
        error_path = args.out / f"case_{case_id}.stderr"
        status, returncode = "exited", None
        with event_path.open("xb") as stream, error_path.open("xb") as errors:
            try:
                proc = subprocess.run([executable, str(case_id)], stdout=stream, stderr=errors,
                                      timeout=args.timeout, check=False)
                returncode = proc.returncode
            except subprocess.TimeoutExpired:
                status = "timeout"
            except OSError as error:
                status = "launch_error"
                errors.write(str(error).encode("utf-8"))
        failure = event_result(cases[case_id], event_path, status, returncode)
        failures += failure is not None
        records.append({"id": case_id, "status": status, "returncode": returncode,
                        "events_sha256": digest(event_path)})
    # Detect accidental recompilation or replacement while a shard was executing.
    require(digest(executable) == plan["executable_sha256"], "executable changed during shard")
    receipt = {"schema": RECEIPT_SCHEMA, "plan_sha256": plan_hash,
               "executable_sha256": plan["executable_sha256"], "target": plan["target"],
               "shard": args.shard, "records": records}
    write(args.out / "receipt.json", receipt)
    print(f"shard {args.shard}: {len(records)-failures}/{len(records)} checked cases")
    return int(bool(failures))


def merge(args):
    manifest, cases, plan, plan_hash = verify_plan(args.manifest, args.plan)
    seen, passed, attempts = set(), set(), []
    for directory in args.receipts:
        receipt = load(directory / "receipt.json")
        require(receipt.get("schema") == RECEIPT_SCHEMA, "wrong receipt schema")
        require(receipt.get("plan_sha256") == plan_hash, "receipt belongs to another plan")
        require(receipt.get("target") == plan["target"], "receipt target mismatch")
        require(receipt.get("executable_sha256") == plan["executable_sha256"],
                "receipt executable mismatch")
        shard = receipt["shard"]
        require(type(shard) is int and 0 <= shard < len(plan["shards"]), "invalid receipt shard")
        require(shard not in seen, f"duplicate receipt for shard {shard}")
        seen.add(shard)
        records = receipt["records"]
        require(isinstance(records, list) and all(type(r["id"]) is int for r in records)
                and sorted(r["id"] for r in records) == plan["shards"][shard],
                f"wrong or duplicate cases in shard {shard}")
        for record in records:
            case_id = record["id"]
            status, returncode = record["status"], record["returncode"]
            require((status == "exited" and type(returncode) is int)
                    or (status in ("timeout", "launch_error") and returncode is None),
                    f"invalid execution status for case {case_id}")
            path = directory / f"case_{case_id}.jsonl"
            require(digest(path) == record["events_sha256"], f"event digest mismatch for case {case_id}")
            failure = event_result(cases[case_id], path, status, returncode)
            attempts.append({"id": case_id, "shard": shard, "failure": failure})
            if failure is None:
                passed.add(case_id)

    samples = {}
    for case_id in sorted(passed):
        for point, values in cases[case_id]["model_samples"].items():
            counts = samples.setdefault(point, {})
            for value, hits in values.items():
                counts[value] = counts.get(value, 0) + hits
    report = {"schema": "satya-campaign-shards-report-1", "plan_sha256": plan_hash,
              "target": plan["target"], "requested": manifest["requested"],
              "planned": len(cases), "shards_received": sorted(seen),
              "shards_missing": sorted(set(range(len(plan["shards"]))) - seen),
              "completed": sorted(passed), "pending": sorted(cases.keys() - passed),
              "unfilled": manifest["unfilled"],
              "model_samples_for_completed_cases": samples,
              "attempts": sorted(attempts, key=lambda row: row["id"])}
    args.out.mkdir(parents=True, exist_ok=False)
    write(args.out / "coverage.json", report)
    print(f"{len(passed)}/{manifest['requested']} checked cases, "
          f"{len(report['pending'])} pending, {len(report['unfilled'])} unfilled")
    return int(bool(report["pending"] or report["unfilled"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("manifest", type=Path)
    plan.add_argument("executable", type=Path)
    plan.add_argument("--target", required=True)
    plan.add_argument("--shards", type=int, required=True)
    plan.add_argument("-o", "--out", type=Path, required=True)
    run = commands.add_parser("run")
    run.add_argument("manifest", type=Path)
    run.add_argument("plan", type=Path)
    run.add_argument("executable", type=Path)
    run.add_argument("--target", required=True)
    run.add_argument("--shard", type=int, required=True)
    run.add_argument("--timeout", type=float, default=30)
    run.add_argument("-o", "--out", type=Path, required=True)
    collect = commands.add_parser("merge")
    collect.add_argument("manifest", type=Path)
    collect.add_argument("plan", type=Path)
    collect.add_argument("receipts", nargs="*", type=Path)
    collect.add_argument("-o", "--out", type=Path, required=True)
    args = parser.parse_args()
    return {"plan": make_plan, "run": run_shard, "merge": merge}[args.command](args)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        sys.exit(f"cannot process campaign shards: {error}")
