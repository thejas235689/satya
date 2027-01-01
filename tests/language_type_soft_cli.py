#!/usr/bin/env python3
"""Independent CLI evidence for bounded PSS 3.1 numeric/enum/soft behavior."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

BIN = Path(sys.argv[1]).resolve()
passed = 0

def gate(label):
    global passed
    passed += 1
    print("PASS", label)

with tempfile.TemporaryDirectory(prefix="satya-types-") as tmp:
    root = Path(tmp)
    def model(name, content):
        path = root / (name + ".pss")
        path.write_text(content)
        return path

    def cli(verb, src, *args, ok=True):
        proc = subprocess.run([str(BIN), verb, str(src), *args], capture_output=True, text=True, timeout=30)
        assert (proc.returncode == 0) == ok, (src, args, proc.returncode, proc.stdout, proc.stderr)
        return proc.stdout if ok else proc.stdout + proc.stderr

    def solve(src, action="a", seed=3):
        return json.loads(cli("gen", src, "--backend", "json", "--action", action, "--strict", "--seed", str(seed)))

    def values(src, action="a", seed=3):
        sc = solve(src, action, seed)
        assert sc["warnings"] == [], sc
        assert len(sc["steps"]) == 1 and not sc["steps"][0]["unresolved"], sc
        return sc["steps"][0]["fields"]

    # Exact baseline signed literal and cast regressions, including negative
    # requests on a plain unsized signed random integer.
    src = model("casts", """
component pss_top {
 action a {
   rand int x; rand bool b; rand int c; rand int d;
   constraint x == (int[8])255;
   constraint b == (bool)2;
   constraint c == 8'shFF;
   constraint d == 4'sd12;
 }
}
""")
    for seed in (1, 3, 19):
        assert values(src, seed=seed) == {"x": -1, "b": 1, "c": -1, "d": -4}
    gate("original signed cast/literal reproduction, three deterministic seeds")

    # Independent Python bit-pattern oracle for hundreds of signed and
    # unsigned explicit target conversions, with positive/negative boundaries.
    # Use declaration initialization (constant evaluation), exec solve-time
    # assignments, and actual JSON CLI output rather than internal functions.
    decls = []
    statements = []
    expected = {}
    for width in (1, 2, 4, 8, 16, 32, 63, 64):
        inputs = [-257, -129, -128, -17, -1, 0, 1, 2, 7, 15, 127, 128, 255, 256, 511, 65535, 2147483647]
        for signed in (False, True):
            for number in inputs:
                raw = number & ((1 << width) - 1)
                result = raw - (1 << width) if signed and raw >= (1 << (width - 1)) else raw
                name = f"v{len(expected)}"
                expected[name] = result
                target = "int" if signed else "bit"
                expr = f"({target}[{width}])({number})"
                if len(expected) % 2:
                    decls.append(f"{target}[64] {name} = {expr};")
                else:
                    decls.append(f"{target}[64] {name};")
                    statements.append(f"{name} = {expr};")
    src = model("oracle", "component pss_top { action a { " + "\n".join(decls)
                + "exec post_solve { " + "\n".join(statements) + "} } }")
    actual = values(src)
    assert actual == expected, [(k, v, actual.get(k)) for k,v in expected.items() if v != actual.get(k)][:15]
    gate(f"Python integer conversion oracle: {len(expected)} assignments across eight widths and two signs")

    src = model("aliases_scalar", """
typedef bit[8] u8_t;
component pss_top {
 action a {
  int t; int f; int n; bool yes; bool no; int grouped;
  int q=8; int alias_value; int from_bool;
  exec post_solve {
    t=(int)3.75; f=(int)-3.75; n=(int[8])255;
    yes=(bool)-2; no=(bool)0.0; from_bool=(int)true;
    alias_value=(u8_t)300;
    grouped=(q)-1;
  }
 }
}
""")
    fields = values(src)
    wanted = {"t": 3, "f": -3, "n": -1, "yes": 1, "no": 0, "from_bool": 1,
              "alias_value": 44, "grouped": 7, "q": 8}
    assert fields == wanted, fields
    gate("typedef, Boolean and float-literal truncation casts; parenthesized subtraction")

    src = model("literals", """
component pss_top {
 action a {
  int a0=8'shFF; int a1=4'sd12; int a2=8'sb10000000;
  int a3=6'so77; int a4=8 'sh FF; int a5=4'hFF;
  int a6=077; int a7='sd10; int a8=8'sh7F; int a9=8'shF;
  int compat=16'sH_FF;
  bit[64] all_ones=64'hFFFFFFFFFFFFFFFF;
 }
}
""")
    fields = values(src)
    assert fields == {"a0": -1, "a1": -4, "a2": -128, "a3": -1, "a4": -1, "a5": 15,
                      "a6": 63, "a7": 10, "a8": 127, "a9": -1, "compat": -1, "all_ones": 2**64-1}, fields
    for bad in ("0'hF", "65'b1", "08", "8'sF", "8'b102", "8'h"):
        src = model("bad_literal", f"component pss_top {{ action a {{ int x={bad}; }} }}")
        cli("check", src, ok=False)
    gate("signed/unsigned bases, whitespace, octal, full-width bits and six malformed/out-of-subset literals and leading-separator compatibility")

    src = model("runtime", """
