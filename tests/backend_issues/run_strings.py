#!/usr/bin/env python3
"""Independent byte/typed-value oracle for issue #3 (actual Satya CLI and C)."""
import json
import pathlib
import os
import re
import subprocess
import sys
import tempfile

fixture = pathlib.Path(__file__).resolve().parent
satya = pathlib.Path(sys.argv[1]).resolve()
expected = {
    "msg": 'he said "hi" and\\path',
    "escaped": "bell\a back\b form\f line\n cr\r tab\t vertical\v octalA nul\0Z latinÿ? '",
    "empty": "",
    "dynamic": "ready",
}
def gen(model, action, backend):
    return subprocess.check_output([satya, "gen", model, "--action", action, "--backend", backend, "--seed", "7"])

model = fixture / "strings.pss"
scenario = json.loads(gen(model, "strings_top", "json"))
assert len(scenario["steps"]) == 2, scenario
for step in scenario["steps"]:
    assert step["strings"] == expected
    assert expected.keys().isdisjoint(step["fields"])
    assert 1 <= step["fields"]["digit"] <= 9

trace = subprocess.check_output([satya, "solve", model, "--action", "strings_top", "--seed", "7"], text=True)
string_lines = [ln.split("strings: ", 1)[1] for ln in trace.splitlines() if "strings: " in ln]
assert len(string_lines) == 2
decoder = json.JSONDecoder()
for line in string_lines:
    observed = {}
    while line:
        match = re.match(r"(\w+) = ", line)
        assert match, repr(line)
        value, end = decoder.raw_decode(line[match.end():])
        observed[match.group(1)] = value
        line = line[match.end()+end:].lstrip()
    assert observed == expected

with tempfile.TemporaryDirectory() as tmp:
    tmp = pathlib.Path(tmp)
    source, exe = tmp / "generated.c", tmp / "generated"
    c = gen(model, "strings_top", "c")
    assert b"const char * msg;" in c
    assert b"{{msg}}" not in c and b"long long)self->msg" not in c
    source.write_bytes(c)
    subprocess.run([os.environ.get("CC", "cc"), "-std=c99", "-Wall", "-Wextra", "-Werror", source, "-o", exe], check=True)
    out = subprocess.check_output([exe])
    for key, value in expected.items():
        # Exact bytes, including UTF-8 and trailing bytes beyond the NUL.
        assert out.count(("    " + key + " = " + value + "\n").encode()) == 2, repr(out)
    # Independent target-code output, not merely generated field logging.
    assert out.count((expected["msg"] + "\n").encode()) == 4
    assert out.count(b"ready\n") == 4
    nested = tmp / "nested.pss"
    nested.write_text(r'''struct status_s {
  rand bit enabled; rand string label;
  constraint { if (enabled) { label == "awake"; } else { label == "asleep"; } }
};
component pss_top {
  action a { rand status_s status; exec body C = """ puts({{status.label}}); """; };
  action top { activity { repeat (8) { do a; } } };
};''')
    steps = json.loads(gen(nested, "top", "json"))["steps"]
    labels = [step["strings"]["status.label"] for step in steps]
    assert set(labels) == {"awake", "asleep"}, labels
    for step, label in zip(steps, labels):
        assert label == ("awake" if step["fields"]["status.enabled"] else "asleep")
    source.write_bytes(gen(nested, "top", "c"))
    subprocess.run([os.environ.get("CC", "cc"), "-std=c99", "-Wall", "-Wextra", "-Werror", source, "-o", exe], check=True)
    out = subprocess.check_output([exe]).decode()
    assert re.findall(r"    status.label = (awake|asleep)", out) == labels
    assert re.findall(r"^(awake|asleep)$", out, flags=re.M) == labels
    bad = tmp / "bad.pss"
    bad.write_text('component c { action a { string msg = "ok"; exec body C = """ puts({{missing}}); """; }; };')
    result = subprocess.run([satya, "gen", bad, "--action", "a", "--backend", "c"], capture_output=True)
    assert result.returncode != 0 and b"unsupported C action-template expression" in result.stderr
    assert b"puts(" not in result.stdout
print("SATYA_STRING_BACKENDS_PASS: JSON, escaped trace, repeated C target execution, exact NUL/control/UTF-8 bytes, unknown-template rejection")
