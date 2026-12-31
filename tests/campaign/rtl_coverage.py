"""Independent pin-trace scoreboard for the two-channel DMA reference RTL."""
import argparse
from collections import Counter, defaultdict
import json
from itertools import product
from pathlib import Path

REQUIRED = set(product((1, 2, 15, 16), (0, 1), (-2, 0, 2)))


def plans(manifest):
    result = {}
    for case in manifest["cases"]:
        cid = case["id"]
        steps = [s for s in case["scenario"]["steps"] if s["action"] == "move_dma"]
        lanes = {case["launch"][s["index"]]["lane"]: (s["fields"], case["launch"][s["index"]]["delay_us"])
                 for s in steps}
        if cid in result or len(steps) != 2 or set(lanes) != {0, 1}:
            raise ValueError("expected unique two-lane cases")
        result[cid] = lanes
    if len(result)!=24:
        raise ValueError("expected exactly 24 campaign cases")
    return result


def vectors(plan):
    for cid, lanes in sorted(plan.items()):
        row = [cid]
        for i in range(2):
            fields, delay = lanes[i]
            b, d, o = fields["beats"], fields["write_en"], fields["offset_words"]
            if b not in (1,2,15,16) or d not in (0,1) or not 0<=o<=16-b or delay not in (0,2):
                raise ValueError("invalid campaign vector")
            row.extend((d,b,o,delay))
        yield " ".join(map(str,row))


def check(plan, lines):
    beats, done, memory = defaultdict(list), defaultdict(list), defaultdict(list)
    errors = []
    pending = set(plan)
    for line in lines:
        words = line.split()
        if not words or words[0] not in ("BEAT","DONE","MEM"):
            continue
        kind=words[0]
        try:
            values=list(map(int,words[1:]))
            if len(values)!={"BEAT":6,"DONE":3,"MEM":5}[kind]:
                raise ValueError("wrong record size")
            cid,lane,*payload=values
            if cid not in plan or lane not in (0,1):
                raise ValueError("unexpected case or lane")
            {"BEAT":beats,"DONE":done,"MEM":memory}[kind][cid,lane].append(tuple(payload))
        except ValueError as e:
            errors.append(str(e)+": "+line)
    coverage=Counter()
    for cid, lanes in sorted(plan.items()):
        fail=[]
        observed=[]
        for lane,(fields, _) in lanes.items():
            b,d,o=fields["beats"],fields["write_en"],fields["offset_words"]
            log=beats[cid,lane]
            observed.append(log)
            expected_data=[(d,j,(cid+1)*1024+lane*16+j if d else 0) for j in range(o,o+b)]
            if [event[1:] for event in log]!=expected_data:
                fail.append(f"lane {lane} beat data/address/direction/count")
            if not log or any(y[0]!=x[0]+1 for x,y in zip(log,log[1:])) or done[cid,lane]!=[(log[-1][0],)]:
                fail.append(f"lane {lane} completion/timing")
            expected_mem=[]
            for j in range(16):
                value=(cid+1)*1024+lane*16+j
                touched=o<=j<o+b
                expected_mem.append((j,0 if touched and not d else value,value if touched and d else 0))
            if memory[cid,lane]!=expected_mem:
                fail.append(f"lane {lane} readback")
        l0,l1=beats[cid,0],beats[cid,1]
        if l0 and l1:
            skew=l1[0][0]-l0[0][0]
            if skew != lanes[1][1]-lanes[0][1]:
                fail.append("observed skew differs")
            if (len(l0),l0[0][1])!=(len(l1),l1[0][1]):
                fail.append("expected common cross axes")
        else:
            fail.append("missing lane")
        if fail:
            errors.append(f"case {cid}: "+", ".join(fail))
        else:
            pending.discard(cid)
            coverage[len(l0),l0[0][1],skew]+=1
    missing=REQUIRED-set(coverage)
    if missing:
        errors.append("missing required observed cross bins")
    if set(coverage)-REQUIRED or any(v!=1 for v in coverage.values()):
        errors.append("unexpected or duplicate cross bin")
    return {"ok":not errors, "required_cases":24, "verified_cases":24-len(pending),
            "required_lane_transfers":48,"verified_lane_transfers":2*(24-len(pending)),
            "required_cross_bins":24,"observed_cross_bins":len(REQUIRED & set(coverage)),
            "missing_cross_bins":sorted(missing),"pending_case_ids":sorted(pending),
            "coverage":[{"beats":b,"direction":d,"skew_cycles":s,"count":n}
                        for (b,d,s),n in sorted(coverage.items())],"errors":errors}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("manifest",type=Path)
    p.add_argument("--vectors",type=Path)
    p.add_argument("--trace",type=Path)
    p.add_argument("--report",type=Path)
    args=p.parse_args()
    plan=plans(json.loads(args.manifest.read_text()))
    if args.vectors:
        args.vectors.write_text("\n".join(vectors(plan))+"\n")
        return 0
    if not args.trace or not args.report:
        p.error("provide --vectors or both --trace and --report")
    report=check(plan,args.trace.read_text().splitlines())
    args.report.write_text(json.dumps(report,indent=2)+"\n")
    print(f"Observed DMA coverage: {report['observed_cross_bins']}/24; verified cases {report['verified_cases']}/24")
    return 0 if report["ok"] else 1


if __name__=="__main__":
    raise SystemExit(main())
