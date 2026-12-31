"""End-to-end campaign checks, using only Python 3, Satya and a POSIX cc."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
DEMO = ROOT / "examples/campaign"
BIN = Path(os.getenv("SATYA_BIN", ROOT / "target/release/satya")).resolve()
AXES = ["--axis", "move_dma.beats=bins", "--axis", "move_dma.write_en=edges"]


class Campaign(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.work = Path(work.name)

    def invoke(self, *args, ok=True):
        proc = subprocess.run(args, cwd=self.work, capture_output=True, text=True, timeout=20)
        self.assertEqual(proc.returncode == 0, ok, (args, proc.stdout, proc.stderr))
        return proc

    def generate(self, name, model, *args, ok=True):
        if isinstance(model, str):
            src = self.work / (name + ".pss")
            src.write_text(model)
            model = src
        self.invoke(BIN, "campaign", model, *args, "-o", name, ok=ok)
        return self.work / name

    def build(self, suite, driver=DEMO / "dma_host.c", pin=False):
        if isinstance(driver, str):
            path = self.work / "driver.c"
            path.write_text(driver)
            driver = path
        binary = suite / "run"
        self.invoke(os.getenv("CC", "cc"), "-std=c11", "-pthread", "-Wall", "-Wextra", "-Werror",
                    *(["-DSATYA_PIN_CORES"] if pin else []), "-I", suite,
                    suite / "campaign.c", driver, "-o", binary)
        return binary

    def test_cross_relocation_coverage_and_replay(self):
        path = self.generate("two", DEMO / "dma.psf", *AXES, "--skew-us", "-2,0,2")
        suite = Path(shutil.move(path, self.work / "relocated"))
        data = json.loads((suite / "manifest.json").read_text())
        self.assertEqual((data["planned"], data["requested"]), (24, 24))
        self.assertTrue(any(c["origin"] == "directed" for c in data["cases"]))
        self.assertEqual({(c["goal"]["move_dma.beats"], c["goal"]["move_dma.write_en"], c["skew_us"])
                          for c in data["cases"]}, {(a, b, s) for a in (1, 2, 15, 16)
                                                    for b in (0, 1) for s in (-2, 0, 2)})
        for case in data["cases"]:
            skew = case["skew_us"]
            self.assertEqual([a["delay_us"] for a in case["launch"]], [0, max(-skew, 0), max(skew, 0), 0])
            for st in case["scenario"]["steps"][1:3]:
                for key, value in case["goal"].items():
                    self.assertEqual(st["fields"][key.split(".")[1]], value)
        pin = sys.platform == "linux" and len(os.sched_getaffinity(0)) >= 2
        exe = self.build(suite, pin=pin)
        trace = self.invoke(exe).stdout
        events = [json.loads(line) for line in trace.splitlines()]
        if pin:
            for n in range(24):
                cpus = {e["cpu"] for e in events if e["case"] == n and e.get("action") == "move_dma"}
                self.assertEqual(len(cpus), 2)
        coverage = [sys.executable, suite / "coverage.py", suite / "manifest.json"]
        log = suite / "run.jsonl"
        log.write_text(trace)
        self.invoke(*coverage, log, "-o", "full")
        full = json.loads((self.work / "full/coverage.json").read_text())
        cross = full["model_samples_for_completed_cases"]["transfers.cross(beats,write_en)"]
        self.assertEqual(cross, {f"{a},{b}": 6 for a in (1, 2, 15, 16) for b in (0, 1)})
        # Lose one case, corrupt another, and retain only a completion tag for a third.
        events[2]["fields"]["beats"] = 81
        log.write_text("".join(json.dumps(e)+"\n" for e in events
                               if e["case"] != 5 and (e["case"] != 11 or e["event"] == "covered")))
        self.invoke(*coverage, log, "-o", "partial", ok=False)
        pending = json.loads((self.work / "partial/coverage.json").read_text())
        self.assertEqual(pending["pending"], [0, 5, 11])
        self.invoke(*coverage, log, "--fill", exe, "-o", "filled")
        self.assertEqual({p.name for p in (self.work / "filled").glob("*.jsonl")},
                         {"case_0.jsonl", "case_5.jsonl", "case_11.jsonl"})

    def test_ip_derivative_and_reproducibility(self):
        cases = [self.generate(x, DEMO / "ip.psf", *AXES, "--seed", "13") for x in ["a", "b"]]
        for f in ("campaign.c", "campaign.sv", "manifest.json"):
            self.assertEqual((cases[0] / f).read_bytes(), (cases[1] / f).read_bytes())
        data = json.loads((cases[0] / "manifest.json").read_text())
        self.assertEqual(data["planned"], 8)
        # Every legal sample covers one Boolean value, the other needs a directed solve.
        sample = self.generate("boolean", DEMO / "ip.psf", "--axis", "move_dma.write_en=edges", "--tries", "1")
        boolean = json.loads((sample / "manifest.json").read_text())
        self.assertCountEqual([c["origin"] for c in boolean["cases"]], ["sample", "directed"])
        self.assertEqual(self.invoke(self.build(cases[0])).stdout.count('"covered"'), 8)
        self.invoke(BIN, "campaign", DEMO / "ip.psf", "-o", cases[0], ok=False)

    def test_reusable_package_bins(self):
        suite = self.generate("shared", """
            package shared {
              covergroup sizes(int len) {
                bytes: coverpoint len { bins tiny = [1..2]; bins max = [8]; }
              }
            }
            component pss_top {
              import shared::*;
              action ship { rand int in [1..8] n; sizes port(.len(n)); }
              action test { activity { do ship; } }
            }""", "--axis", "ship.n=bins")
        data = json.loads((suite / "manifest.json").read_text())
        self.assertEqual(data["planned"], 3)
        self.assertEqual({case["scenario"]["steps"][0]["fields"]["n"]
                          for case in data["cases"]}, {1, 2, 8})

    def test_independent_occurrences(self):
        suite = self.generate("independent", DEMO / "dma.psf",
                              "--axis", "move_dma[0].beats=1,16", "--axis", "move_dma[1].beats=2,15",
                              "--axis", "move_dma[0].write_en=1", "--axis", "move_dma[1].write_en=0")
        data = json.loads((suite / "manifest.json").read_text())
        pairs = set()
        for case in data["cases"]:
            a, b = [s["fields"] for s in case["scenario"]["steps"][1:3]]
            pairs.add((a["beats"], b["beats"]))
            self.assertEqual((a["write_en"], b["write_en"]), (1, 0))
        self.assertEqual(pairs, {(1, 2), (1, 15), (16, 2), (16, 15)})
        self.assertEqual(self.invoke(self.build(suite)).stdout.count('"covered"'), 4)
        unused = self.generate("unused", DEMO / "dma.psf", "--axis", "move_dma[2].beats=4", ok=False)
        self.assertFalse((unused / "campaign.c").exists())

    def test_joint_handle_constraints(self):
        model = """component pss_top {
            action emit { rand bit[4] val; }
            action test {
                emit a, b, c;
                constraint { a.val < b.val; b.val < c.val; }
                activity { parallel { a; b; } c; }
            }
        }"""
        suite = self.generate("ordered", model, "--axis", "emit[0].val=13",
                              "--axis", "emit[1].val=14", "--skew-us", "-1,0,1")
        data = json.loads((suite / "manifest.json").read_text())
        self.assertEqual(data["planned"], 3)
        for case in data["cases"]:
            self.assertEqual([s["fields"]["val"] for s in case["scenario"]["steps"]], [13, 14, 15])
        rejected = self.generate("reverse", model, "--axis", "emit[0].val=13",
                                 "--axis", "emit[1].val=5", ok=False)
        self.assertFalse((rejected / "campaign.c").exists())
        self.assertEqual(json.loads((rejected / "manifest.json").read_text())["planned"], 0)

    def test_multi_step_overlap_and_join(self):
        suite = self.generate("lanes", """
            component pss_top {
              action A {} action B {} action C {} action D {}
              action pair_a {activity { do A; do B; }}
              action test {activity { parallel { do pair_a; do C; } do D; }}
            }""", "--skew-us", "10")
        # A and C must rendezvous. A and B must execute on the same thread.
        exe = self.build(suite, """
            #define _POSIX_C_SOURCE 200809L
            #include "satya_campaign.h"
            #include <pthread.h>
            #include <stdatomic.h>
            #include <time.h>
            static _Atomic unsigned mask;
            static pthread_t first;
            int satya_execute(const satya_case *t, const satya_step *s) {
              (void)t;
              if (s->index==0 || s->index==2) {
                if (s->index==0) first=pthread_self();
                atomic_fetch_or(&mask,1u<<s->index);
                for (int i=0;i<1000;++i) {
                  if ((mask & 5)==5) return 0;
                  nanosleep(&(struct timespec){0,1000000},NULL);
                }
                return 1;
              }
              if (s->index==1) {
                if (!pthread_equal(first,pthread_self()) || mask!=5) return 2;
                atomic_fetch_or(&mask,2);
                return 0;
              }
              return mask!=7;
            }
        """)
        self.assertIn('"covered"', self.invoke(exe).stdout)

    def test_failed_driver_blocks_continuation_and_credit(self):
        suite = self.generate("bad", DEMO / "dma.psf")
        exe = self.build(suite, """
            #include "satya_campaign.h"
            int satya_execute(const satya_case *t, const satya_step *s) {
                (void)t;
                return s->index==1 ? 42 : 0;
            }
        """)
        proc = self.invoke(exe, ok=False)
        self.assertIn('"rc":42', proc.stdout)
        self.assertNotIn('check_dma', proc.stdout)
        self.assertNotIn('"covered"', proc.stdout)
        self.invoke(sys.executable, suite / "coverage.py", suite / "manifest.json",
                    "--fill", exe, "-o", "failed", ok=False)
        self.invoke(exe, "1", ok=False)

    def test_impossible_absent_and_unknown(self):
        model = """component pss_top {
            action send { rand bit[4] x; constraint x < 4; }
            action unused { rand bit[4] y; }
            action test { activity { do send; } }
        }"""
        suite = self.generate("partial", model, "--axis", "send.x=0,1,4,128", ok=False)
        data = json.loads((suite / "manifest.json").read_text())
        self.assertEqual(data["planned"], 2)
        self.assertEqual([m["goal"]["send.x"] for m in data["unfilled"]], [4, 128])
        for i, args in enumerate([["--axis", "unused.y=1"], ["--axis", "missing.y=1"],
                                  ["--skew-us", "2"], ["--tries", "0"], ["--seed", "-1"],
                                  ["--axis", "send.x=0", "--axis", "send.x=2"]]):
            path = self.generate(str(i), model, *args, ok=False)
            self.assertFalse((path / "campaign.c").exists())

    def test_bounded_expansion(self):
        bounded = """component pss_top {
          action test { rand int in [1..16] x; rand bit[8] y; }
        }"""
        path = self.generate("edges", bounded, "--axis", "test.x=edges")
        cases = json.loads((path / "manifest.json").read_text())["cases"]
        self.assertEqual([c["goal"]["test.x"] for c in cases], [1, 2, 15, 16])
        self.generate("not_bins", bounded, "--axis", "test.x=bins", ok=False)
        self.generate("large", bounded, "--axis", "test.x=edges",
                      "--axis", "test.y=" + ",".join(map(str, range(256))),
                      "--skew-us", "0,1,2,3,4", ok=False)

    def test_unsafe_schedules(self):
        model = """resource r {} component pss_top {
          pool [1] r pool_r; bind pool_r *;
          action A {lock r x;} action B {share r x;} action C {}
          action test {activity { BODY }}
        }"""
        for i, body in enumerate(["parallel { do A; do B; }", "parallel {do A; do A;}",
                                  "parallel join_none {do A; do C;} do B;",
                                  "parallel {parallel {do C; do C;} do A;}",
                                  "do missing;", "do C; repeat(unknown) do A;",
                                  "do C; if (unknown) { do A; }"]):
            path = self.generate(str(i), model.replace("BODY", body), ok=False)
            self.assertFalse((path / "campaign.c").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
