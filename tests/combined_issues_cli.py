#!/usr/bin/env python3
"""Independent cross-feature gates for the exact issues #1–5 integration."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

satya = Path(sys.argv[1]).resolve()
root = Path(__file__).resolve().parents[1]
def call(*args, success=True):
    proc = subprocess.run([satya, *args], capture_output=True, text=True, timeout=30)
    assert (proc.returncode == 0) == success, (proc.args, proc.returncode, proc.stdout, proc.stderr)
    return proc
def gen(model, action, backend="json", strict=True):
    args = ["gen", model, "--action", action, "--backend", backend, "--seed", "7"]
    if strict: args.append("--strict")
    return call(*args).stdout

with tempfile.TemporaryDirectory(prefix="satya-combined-") as tmp:
    tmp = Path(tmp)
    cfile, executable = tmp / "test.c", tmp / "test"
    def native_c(model, action):
        cfile.write_text(gen(model, action, "c"))
        subprocess.run([os.environ.get("CC", "cc"), "-std=c99", "-Wall", "-Wextra", "-Werror", cfile, "-o", executable], check=True)
        return subprocess.check_output([executable], text=True)

    # Actual target lifecycle must wrap the same action storage initialized
    # with solved string data; neither peer implementation may discard the other.
    life = tmp / "life.pss"
    life.write_text(r'''component pss_top {
      action a {
        int x;
        string msg = "he said \"hi\"";
        exec run_start { x = 1; message(NONE, "start:%d", x); }
        exec body C = """ puts({{msg}}); printf("body:%lld\n", (long long)self->x); """;
        exec run_end { x = 2; message(NONE, "end:%d", x); }
      }
    };''')
    out = native_c(life, "a")
    assert [line for line in out.splitlines() if line.startswith(("start:", "body:", "end:", "he said"))] == [
        "start:1", 'he said "hi"', "body:1", "end:2"], out
    print("PASS cross-feature C lifecycle + actual solved string substitution")

    # Mutable component keys are diagnostic scenario values, not fields of
    # an action C struct. The planned address stimulus must compile and replay.
    mutable = tmp / "mutable.pss"
    mutable.write_text('''component pss_top {
      mutable int cursor = 0;
      action next_addr {
        rand int in [1..100] addr; constraint addr == comp.cursor + 1;
        exec post_solve { comp.cursor = comp.cursor + 1; }
      }
      action test { activity { repeat (6) { do next_addr; } } }
    };''')
    plan = json.loads(gen(mutable, "test"))
    assert [s["fields"]["comp.cursor"] for s in plan["steps"]] == list(range(6))
    assert [s["fields"]["addr"] for s in plan["steps"]] == list(range(1, 7))
    out = native_c(mutable, "test")
    assert [int(n) for n in re.findall(r"^    addr = (\d+)$", out, re.M)] == list(range(1, 7)), out
    assert not re.search(r"\bs\d+\.cursor\s*=", cfile.read_text())
    print("PASS mutable solve-time state -> real generated C stimulus replay")

    # Original invalid state syntax must fail; legal flow inserts power_up
    # before every dependent read group and keeps the same pool identity.
    state = root / "examples/state/power_transition.pss"
    plan = json.loads(gen(state, "reg_stress_test"))
    steps = plan["steps"]
    assert [step["action"] for step in steps] == ["power_up"] + ["reg_access"] * 5
    assert steps[0]["fields"]["curr.mode"] == 0 and steps[0]["fields"]["next.mode"] == 2
    assert steps[0]["fields"]["next.prev.mode"] == 0
    assert all(step["fields"]["pwr.mode"] == 2 and step["fields"]["offset"] == 12 for step in steps[1:])
    assert all(flow["pool"] == "pwr_pool" and flow["object"] == 0 for step in steps for flow in step["flow"])
    assert all(not step["unresolved"] for step in steps) and not plan["warnings"]
    invalid = tmp / "legacy.pss"
    invalid.write_text('''state st { rand int mode; };
      component pss_top { pool st p; bind p *;
        exec init { p.mode = 0; }
        action bad { inout st v; constraint v.prev.mode == 0; constraint v.next.mode == 1; }
      };''')
    bad = call("solve", invalid, "--action", "bad", "--strict", success=False)
    assert "init_down/init_up" in bad.stderr, (bad.stdout, bad.stderr)
    print("PASS legal state-flow action insertion + original invalid state syntax rejection")

    # Bounded mutable and state planners have distinct transactional proof
    # assumptions. Until specifically combined, reject mixing before a state
    # initialization, transition or coverage sample can be published.
    mixed = tmp / "mixed.pss"
    mixed.write_text('''state st { rand bit[4] mode; constraint initial -> mode == 0; }
      component pss_top { mutable int cursor = 0; pool st rail; bind rail *;
        action write { output st next; constraint next.mode == 4; }
      };''')
    bad = call("solve", mixed, "--action", "write", "--strict", success=False)
    assert "unsupported mixed mutable component and state-object planning" in bad.stdout + bad.stderr
    rejected = json.loads(gen(mixed, "write", strict=False))
    assert len(rejected["steps"]) == 1 and rejected["steps"][0]["unresolved"]
    assert not rejected["steps"][0]["flow"], rejected
    print("PASS unsupported cross-planner state ownership rejected without fabricated flow")

print("TOTAL: 4 integrated issue gates passed")
