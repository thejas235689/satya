"""Compile actual DMA RTL mutants and require pin-observed semantic rejection.

No source is changed in place. A build failure, crash, timeout, malformed
trace or missing output is NOT a killed functional mutant.
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import subprocess

from rtl_coverage import check, plans, directed_plans


def replace_one(source, old, new):
    if source.count(old) != 1:
        raise ValueError(f"mutation anchor must occur exactly once: {old!r}")
    return source.replace(old, new, 1)


def mutations(source):
    yield "reverse_zero", replace_one(
        replace_one(source, "dst ? a[cursor[3:0]] : b[cursor[3:0]]",
                    "dst ? a[cursor[3:0]] : 32'b0"),
        "else a[cursor[3:0]] <= b[cursor[3:0]];",
        "else a[cursor[3:0]] <= 32'b0;")
    yield "drop_forward_write", replace_one(
        source, "if (dst) b[cursor[3:0]] <= a[cursor[3:0]];",
        "if (dst) b[cursor[3:0]] <= b[cursor[3:0]];")
    yield "lane_alias", source.replace("LANE*16 + i", "0*16 + i")
    yield "wrong_offset", replace_one(
        source, "cursor <= offset;", "cursor <= offset ^ 5'd1;")
    yield "completion_one_early", replace_one(
        source, "if (remaining==1)", "if (remaining==1 || remaining==2)")
    # A constant common latency error is invisible to a relative-skew-only
    # checker. The start-pin oracle must identify this functional mutant.
    delay = replace_one(source, "logic dst;", "logic dst; logic delay_beat;")
    delay = replace_one(delay, "dst <= 0;", "dst <= 0; delay_beat <= 0;")
    delay = replace_one(delay, "dst <= direction;", "dst <= direction; delay_beat <= 1;")
    yield "common_latency", replace_one(
        delay, "end else if (busy) begin",
        "end else if (busy && delay_beat) begin delay_beat <= 0; end else if (busy) begin")


def run_cmd(argv, log, timeout):
    with log.open("w") as output:
        completed = subprocess.run(argv, stdout=output, stderr=subprocess.STDOUT,
                                   timeout=timeout, check=False)
    if completed.returncode:
        raise RuntimeError(f"command failed ({completed.returncode}); inspect {log}")


def validated_trace(path, plan):
    """Require independent observed command/readback inventory, not empty logs."""
    lines = path.read_text().splitlines()
    seen = Counter()
    lengths = {"START": 8, "BEAT": 7, "DONE": 4, "MEM": 6}
    for line in lines:
        words = line.split()
        if not words or words[0] not in lengths:
            continue
        if len(words) != lengths[words[0]]:
            raise ValueError(f"malformed record in {path}: {line}")
        cid, lane, *_ = map(int, words[1:])
        if cid not in plan or lane not in (0, 1):
            raise ValueError(f"unexpected record in {path}: {line}")
        seen[words[0], cid, lane] += 1
    for cid in plan:
        for lane in (0, 1):
            if seen["START", cid, lane] != 1 or seen["MEM", cid, lane] != 16:
                raise ValueError(f"missing command/readback inventory {cid}/{lane} in {path}")
    return lines


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work", type=Path)
    args = p.parse_args()
    work = args.work.resolve()
    source = Path(__file__).with_name("dma_rtl.sv").read_text()
    campaign = plans(json.loads((work / "suite" / "manifest.json").read_text()))
    directed = directed_plans()
    # Refuse to score any mutation unless its unmodified reference passed.
    assert check(campaign, (work / "trace.txt").read_text().splitlines())["ok"]
    assert check(directed, (work / "directed-trace.txt").read_text().splitlines(), directed=True)["ok"]
    out = work / "mutations"
    out.mkdir(exist_ok=True)
    results = []
    for name, mutant in mutations(source):
        case = out / name
        case.mkdir(exist_ok=True)
        row = {"mutation": name, "status": "infrastructure_error"}
        try:
            if mutant == source:
                raise RuntimeError("mutation did not alter source")
            rtl = case / "dma_rtl.sv"
            rtl.write_text(mutant)
            obj = case / "obj"
            run_cmd([os.environ.get("VERILATOR", "verilator"), "--binary", "--timing",
                     "--Mdir", str(obj), "-j", os.environ.get("JOBS", "2"),
                     "--top-module", "dma_rtl_tb", "-Wno-fatal", str(rtl)],
                    case / "build.log", 180)
            sim = obj / "Vdma_rtl_tb"
            run_cmd([str(sim), f"+vectors={work / 'vectors.txt'}"], case / "campaign.txt", 60)
            run_cmd([str(sim), f"+vectors={work / 'directed-vectors.txt'}"], case / "directed.txt", 60)
            checks = [
                check(campaign, validated_trace(case / "campaign.txt", campaign)),
                check(directed, validated_trace(case / "directed.txt", directed), directed=True),
            ]
            # Semantic mismatches must originate from an actual case. Unknown
            # malformed records alone do not count as killing a DUT mutant.
            evidence = [err for report in checks for err in report["errors"]
                        if err.startswith("case ")]
            if not all(r["verified_cases"] < r["required_cases"] or r["ok"] for r in checks):
                raise RuntimeError("checker rejected only non-case data")
            row.update(status="killed" if evidence else "survived", evidence=evidence,
                       campaign_verified=checks[0]["verified_cases"],
                       directed_verified=checks[1]["verified_cases"])
            if name == "common_latency" and not any("first beat latency" in e for e in evidence):
                row["status"] = "survived"
            if name == "reverse_zero" and not any("beat data/address/direction/count" in e
                                                 and "readback" in e for e in evidence):
                row["status"] = "survived"
        except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
            row["error"] = str(error)
        results.append(row)
        print(f"{name}: {row['status']}", flush=True)
    report = {"mutant_count": len(results), "killed": sum(r["status"] == "killed" for r in results),
              "survived": sum(r["status"] == "survived" for r in results),
              "infrastructure_errors": sum(r["status"] == "infrastructure_error" for r in results),
              "results": results}
    (work / "mutation.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"DMA mutation score: {report['killed']}/{report['mutant_count']}")
    return 0 if report["killed"] == report["mutant_count"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
