#!/usr/bin/env python3
"""Reproduce issues #1/#2 at the actual CLI and validate supported replacements."""
from pathlib import Path
import json
import subprocess
import sys
import tempfile

BIN = Path(sys.argv[1]).resolve()
ROOT = Path(tempfile.mkdtemp(prefix="satya-issues-12-"))
passed = 0

def model(name, source):
    path = ROOT / (name + ".pss")
    path.write_text(source)
    return path

def cli(cmd, path, *args, ok=True):
    result = subprocess.run([str(BIN), cmd, str(path), *args],
                            text=True, capture_output=True, timeout=20)
    assert (result.returncode == 0) == ok, (result.args, result.returncode, result.stdout, result.stderr)
    return result.stdout + result.stderr

def gate(name):
    global passed
    passed += 1
    print("PASS", name)

try:
    original = model("d3_d4", """
package p {
  struct s { rand bit[15:0] addr; constraint c_struct { addr in [1..100]; } }
  component c_c {
    rand s txn;
    action bare_a { exec body {} }
    action or_a { constraint c_or { txn.addr == 1 || txn.addr == 100; } exec body {} }
    action t1 { activity { repeat (5) { do bare_a; } } }
    action t2 { activity { repeat (5) { do or_a; } } }
  }
}
""")
    seen = set()
    for seed in range(1, 33):
        for action, expected in [("t1", None), ("t2", {1, 100})]:
            sc = json.loads(cli("gen", original, "--action", action, "--backend", "json",
                                "--seed", str(seed), "--strict"))
            assert len(sc["steps"]) == 5 and sc["warnings"] == []
            for step in sc["steps"]:
                val = step["fields"]["txn.addr"]
                assert 1 <= val <= 100
                assert step["constraints"]["satisfied"] == step["constraints"]["total"]
                if expected:
                    assert val in expected, step
                    seen.add(val)
    assert seen == {1, 100}
    gate("D3 original component-struct range, 160 checks")
    gate("D4 original disjunction, 160 checks, both alternatives")

    impossible = model("impossible_or", """
component c { action a { rand int in [1..2] v;
    constraint v == 4 || v == 9; } }
""")
    assert "strict scenario failed" in cli("solve", impossible, "--action", "a", "--strict", ok=False)
    unsupported = model("unsupported_or", """
component c { action a { rand int x; rand int y;
    constraint x == 1 || y == 2; } }
""")
    output_file = ROOT / "bad.c"
    assert "strict scenario failed" in cli("gen", unsupported, "--action", "a", "--backend", "c",
                                           "--strict", "-o", str(output_file), ok=False)
    assert not output_file.exists()
    gate("unsatisfiable and unsupported disjunctions rejected by strict CLI")

    dotted = model("dotted", """
component addr_driver_c { action check_a { rand int addr; } }
component addr_env_c { addr_driver_c drv;
  action random_test { activity { repeat (200) { do drv.check_a; } } }
  action bad { activity { do missing.check_a; } } }
""")
    sc = json.loads(cli("gen", dotted, "--action", "random_test", "--backend", "json", "--strict"))
    assert len(sc["steps"]) == 200
    assert all(s["component"] == "addr_env_c.drv" and s["action"] == "check_a"
               and not s["unresolved"] for s in sc["steps"])
    assert "missing.check_a" in cli("solve", dotted, "--action", "bad", "--strict", ok=False)
    gate("D5 original dotted instance traversal, 200 exact instances plus bad path")

    d6 = model("immutable", """
component c {
  int unsigned cursor = 0;
  action sweep { rand bit[16] addr; constraint addr == cursor + 1;
                 exec body { cursor = cursor + 1; } }
  action test { activity { repeat (6) { do sweep; } } }
}
""")
    assert "illegal component mutation" in cli("solve", d6, "--action", "test", "--strict", ok=False)
    gate("D6 original target-side component mutation rejected")
    initialized = model("immutable_init", """
component c { int cursor = 7; action a { rand int addr; constraint addr == comp.cursor + 1; } }
""")
    for seed in (1, 7, 32):
        sc = json.loads(cli("gen", initialized, "--backend", "json", "--action", "a", "--strict", "--seed", str(seed)))
        assert sc["steps"][0]["fields"]["cursor"] == 7 and sc["steps"][0]["fields"]["addr"] == 8
    gate("constant declaration initializes immutable scalar and remains fixed")

    mutable = model("mutable", """
component pss_top {
  mutable int cursor = 0;
  action next_addr {
    rand int in [1..100] addr;
    constraint addr == comp.cursor + 1;
    exec post_solve { comp.cursor = comp.cursor + 1; }
  }
  action test { activity { repeat (6) { do next_addr; } } }
}
""")
    for seed in (1, 7, 32):
        sc = json.loads(cli("gen", mutable, "--backend", "json", "--action", "test", "--strict", "--seed", str(seed)))
        assert [s["fields"]["addr"] for s in sc["steps"]] == [1, 2, 3, 4, 5, 6]
        assert [s["fields"]["comp.cursor"] for s in sc["steps"]] == [0, 1, 2, 3, 4, 5]
    gate("D6 legal mutable solve-time sweep advances six values, resets per scenario")

    overflow = model("overflow", """
component c { mutable int cursor = 2147483647;
    action a { exec post_solve { comp.cursor = comp.cursor + 1; } } }
""")
    assert "out of range" in cli("solve", overflow, "--action", "a", "--strict", ok=False)
    race = model("race", """
component c { mutable int cursor;
    action a { exec post_solve { comp.cursor = comp.cursor + 1; } }
    action t { activity { parallel { do a; do a; } } } }
""")
    assert "sequential leaves" in cli("solve", race, "--action", "t", "--strict", ok=False)
    gate("mutable overflow and unsupported concurrent updates rejected")

    cov = model("coverage", """
component C {
  covergroup cg (int len, int m) {
    coverpoint len { label len_bin; bins small = [0..3]; bins large = [4..7]; }
    coverpoint m { label mode_bin; }
    cross len_bin, mode_bin { label len_x_mode; }
  }
  action a { activity { cover { repeat (3) { do b; } } } }
  action b { rand int len; rand int m; constraint len == 2; constraint m == 1; }
}
""")
    sc = json.loads(cli("gen", cov, "--action", "a", "--backend", "json", "--strict"))
    points = {p["name"]: p for p in sc["coverage"]}
    assert points["cg.len_bin"]["bins"] == {"hit": 1, "total": 2}, points
    assert points["cg.len_bin"]["values"] == [{"value": "2", "hits": 3}]
    assert points["cg.len_x_mode"]["values"] == [{"value": "2,1", "hits": 3}]
    assert all(p["evidence"] == "model_sample" for p in points.values())
    for verb, backend in [("solve", []), ("gen", ["--backend", "trace"])]:
        trace = cli(verb, cov, "--action", "a", "--strict", *backend)
        assert "Coverage" in trace and "bins 1/2" in trace and "cg.len_x_mode" in trace
    gate("D7 trace/JSON coverpoint counts, explicit bin counts, cross values")

    unknown = model("unknown", """
component c { action a { rand int mode;
  constraint ghost.prev.mode == 2;
  constraint ghost.next.mode != 1;
  constraint ghost.flag -> mode == 3; } }
""")
    trace = cli("solve", unknown, "--action", "a", "--strict", ok=False)
    assert trace.count("not evaluated:") == 3 and "3/3 satisfied" not in trace, trace
    unknown_json = json.loads(cli("gen", unknown, "--action", "a", "--backend", "json"))
    assert len(unknown_json["steps"][0]["unevaluated_constraints"]) == 3
    assert unknown_json["steps"][0]["constraints"] == {"satisfied": 0, "total": 0}
    assert not unknown_json["steps"][0]["unsatisfied_constraints"]
    gate("unknown state paths and implication are not counted satisfied")

    bad_exec = model("bad_exec", "component c { action a { exec invented { } } }")
    assert "unrecognized exec kind" in cli("check", bad_exec, ok=False)
    legacy_init = model("legacy_init", "component c { int x; exec init { x = 7; } action a {} }")
    assert "init_down/init_up" in cli("check", legacy_init, ok=False)
    legal_init = model("init_up", """
component c { int x; exec init_up { x = 7; } action a { rand int y; constraint y == comp.x; } }
""")
    sc = json.loads(cli("gen", legal_init, "--action", "a", "--backend", "json", "--strict"))
    assert sc["steps"][0]["fields"]["y"] == 7
    gate("unknown exec and legacy init diagnosed; legal init_up checked")

    lifecycle = model("life", '''
import std_pkg::*;
component pss_top {
  exec run_start { message(NONE, "phase-component-start"); }
  exec run_end { message(NONE, "phase-component-end"); }
  action test {
    int x;
    exec run_start { x = 1; message(NONE, "phase-start-1:%d", x); }
    exec run_start C = """puts("phase-start-2");""";
    exec body C = """printf("phase-body:%lld\\n", (long long)self->x);""";
    exec run_end { x = 2; message(NONE, "phase-end-1:%d", x); }
    exec run_end C = """puts("phase-end-2");""";
  }
}
''')
    assert "target lifecycle" in cli("check", lifecycle)
    trace = cli("solve", lifecycle, "--action", "test", "--strict", ok=False)
    assert "target lifecycle" in trace and "phase-start-1" not in trace
    assert "runtime unsupported" in cli("run", lifecycle, "--action", "test", ok=False)
    assert "unsupported target lifecycle" in cli("gen", lifecycle, "--backend", "uvm", "--action", "test", ok=False)
    generated = ROOT / "life.c"
    executable = ROOT / "life"
    cli("gen", lifecycle, "--backend", "c", "--action", "test", "--strict", "-o", str(generated))
    subprocess.run(["cc", "-std=c11", str(generated), "-o", str(executable)], check=True, timeout=20)
    result = subprocess.run([str(executable)], capture_output=True, text=True, check=True, timeout=20)
    phases = [line for line in result.stdout.splitlines() if line.startswith("phase-")]
    assert phases == ["phase-component-start", "phase-start-1:1", "phase-start-2", "phase-body:1",
                      "phase-component-end", "phase-end-1:2", "phase-end-2"], phases
    gate("run_start/end in real generated C executable, correct ordered phase markers")

    original_lifecycle = model("orig_life", "component c { action a { int x; exec run_start { x = 1; } exec run_end { x = 2; } } }")
    assert "target lifecycle" in cli("check", original_lifecycle)
    original_c = ROOT / "original.c"
    cli("gen", original_lifecycle, "--backend", "c", "--action", "a", "--strict", "-o", str(original_c))
    subprocess.run(["cc", "-std=c11", str(original_c), "-o", str(executable)], check=True, timeout=20)
    original_result = subprocess.run([str(executable)], capture_output=True, text=True, check=True, timeout=20)
    assert "x = 1" in original_result.stdout
    unsupported_lifecycle = model("unsupported_life", "component c { action a { int x; exec run_start { x = 1 + 2; } } }")
    assert "constant int field assignments only" in cli("gen", unsupported_lifecycle,
        "--backend", "c", "--action", "a", ok=False)
    multi = model("multi_life", '''
component c { action a { exec run_start C = """puts("start");"""; exec body {} }
              action t { activity { repeat (2) { do a; } } } }
''')
    assert "single root leaf" in cli("gen", multi, "--backend", "c", "--action", "t", ok=False)
    gate("original lifecycle field assignments execute; unsupported expressions/multi-step lifecycle rejected")
finally:
    import shutil
    shutil.rmtree(ROOT)
print(f"TOTAL: {passed} issue #1/#2 gates passed")
