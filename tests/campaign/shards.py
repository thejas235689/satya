"""Run a real generated POSIX campaign, partition it and reject bad evidence."""
from concurrent.futures import ThreadPoolExecutor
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
TOOL = ROOT / "tools/campaign_shards.py"
DEMO = ROOT / "examples/campaign"
BIN = Path(os.getenv("SATYA_BIN", ROOT / "target/release/satya")).resolve()
TARGET = "dma-reference-build-1"


def load(path):
    return json.loads(path.read_text())


def save(path, data):
    path.write_text(json.dumps(data) + "\n")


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


class Shards(unittest.TestCase):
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
        cls.plan = cls.shared / "plan.json"
        tool("plan", cls.manifest, cls.binary, "--target", TARGET, "--shards", "3",
             "-o", cls.plan)
        cls.receipts = [cls.shared / f"worker_{i}" for i in range(3)]
        # Independent processes, each with a fresh output directory.
        with ThreadPoolExecutor(max_workers=3) as pool:
            calls = [pool.submit(tool, "run", cls.manifest, cls.plan, cls.binary,
                                 "--target", TARGET, "--shard", str(i), "-o", out)
                     for i, out in enumerate(cls.receipts)]
            for call in calls:
                call.result()

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)

    def merge(self, receipts, name="merged", expected=0, plan=None):
        out = self.work / name
        proc = tool("merge", self.manifest, plan or self.plan, *receipts, "-o", out,
                    expected=expected)
        return out, proc

    def test_partition_and_merge_same_as_serial(self):
        plan = load(self.plan)
        self.assertEqual(plan["shards"], [list(range(i, 24, 3)) for i in range(3)])
        again = self.work / "again.json"
        tool("plan", self.manifest, self.binary, "--target", TARGET, "--shards", "3", "-o", again)
        self.assertEqual(again.read_bytes(), self.plan.read_bytes())
        out, _ = self.merge(list(reversed(self.receipts)))
        report = load(out / "coverage.json")
        self.assertEqual(report["completed"], list(range(24)))
        self.assertEqual(report["shards_received"], [0, 1, 2])
        self.assertEqual(report["pending"], [])
        self.assertEqual(report["shards_missing"], [])
        trace = self.work / "serial.jsonl"
        trace.write_text(invoke(self.binary).stdout)
        serial = self.work / "serial"
        invoke(sys.executable, self.suite / "coverage.py", self.manifest, trace, "-o", serial)
        reference = load(serial / "coverage.json")
        self.assertEqual(report["model_samples_for_completed_cases"],
                         reference["model_samples_for_completed_cases"])
        self.assertEqual(reference["completed"], report["completed"])

    def test_missing_shard_and_duplicate_receipt(self):
        out, _ = self.merge(self.receipts[:2], expected=1)
        report = load(out / "coverage.json")
        self.assertEqual(len(report["completed"]), 16)
        self.assertEqual(report["shards_missing"], [2])
        self.assertEqual(report["pending"], list(range(2, 24, 3)))
        out, response = self.merge([*self.receipts, self.receipts[0]], "duplicate", expected=1)
        self.assertIn("duplicate receipt", response.stderr)
        self.assertFalse(out.exists())

    def test_manifest_executable_target_and_membership_identity(self):
        wrong_manifest = self.work / "manifest.json"
        wrong_manifest.write_bytes(self.manifest.read_bytes() + b"\n")
        response = tool("run", wrong_manifest, self.plan, self.binary, "--target", TARGET,
                        "--shard", "0", "-o", self.work / "wrong-manifest", expected=1)
        self.assertIn("manifest digest mismatch", response.stderr)
        wrong_bin = self.work / "run"
        wrong_bin.write_bytes(self.binary.read_bytes() + b"new build")
        response = tool("run", self.manifest, self.plan, wrong_bin, "--target", TARGET,
                        "--shard", "0", "-o", self.work / "wrong-bin", expected=1)
        self.assertIn("executable digest mismatch", response.stderr)
        response = tool("run", self.manifest, self.plan, self.binary, "--target", "other-device",
                        "--shard", "0", "-o", self.work / "wrong-target", expected=1)
        self.assertIn("target identity mismatch", response.stderr)
        bad_plan = load(self.plan)
        bad_plan["shards"][0].append(1)
        wrong_plan = self.work / "wrong-plan.json"
        save(wrong_plan, bad_plan)
        response = tool("run", self.manifest, wrong_plan, self.binary, "--target", TARGET,
                        "--shard", "0", "-o", self.work / "bad-partition", expected=1)
        self.assertIn("shard membership mismatch", response.stderr)
        self.assertFalse((self.work / "bad-partition").exists())

    def test_payload_corruption_even_with_updated_digest(self):
        copy = self.work / "corrupt"
        shutil.copytree(self.receipts[0], copy)
        path = copy / "case_0.jsonl"
        events = [json.loads(line) for line in path.read_text().splitlines()]
        event = next(e for e in events if e.get("action") == "move_dma")
        event["fields"]["beats"] = 999
        path.write_text("".join(json.dumps(event)+"\n" for event in events))
        out, response = self.merge([copy, *self.receipts[1:]], "hash-mismatch", expected=1)
        self.assertIn("event digest mismatch", response.stderr)
        self.assertFalse(out.exists())
        receipt = load(copy / "receipt.json")
        receipt["records"][0]["events_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        save(copy / "receipt.json", receipt)
        out, _ = self.merge([copy, *self.receipts[1:]], "semantic-mismatch", expected=1)
        report = load(out / "coverage.json")
        self.assertEqual(report["pending"], [0])
        self.assertEqual(len(report["completed"]), 23)
        self.assertIn("differs from manifest", report["attempts"][0]["failure"])

    def test_mixed_plan_and_wrong_receipt_membership(self):
        alternate = self.work / "alternate.json"
        tool("plan", self.manifest, self.binary, "--target", "other-device",
             "--shards", "3", "-o", alternate)
        out, response = self.merge(self.receipts, "mixed-plan", expected=1, plan=alternate)
        self.assertIn("another plan", response.stderr)
        self.assertFalse(out.exists())
        copy = self.work / "wrong-receipt"
        shutil.copytree(self.receipts[0], copy)
        receipt = load(copy / "receipt.json")
        receipt["records"][0]["id"] = 1
        save(copy / "receipt.json", receipt)
        out, response = self.merge([copy, *self.receipts[1:]], "wrong-member", expected=1)
        self.assertIn("wrong or duplicate cases", response.stderr)
        self.assertFalse(out.exists())

    def test_failed_target_exit_is_not_credited(self):
        driver = self.work / "fault.c"
        driver.write_text(f"""
#define satya_execute original_execute
#include "{DEMO / 'dma_host.c'}"
#undef satya_execute
int satya_execute(const satya_case *t, const satya_step *s) {{
    if (t->id == 5 && s->index == 1) return 42;
    return original_execute(t, s);
}}
""")
        binary = self.work / "fault"
        compile_runner(self.suite, binary, driver)
        plan = self.work / "fault-plan.json"
        tool("plan", self.manifest, binary, "--target", TARGET, "--shards", "3", "-o", plan)
        folders = [self.work / f"fault-{i}" for i in range(3)]
        for i, path in enumerate(folders):
            tool("run", self.manifest, plan, binary, "--target", TARGET,
                 "--shard", str(i), "-o", path, expected=int(i == 2))
        out, _ = self.merge(folders, "fault-merge", expected=1, plan=plan)
        report = load(out / "coverage.json")
        self.assertEqual(report["pending"], [5])
        self.assertEqual(len(report["completed"]), 23)
        self.assertNotEqual(report["attempts"][5]["failure"], None)

    def test_timeout_remains_pending_and_valid_marker_cannot_override_exit(self):
        driver = self.work / "timeout.c"
        driver.write_text(f"""
#define satya_execute original_execute
#include "{DEMO / 'dma_host.c'}"
#undef satya_execute
#include <unistd.h>
int satya_execute(const satya_case *t, const satya_step *s) {{
    if (t->id == 5 && s->index == 1) sleep(2);
    return original_execute(t, s);
}}
""")
        binary = self.work / "timeout"
        compile_runner(self.suite, binary, driver)
        plan = self.work / "timeout-plan.json"
        tool("plan", self.manifest, binary, "--target", TARGET, "--shards", "3", "-o", plan)
        folders = [self.work / f"timeout-{i}" for i in range(3)]
        for i, path in enumerate(folders):
            tool("run", self.manifest, plan, binary, "--target", TARGET,
                 "--shard", str(i), "--timeout", "0.5", "-o", path, expected=int(i == 2))
        out, _ = self.merge(folders, "timeout-merge", expected=1, plan=plan)
        report = load(out / "coverage.json")
        self.assertEqual(report["pending"], [5])
        self.assertEqual(report["attempts"][5]["failure"], "timeout")
        self.assertEqual(len(report["completed"]), 23)

        # A complete trace without a successful process exit still earns no credit.
        copy = self.work / "bad-exit"
        shutil.copytree(self.receipts[0], copy)
        receipt = load(copy / "receipt.json")
        receipt["records"][0]["returncode"] = 9
        save(copy / "receipt.json", receipt)
        out, _ = self.merge([copy, *self.receipts[1:]], "bad-exit-merge", expected=1)
        report = load(out / "coverage.json")
        self.assertEqual(report["pending"], [0])
        self.assertEqual(report["attempts"][0]["failure"], "exit 9")

    def test_unfilled_goals_do_not_become_complete(self):
        model = self.work / "partial.pss"
        model.write_text("component pss_top { action test { rand bit[4] x; constraint x < 2; } }")
        suite = self.work / "partial"
        invoke(BIN, "campaign", model, "--axis", "test.x=0,1,4", "-o", suite, expected=1)
        driver = self.work / "driver.c"
        driver.write_text('#include "satya_campaign.h"\n'
                          'int satya_execute(const satya_case *t,const satya_step *s){(void)t;(void)s;return 0;}\n')
        binary = self.work / "partial-run"
        compile_runner(suite, binary, driver)
        manifest, plan = suite / "manifest.json", self.work / "partial-plan.json"
        tool("plan", manifest, binary, "--target", TARGET, "--shards", "1", "-o", plan)
        folder = self.work / "partial-shard"
        tool("run", manifest, plan, binary, "--target", TARGET, "--shard", "0", "-o", folder)
        out = self.work / "partial-report"
        tool("merge", manifest, plan, folder, "-o", out, expected=1)
        report = load(out / "coverage.json")
        self.assertEqual((report["requested"], report["planned"]), (3, 2))
        self.assertEqual(report["completed"], [0, 1])
        self.assertEqual(report["pending"], [])
        self.assertEqual(len(report["unfilled"]), 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
