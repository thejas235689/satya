#!/usr/bin/env python3
"""Verify NDJSON host traces against one Satya campaign, then replay holes."""
import argparse
import json
from pathlib import Path
import subprocess
import sys


def validate(case, events):
    """A terminal tag alone cannot establish coverage. Check all acknowledgments."""
    steps = case["scenario"]["steps"]
    started, done = {}, {}
    previous = -1
    for pos, event in enumerate(events):
        kind = event["event"]
        if event["case"] != case["id"] or event["seed"] != case["seed"] or event["skew_us"] != case["skew_us"]:
            return "case, seed or skew differs from manifest"
        if event["time_ns"] < previous:
            return "non-monotonic trace"
        previous = event["time_ns"]
        if event["rc"] != 0:
            return f"{kind} at step {event.get('index', '?')} returned {event['rc']}"
        if kind == "covered":
            if pos != len(events) - 1 or len(done) != len(steps):
                return "premature coverage marker"
            return None
        if kind not in ("start", "done"):
            return f"unexpected event {kind}"
        index = event["index"]
        if type(index) is not int or not 0 <= index < len(steps):
            return "invalid step index"
        step = steps[index]
        slot = case["launch"][index]
        claims = {c["resource"]: c["instance"] for c in step["claims"]}
        expected = {k: step[k] for k in ("action", "component", "fields")}
        expected.update(lane=slot["lane"], delay_us=slot["delay_us"], claims=claims)
        if any(event.get(k) != v for k, v in expected.items()):
            return f"step {index} differs from manifest"
        if kind == "done":
            if index not in started or index in done:
                return f"step {index} invalid completion"
            done[index] = previous
        else:
            if index in started:
                return f"step {index} duplicate start"
            for i in range(index):
                other = case["launch"][i]
                independent = (slot["width"] and other["width"] and
                               steps[i]["group"] == step["group"] and other["lane"] != slot["lane"])
                if not independent and i not in done:
                    return f"step {index} started before dependency {i} finished"
            started[index] = previous
    return "missing completion marker"


def read_traces(lines, cases):
    groups = {}
    for line in lines:
        event = json.loads(line)
        key = event["case"]
        if type(key) is not int or key not in cases:
            raise ValueError(f"unexpected case {key}")
        groups.setdefault(key, []).append(event)
    return groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("logs", type=Path, nargs="*", help="one run per case per NDJSON file")
    parser.add_argument("--fill", type=Path, help="compiled campaign executable to run once per hole")
    parser.add_argument("--timeout", type=float, default=30, help="per-case timeout in seconds")
    parser.add_argument("-o", "--out", type=Path, required=True, help="new evidence directory")
    args = parser.parse_args()
    manifest = json.loads(args.manifest.read_text())
    if manifest.get("schema") != "satya-campaign-1":
        parser.error("expected a satya-campaign-1 manifest")
    cases = {case["id"]: case for case in manifest["cases"]}
    if len(cases) != manifest["planned"] or len(cases) + len(manifest["unfilled"]) != manifest["requested"]:
        parser.error("inconsistent campaign counts")
    passed, attempts = set(), []

    def record(key, result, source):
        attempts.append({"id": key, "source": str(source), "failure": result})
        if result is None:
            passed.add(key)
        else:
            passed.discard(key)

    for log in args.logs:
        with log.open() as stream:
            for key, events in read_traces(stream, cases).items():
                record(key, validate(cases[key], events), log)
    args.out.mkdir(parents=True, exist_ok=False)
    if args.fill:
        for key in sorted(cases.keys() - passed):
            path = args.out / f"case_{key}.jsonl"
            with path.open("w") as stream:
                try:
                    proc = subprocess.run([args.fill.resolve(), str(key)], stdout=stream, timeout=args.timeout)
                except subprocess.TimeoutExpired:
                    record(key, "timeout", path)
                    continue
            if proc.returncode:
                record(key, f"exit {proc.returncode}", path)
                continue
            with path.open() as stream:
                traces = read_traces(stream, cases)
                result = validate(cases[key], traces[key]) if set(traces) == {key} else "wrong case replay"
                record(key, result, path)
    # Keep model sampling distinct from DUT coverage. Only accept samples
    # associated with a fully checked target trace.
    samples = {}
    for key in sorted(passed):
        for point, values in cases[key]["model_samples"].items():
            counts = samples.setdefault(point, {})
            for value, hits in values.items():
                counts[value] = counts.get(value, 0) + hits
    report = {"requested": manifest["requested"], "planned": len(cases),
              "model_samples_for_completed_cases": samples,
              "completed": sorted(passed), "pending": sorted(cases.keys() - passed),
              "unfilled": manifest["unfilled"], "attempts": attempts}
    (args.out / "coverage.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"{len(passed)}/{manifest['requested']} cases completed, "
          f"{len(report['pending'])} pending, {len(report['unfilled'])} unfilled")
    return int(bool(report["pending"] or report["unfilled"]))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"cannot verify campaign: {error}")
