"""Independent native execution regressions for goal-directed checked-case selection."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / "tools/campaign_goal_fill.py"
DEMO = ROOT / "examples/campaign"
BIN = Path(os.getenv("SATYA_BIN", ROOT / "target/release/satya")).resolve()
POINT = "transfers.cross(beats,write_en)"
TARGET = "dma-reference-build-1"


def load(path):
    return json.loads(path.read_text())


def save(path, obj):
    path.write_text(json.dumps(obj)+"\n")


def invoke(*args, expected=0):
    proc = subprocess.run(args, capture_output=True, text=True, timeout=30)
    if (proc.returncode == 0) != (expected == 0):
        raise AssertionError((args, proc.returncode, proc.stdout, proc.stderr))
    return proc


def tool(*args, expected=0):
    return invoke(sys.executable, TOOL, *args, expected=expected)


def compile_runner(suite, binary, driver):
    invoke(os.getenv("CC", "cc"), "-std=c11", "-pthread", "-Wall", "-Wextra", "-Werror",
           "-I", suite, suite / "campaign.c", driver, "-o", binary)


class GoalFill(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.shared = Path(tmp.name)
        cls.suite = cls.shared / "suite"
        invoke(BIN, "campaign", DEMO / "dma.psf", "--axis", "move_dma.beats=bins",
               "--axis", "move_dma.write_en=edges", "--skew-us", "-2,0,2", "-o", cls.suite)
        cls.binary = cls.suite / "run"
        compile_runner(cls.suite, cls.binary, DEMO / "dma_host.c")
        cls.manifest = cls.suite / "manifest.json"
        cls.goals = cls.shared / "goals.json"
        tool("goals", cls.manifest, "--point", POINT, "-o", cls.goals)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)

    def run_fill(self, name, *options, binary=None, goals=None, manifest=None, expected=0):
        out = self.work / name
        proc = tool("fill", manifest or self.manifest, binary or self.binary,
                    "--target", TARGET, "--goals", goals or self.goals,
                    *options, "-o", out, expected=expected)
        return out, load(out / "report.json"), proc

    def test_cover_cross_with_eight_real_cases_not_twenty_four(self):
        self.assertEqual({row["bin"] for row in load(self.goals)["goals"]},
                         {f"{a},{b}" for a in (1, 2, 15, 16) for b in (0, 1)})
        out, report, _ = self.run_fill("focused")
        self.assertEqual(report["requested_bin_goals"], 8)
        self.assertEqual(report["met_bin_goals"], 8)
        self.assertEqual(report["new_attempts"], 8)
        self.assertTrue(report["target_goals_met"])
        self.assertFalse(report["full_campaign_checked"])
        self.assertEqual(len(report["unexecuted_cases"]), 16)
        self.assertEqual(report["failed_cases"], [])
        # Revalidate the actual selected traces using the original verifier.
        checked = self.work / "checked"
        invoke(sys.executable, self.suite / "coverage.py", self.manifest,
               *[out / f"case_{i}.jsonl" for i in report["checked_cases"]],
               "-o", checked, expected=1)
        result = load(checked / "coverage.json")
        self.assertEqual(result["completed"], report["checked_cases"])
        observed = result["model_samples_for_completed_cases"][POINT]
        self.assertEqual(observed, {row["bin"]: row["checked_model_hits"] for row in report["goals"]})
        self.assertEqual(set(observed.values()), {2})

        out2, other, _ = self.run_fill("repeat")
        self.assertEqual([row["id"] for row in report["attempts"]],
                         [row["id"] for row in other["attempts"]])
        self.assertEqual(report["goals"], other["goals"])
        self.assertEqual(len(list(out2.glob("case_*.jsonl"))), 8)

    def test_greedy_selection_reduces_multiple_distinct_deficits(self):
        goals = self.work / "multi-goals.json"
        tool("goals", self.manifest, "--point", POINT, "--point", "transfers.beats",
             "--point", "transfers.write_en", "-o", goals)
        _, first, _ = self.run_fill("multi-partial", "--max-cases", "2", goals=goals, expected=1)
        self.assertEqual(first["requested_bin_goals"], 14)
        self.assertEqual(first["met_bin_goals"], 6)
        # Case zero covers beats=1, write_en=0, and the cross. Choosing another
        # case with BOTH a new beat and a new direction meets three more goals,
        # whereas selecting the next case ID or only a new cross meets fewer.
        cases = {case["id"]: case for case in load(self.manifest)["cases"]}
        chosen = [cases[row["id"]]["model_samples"] for row in first["attempts"]]
        self.assertEqual(len(set().union(*(set(c["transfers.beats"]) for c in chosen))), 2)
        self.assertEqual(len(set().union(*(set(c["transfers.write_en"]) for c in chosen))), 2)
        _, full, _ = self.run_fill("multi-full", goals=goals)
        self.assertEqual((full["met_bin_goals"], full["new_attempts"]), (14, 8))

    def test_budget_then_verified_resume(self):
        partial, first, _ = self.run_fill("partial", "--max-cases", "3", expected=1)
        self.assertEqual((first["met_bin_goals"], first["new_attempts"]), (3, 3))
        self.assertEqual(first["stop_reason"], "new_case_budget")
        saved_bytes = (partial / "report.json").read_bytes()
        resumed, second, _ = self.run_fill("resumed", "--resume", partial)
        self.assertEqual((second["reused_attempts"], second["new_attempts"]), (3, 5))
        self.assertEqual(len(second["checked_cases"]), 8)
        self.assertTrue(second["target_goals_met"])
        self.assertEqual((partial / "report.json").read_bytes(), saved_bytes)
        for item in first["checked_cases"]:
            self.assertEqual((resumed / f"case_{item}.jsonl").read_bytes(),
                             (partial / f"case_{item}.jsonl").read_bytes())
        _, verify, _ = self.run_fill("recheck", "--resume", resumed, "--max-cases", "0")
        self.assertEqual((verify["reused_attempts"], verify["new_attempts"]), (8, 0))
        self.assertEqual(verify["checked_cases"], second["checked_cases"])

    def test_failure_replans_using_another_witness(self):
        driver = self.work / "fault.c"
        driver.write_text(f"""
