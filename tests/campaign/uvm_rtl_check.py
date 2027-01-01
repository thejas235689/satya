#!/usr/bin/env python3
"""Second independent oracle for real UVM->DMA pin traces (not driver items)."""
import argparse
from collections import Counter, defaultdict
from itertools import product
import json
from pathlib import Path

AXES = set(product((1, 2, 15, 16), (0, 1), (-2, 0, 2)))
SIZES = {"ACCEPT": 6, "BLOCKED": 6, "BEAT": 6, "DONE": 3, "MEM": 5, "OVERLAP": 2}

def plan(manifest):
    expected = {}
    axes = Counter()
    for case in manifest["cases"]:
        cid = case["id"]
        if type(cid) is not int or cid in expected or not 0 <= cid < 24:
            raise ValueError("invalid/duplicate case")
        stages = case["scenario"]["steps"]
        if [st["action"] for st in stages] != ["reset_dma", "move_dma", "move_dma", "check_dma"]:
            raise ValueError("unexpected scenario actions")
        lanes = {}
        for st in stages[1:3]:
            launch = case["launch"][st["index"]]
            lane = launch["lane"]
            f = st["fields"]
            d, b, o, s = f["write_en"], f["beats"], f["offset_words"], launch["delay_us"]
            if lane not in (0, 1) or lane in lanes or d not in (0, 1) or b not in (1,2,15,16) or not 0 <= o <= 16-b or s not in (0,2):
                raise ValueError("invalid/duplicate lane plan")
            lanes[lane] = (d,b,o,s)
        if set(lanes) != {0,1} or lanes[0][:2] != lanes[1][:2]:
            raise ValueError("expected matching cross axes on both lanes")
        d,b,_,s0 = lanes[0]
        s1=lanes[1][3]
        axes[b,d,s1-s0]+=1
        expected[cid]=lanes
    if set(expected)!=set(range(24)) or set(axes)!=AXES or any(n!=1 for n in axes.values()):
        raise ValueError("manifest does not cover exact expected 24 cross cases")
    return expected

def write_plan(expected, out):
    # This file goes only to the scoreboard; the driver sees generated UVM
    # sequence items in campaign.sv, never either manifest or expected file.
    out.write_text("".join(" ".join(map(str,[cid,*expected[cid][0],*expected[cid][1]]))+"\n"
                           for cid in range(24)))

def check(expected, lines):
    observed=defaultdict(list)
    overlap=defaultdict(list)
    errors=[]
    last_cid=-1
    for line in lines:
        t=line.split()
        if not t or t[0] not in SIZES: continue
        try:
            kind=t[0]; values=list(map(int,t[1:]))
            if len(values)!=SIZES[kind] or values[0] not in expected:
                raise ValueError("malformed pin record")
            cid=values[0]
            if cid<last_cid:
                raise ValueError("case ordering regressed")
            last_cid=cid
            if kind=="OVERLAP": overlap[cid].append(values[1]); continue
            lane=values[1]
            if lane not in (0,1): raise ValueError("bad lane")
            observed[kind,cid,lane].append(tuple(values[2:]))
        except ValueError as exc:
            errors.append(f"{exc}: {line}")
    counts=Counter()
    accepted=[]
    for cid in range(24):
        failures=[]
        starts={}
        for lane in range(2):
            d,b,o,s=expected[cid][lane]
            accept=observed["ACCEPT",cid,lane]
            if len(accept)!=1 or accept[0][1:]!=(d,b,o):
                failures.append(f"lane {lane}: accepted command mismatch")
                continue
            t=accept[0][0]
            starts[lane]=t
            if observed["BLOCKED",cid,lane]!=[(t+1,1-d,1,15)]:
                failures.append(f"lane {lane}: busy rejection mismatch")
            expected_beats=[(t+1+j,d,o+j,(cid+1)*1024+lane*16+o+j if d else 0xA5000000 | ((cid+1)*1024+lane*16+o+j))
                            for j in range(b)]
            if observed["BEAT",cid,lane]!=expected_beats:
                failures.append(f"lane {lane}: beat order/data/address/direction/count mismatch")
            if observed["DONE",cid,lane]!=[(t+b,)]:
                failures.append(f"lane {lane}: completion mismatch")
            memory=[]
            for addr in range(16):
                val=(cid+1)*1024+lane*16+addr
                touched=o<=addr<o+b
                other=val | 0xA5000000
                memory.append((addr, other if touched and not d else val, val if touched and d else other))
            if observed["MEM",cid,lane]!=memory:
                failures.append(f"lane {lane}: full-bank readback mismatch")
        if len(starts)!=2:
            failures.append("missing accepted lane")
        else:
            skew=starts[1]-starts[0]
            if skew!=expected[cid][1][3]-expected[cid][0][3]:
                failures.append("command skew mismatch")
            busy0=set(range(starts[0]+1,starts[0]+1+expected[cid][0][1]))
            busy1=set(range(starts[1]+1,starts[1]+1+expected[cid][1][1]))
            if overlap[cid]!=sorted(busy0 & busy1):
                failures.append("busy overlap mismatch")
        if failures:
            errors.extend(f"case {cid} {f}" for f in failures)
        else:
            d,b,_,_=expected[cid][0]
            counts[b,d,starts[1]-starts[0]]+=1
            accepted.append(cid)
    if set(counts)!=AXES or any(v!=1 for v in counts.values()):
        errors.append("observed cross missing or duplicate")
    return {"ok":not errors,"verified_cases":len(accepted),"verified_lane_transfers":2*len(accepted),
            "observed_cross_bins":len(AXES & set(counts)),"required_cross_bins":24,
            "accepted_commands":sum(len(v) for (k,_,_),v in observed.items() if k=="ACCEPT"),
            "blocked_probes":sum(len(v) for (k,_,_),v in observed.items() if k=="BLOCKED"),
            "observed_beats":sum(len(v) for (k,_,_),v in observed.items() if k=="BEAT"),
            "observed_completions":sum(len(v) for (k,_,_),v in observed.items() if k=="DONE"),
            "observed_readback_words":2*sum(len(v) for (k,_,_),v in observed.items() if k=="MEM"),
            "observed_overlap_cycles":sum(map(len,overlap.values())),
            "observed_forward_nonzero_beats":sum(ev[1]==1 and ev[3]!=0 for (k,_,_),vs in observed.items() if k=="BEAT" for ev in vs),
            "observed_reverse_nonzero_beats":sum(ev[1]==0 and ev[3]!=0 for (k,_,_),vs in observed.items() if k=="BEAT" for ev in vs),
            "errors":errors}

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest",type=Path)
    parser.add_argument("--plan",type=Path)
    parser.add_argument("--trace",type=Path)
    parser.add_argument("--report",type=Path)
    args=parser.parse_args()
    expected=plan(json.loads(args.manifest.read_text()))
    if args.plan:
        write_plan(expected,args.plan)
        return 0
    if not args.trace or not args.report:
        parser.error("provide --plan or --trace with --report")
    result=check(expected,args.trace.read_text().splitlines())
    args.report.write_text(json.dumps(result,indent=2)+"\n")
    print(f"UVM pin oracle: {result['verified_cases']}/24 cases, {result['observed_cross_bins']}/24 independent bins, {result['accepted_commands']} accepts, {result['blocked_probes']} busy rejections")
    return 0 if result["ok"] else 1

if __name__=="__main__":
    raise SystemExit(main())