import std_pkg::*;
component pss_top {
 action a {
  int result; bool truth; bit[8] value; int numeric;
  exec body {
   result=(int[8])255; truth=(bool)2; value=(bit[8])-1; numeric=(int)truth;
   message(NONE, "@@PSS-TRACE result=%d value=%d numeric=%d", result,value,numeric);
  }
 }
}
""")
    trace = cli("run", src, "--action", "a")
    assert "@@PSS-TRACE result=-1 value=255 numeric=1" in trace, trace
    gate("native portable runtime actually evaluates integer/Boolean casts")

    src = model("unknown_cast", "component pss_top { action a { rand int x; constraint x == (bogus_t)7; } }")
    diagnostic = cli("solve", src, "--action", "a", "--strict", ok=False)
    assert "not evaluated" in diagnostic and "bogus_t" in diagnostic, diagnostic
    src = model("unknown_cast_exec", "component pss_top { action a { int x; exec post_solve { x=(bogus_t)7; } } }")
    assert "unevaluated cast" in cli("solve", src, "--action", "a", "--strict", ok=False)
    gate("unknown cast target fails strict solve and solve-time execution")

    src = model("enum", """
enum low_e : bit[3] { SAME = 1, NEXT =2 };
enum high_e : bit[5] { SAME = 17, NEXT =18 };
enum signed_e : int[6] { NEG=-3, FOLLOW };
component pss_top {
 action a {
   rand low_e lo; rand high_e hi; rand low_e contextual; rand high_e ctx_hi;
   rand signed_e neg; int width; int negative_width; int converted;
   constraint lo == low_e::SAME;
   constraint hi == high_e::SAME;
   constraint contextual == SAME;
   constraint ctx_hi in [NEXT];
   constraint neg == (signed_e)61;
   exec post_solve {
       width = sizeof_s<high_e>::nbits;
       negative_width = sizeof_s<signed_e>::nbits;
       converted = (int)neg;
   }
 }
}
""")
    for seed in (1,3,19):
        assert values(src, seed=seed) == {"lo":1,"hi":17,"contextual":1,"ctx_hi":18,
            "neg":-3,"width":5,"negative_width":6,"converted":-3}
    gate("exact qualified and direct expected-type enum lookup, sparse signed base and sizeof")

    src = model("package_enum", """
package p {
 enum route_e : bit[4] { L=7,R=13 };
}
component pss_top {
 action a {
    rand p::route_e route; int width;
    constraint route == p::route_e::R;
    exec post_solve { width=sizeof_s<p::route_e>::nbits; }
 }
}
""")
    assert values(src) == {"route":13,"width":4}
    for bad in ("enum e:bool { A };","enum e:bit[0] { A };","enum e:bit[65] { A };",
                "enum e:bit[3] { A=-1 };","enum e:bit[3] { A=7, B };","enum e:int[3] { A=4 };",
                "enum e:int[4] { A=1,B=1 };"):
        src = model("bad_enum", bad+" component c { action a {} }")
        cli("check",src,ok=False)
    gate("package-qualified enum and seven invalid base/range/duplicate declarations")

    src = model("enum_wrong_scope", """
enum a_e : bit[4] { ITEM=1 }; enum b_e : bit[4] { ITEM=2 };
component pss_top { action a { rand a_e x; constraint x == ghost_e::ITEM; } }
""")
    assert "not evaluated" in cli("solve",src,"--action","a","--strict",ok=False)
    gate("unknown qualifier must not borrow another enum's item")

    src=model("soft", """
component pss_top {
 action a {
  rand int in [0..10] x,y,z;
  constraint prefs { soft x == 1; soft x == 7; soft y == 4; soft z == 9; }
  constraint z == 3;
 }
}
""")
    for seed in (1,3,19):
        step=solve(src,seed=seed)["steps"][0]
        assert step["fields"] == {"x":7,"y":4,"z":3}, step
        assert step["soft_preferences"] == {"retained":2,"total":4,"method":"bounded_seeded_search"}
    gate("legal mixed hard/soft block, later priority and independent preferences retained")

    src=model("struct_soft", """
struct request_s { rand int in [0..10] v; rand int in [0..10] w;
 constraint c { soft v == 2; soft w == 6; }
}
component pss_top {
 action a { rand request_s req; constraint c { soft req.v == 8; } }
}
""")
    step=solve(src)["steps"][0]
    assert step["fields"] == {"req.v":8,"req.w":6}, step
    assert step["soft_preferences"]["retained"] == 2 and step["soft_preferences"]["total"] == 3
    gate("containing action soft priority over subattribute, independent struct preference retained")

    src=model("inline_soft", """
component pss_top {
 action leaf { rand int in [0..10] x,y; constraint c { soft x==1; soft y==4; } }
 action a { activity { do leaf with { soft x==7; } } }
}
""")
    step=solve(src)["steps"][0]
    assert step["fields"] == {"x":7,"y":4},step
    assert step["soft_preferences"]["retained"] == 2 and step["soft_preferences"]["total"] == 3
    gate("inline with-clause soft has highest priority")

    src=model("hard_conflict", """
component pss_top { action a { rand int in [0..3] x; constraint c { x==1; x==2; soft x==3; } } }
""")
    assert "strict scenario failed" in cli("solve",src,"--action","a","--strict",ok=False)
    src=model("nested_soft", """
component pss_top { action a { rand int x; rand int y;
 constraint c { if(x==0) { soft y==9; } } } }
""")
    assert "nested conditional/iterative soft" in cli("solve",src,"--action","a","--strict",ok=False)
    gate("hard contradiction and unsupported nested soft fail closed")

print(f"TOTAL: {passed} bounded language CLI gates passed")