#define satya_execute original_execute
#include "{DEMO / 'dma_host.c'}"
#undef satya_execute
int satya_execute(const satya_case *t, const satya_step *s) {{
    if (t->id == 0 && s->index == 1) return 42;
    return original_execute(t, s);
}}
""")
        binary = self.work / "fault"
        compile_runner(self.suite, binary, driver)
        _, report, _ = self.run_fill("recover", binary=binary, expected=1)
        self.assertEqual(report["failed_cases"], [0])
        self.assertEqual(report["new_attempts"], 9)
        self.assertEqual(len(report["checked_cases"]), 8)
        self.assertTrue(report["target_goals_met"])
        self.assertFalse(report["full_campaign_checked"])
        self.assertNotIn(0, report["checked_cases"])

    def test_timeout_replans_without_credit(self):
        driver = self.work / "timeout.c"
        driver.write_text(f"""
#define satya_execute original_execute
#include "{DEMO / 'dma_host.c'}"
#undef satya_execute
#include <unistd.h>
int satya_execute(const satya_case *t, const satya_step *s) {{
    if (t->id == 0 && s->index == 1) sleep(2);
    return original_execute(t, s);
}}
""")
        binary = self.work / "timeout"
        compile_runner(self.suite, binary, driver)
        _, report, _ = self.run_fill("recover", "--timeout", "0.5", binary=binary, expected=1)
        self.assertEqual(report["failed_cases"], [0])
        self.assertEqual(report["attempts"][0]["failure"], "timeout")
        self.assertEqual(report["new_attempts"], 9)
        self.assertEqual(len(report["checked_cases"]), 8)

    def test_unknown_explicit_bin_does_not_fabricate_hits(self):
        goal_data = load(self.goals)
        goal_data["goals"].append({"point": POINT, "bin": "999,0", "min_hits": 1})
        goals = self.work / "manual.json"
        save(goals, goal_data)
        _, report, _ = self.run_fill("impossible", goals=goals, expected=1)
        self.assertEqual(report["met_bin_goals"], 8)
        self.assertEqual(report["new_attempts"], 8)
        self.assertEqual(report["stop_reason"], "no_unattempted_witness")
        missing = [row for row in report["goals"] if row["pending_hits"]]
        self.assertEqual(len(missing), 1)
        self.assertEqual((missing[0]["bin"], missing[0]["planned_model_hits"],
                          missing[0]["checked_model_hits"]), ("999,0", 0, 0))

    def test_hit_threshold_beyond_witness_supply(self):
        goals = self.work / "threshold.json"
        tool("goals", self.manifest, "--point", POINT, "--min-hits", "7", "-o", goals)
        _, report, _ = self.run_fill("high", goals=goals, expected=1)
        self.assertTrue(report["full_campaign_checked"])
        self.assertFalse(report["target_goals_met"])
        self.assertEqual(report["met_bin_goals"], 0)
        self.assertEqual(report["new_attempts"], 24)
        self.assertEqual({row["checked_model_hits"] for row in report["goals"]}, {6})
        self.assertEqual({row["pending_hits"] for row in report["goals"]}, {1})

    def test_resume_rejects_corruption_and_rechecks_forged_summary(self):
        prior, first, _ = self.run_fill("prior", "--max-cases", "1", expected=1)
        case_id = first["checked_cases"][0]
        path = prior / f"case_{case_id}.jsonl"
        events = [json.loads(line) for line in path.read_text().splitlines()]
        event = next(e for e in events if e.get("action") == "move_dma")
        event["fields"]["beats"] = 999
        path.write_text("".join(json.dumps(event)+"\n" for event in events))
        rejected = self.work / "rejected"
        response = tool("fill", self.manifest, self.binary, "--goals", self.goals,
                        "--target", TARGET, "--resume", prior, "-o", rejected, expected=1)
        self.assertIn("digest mismatch", response.stderr)
        self.assertFalse(rejected.exists())
        first["attempts"][0]["events_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        save(prior / "report.json", first)
        _, report, _ = self.run_fill("replayed", "--resume", prior, expected=1)
        self.assertEqual(report["failed_cases"], [case_id])
        self.assertEqual(report["new_attempts"], 8)
        self.assertEqual(len(report["checked_cases"]), 8)
        self.assertIn("differs from manifest", report["attempts"][0]["failure"])

    def test_mixed_resume_identity_and_invalid_goals_are_rejected(self):
        prior, _, _ = self.run_fill("prior", "--max-cases", "0", expected=1)
        out = self.work / "wrong-target"
        response = tool("fill", self.manifest, self.binary, "--goals", self.goals,
                        "--target", "other", "--resume", prior, "-o", out, expected=1)
        self.assertIn("different manifest, binary, goals, target or tool", response.stderr)
        self.assertFalse(out.exists())
        changed = self.work / "changed-bin"
        shutil.copyfile(self.binary, changed)
        with changed.open("ab") as stream:
            stream.write(b"changed build")
        out = self.work / "wrong-binary"
        response = tool("fill", self.manifest, changed, "--goals", self.goals,
                        "--target", TARGET, "--resume", prior, "-o", out, expected=1)
        self.assertIn("different manifest, binary", response.stderr)
        self.assertFalse(out.exists())
        malformed = load(self.goals)
        malformed["goals"].append(malformed["goals"][0])
        path = self.work / "duplicate.json"
        save(path, malformed)
        out = self.work / "bad-goals"
        response = tool("fill", self.manifest, self.binary, "--goals", path,
                        "--target", TARGET, "-o", out, expected=1)
        self.assertIn("duplicate bin goal", response.stderr)
        self.assertFalse(out.exists())
        response = tool("goals", self.manifest, "--point", "absent", "-o",
                        self.work / "missing.json", expected=1)
        self.assertIn("no positive model samples", response.stderr)

    def test_unfilled_manifest_remains_nonzero_even_when_selected_bins_met(self):
        source = self.work / "partial.pss"
        source.write_text("""
component pss_top {
    action test {
      rand bit[4] x;
      constraint x < 2;
      covergroup { coverpoint x { bins legal = [0..1]; } } value_cov;
    }
}
""")
        suite = self.work / "partial-suite"
        invoke(BIN, "campaign", source, "--axis", "test.x=0,1,4", "-o", suite, expected=1)
        manifest = suite / "manifest.json"
        driver = self.work / "driver.c"
        driver.write_text('#include "satya_campaign.h"\n'
                          'int satya_execute(const satya_case *t,const satya_step *s){(void)t;(void)s;return 0;}\n')
        binary = self.work / "partial-run"
        compile_runner(suite, binary, driver)
        goal_file = self.work / "partial-goals.json"
        point = next(iter(load(manifest)["cases"][0]["model_samples"]))
        tool("goals", manifest, "--point", point, "-o", goal_file)
        _, report, _ = self.run_fill("partial-result", manifest=manifest, binary=binary,
                                     goals=goal_file, expected=1)
        self.assertTrue(report["target_goals_met"])
        self.assertFalse(report["full_campaign_checked"])
        self.assertEqual(len(report["unfilled_manifest"]), 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
