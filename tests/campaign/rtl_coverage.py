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


def directed_plans():
    """Asymmetric independent controls, deliberately outside common-axis bins."""
    return {
        100: {0: ({"beats": 1, "write_en": 0, "offset_words": 15}, 0),
              1: ({"beats": 16, "write_en": 1, "offset_words": 0}, 2)},
        101: {0: ({"beats": 15, "write_en": 1, "offset_words": 1}, 2),
              1: ({"beats": 2, "write_en": 0, "offset_words": 7}, 0)},
        102: {0: ({"beats": 2, "write_en": 0, "offset_words": 0}, 0),
              1: ({"beats": 15, "write_en": 1, "offset_words": 0}, 0)},
        103: {0: ({"beats": 16, "write_en": 0, "offset_words": 0}, 2),
              1: ({"beats": 1, "write_en": 1, "offset_words": 15}, 0)},
    }


def bank_value(cid, lane, address, bank):
    base = (cid + 1) * 1024 + lane * 16 + address
    return base if bank == 0 else (0xA5000000 | base)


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


def check(plan, lines, *, directed=False):
    beats, done, memory, starts = (defaultdict(list) for _ in range(4))
    errors = []
    pending = set(plan)
    for line in lines:
        words = line.split()
        if not words or words[0] not in ("START","BEAT","DONE","MEM"):
            continue
        kind=words[0]
        try:
            values=list(map(int,words[1:]))
            if len(values)!={"START":7,"BEAT":6,"DONE":3,"MEM":5}[kind]:
                raise ValueError("wrong record size")
            cid,lane,*payload=values
            if cid not in plan or lane not in (0,1):
                raise ValueError("unexpected case or lane")
            {"START":starts,"BEAT":beats,"DONE":done,"MEM":memory}[kind][cid,lane].append(tuple(payload))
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
            expected_data=[(d,j,bank_value(cid,lane,j,1-d)) for j in range(o,o+b)]
            # Pin-observed command, not the driver's intention, establishes
            # acceptance, direction, offset and the absolute first-beat latency.
            command=starts[cid,lane]
            if len(command)!=1 or command[0][1:]!=(d,b,o,0):
                fail.append(f"lane {lane} command acceptance")
            elif not log or log[0][0] != command[0][0]+1:
                fail.append(f"lane {lane} first beat latency")
            if [event[1:] for event in log]!=expected_data:
                fail.append(f"lane {lane} beat data/address/direction/count")
            if not log or any(y[0]!=x[0]+1 for x,y in zip(log,log[1:])) or done[cid,lane]!=[(log[-1][0],)]:
                fail.append(f"lane {lane} completion/timing")
            expected_mem=[]
            for j in range(16):
                value_a = bank_value(cid,lane,j,0)
                value_b = bank_value(cid,lane,j,1)
                touched=o<=j<o+b
                expected_mem.append((j, value_b if touched and d==0 else value_a,
                                     value_a if touched and d==1 else value_b))
            if memory[cid,lane]!=expected_mem:
                fail.append(f"lane {lane} readback")
        l0,l1=beats[cid,0],beats[cid,1]
        if l0 and l1:
            skew=l1[0][0]-l0[0][0]
            if skew != lanes[1][1]-lanes[0][1]:
                fail.append("observed skew differs")
            if not directed and (len(l0),l0[0][1])!=(len(l1),l1[0][1]):
                fail.append("expected common cross axes")
        else:
            fail.append("missing lane")
        if fail:
            errors.append(f"case {cid}: "+", ".join(fail))
        else:
            pending.discard(cid)
            coverage[len(l0),l0[0][1],skew]+=1
    required = set() if directed else REQUIRED
    missing=required-set(coverage)
    if missing:
        errors.append("missing required observed cross bins")
    if not directed and (set(coverage)-REQUIRED or any(v!=1 for v in coverage.values())):
        errors.append("unexpected or duplicate cross bin")
    return {"ok":not errors, "required_cases":len(plan), "verified_cases":len(plan)-len(pending),
            "required_lane_transfers":2*len(plan),"verified_lane_transfers":2*(len(plan)-len(pending)),
            "required_cross_bins":len(required),"observed_cross_bins":len(required & set(coverage)),
            "missing_cross_bins":sorted(missing),"pending_case_ids":sorted(pending),
            "coverage":[{"beats":b,"direction":d,"skew_cycles":s,"count":n}
                        for (b,d,s),n in sorted(coverage.items())],"errors":errors}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("manifest",type=Path)
    p.add_argument("--vectors",type=Path)
    p.add_argument("--directed",action="store_true",help="independent asymmetric two-lane controls")
    p.add_argument("--trace",type=Path)
    p.add_argument("--report",type=Path)
    args=p.parse_args()
    plan=directed_plans() if args.directed else plans(json.loads(args.manifest.read_text()))
    if args.vectors:
        args.vectors.write_text("\n".join(vectors(plan))+"\n")
        return 0
    if not args.trace or not args.report:
        p.error("provide --vectors or both --trace and --report")
    report=check(plan,args.trace.read_text().splitlines(),directed=args.directed)
    args.report.write_text(json.dumps(report,indent=2)+"\n")
    print(f"Observed DMA coverage: {report['observed_cross_bins']}/{report['required_cross_bins']}; verified cases {report['verified_cases']}/{report['required_cases']}")
    return 0 if report["ok"] else 1


if __name__=="__main__":
    raise SystemExit(main())
