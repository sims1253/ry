#!/usr/bin/env python3
import json
import subprocess
import tempfile
import unittest
from pathlib import Path


class PositMessagesGateTest(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[1]
        self.script = root / "ecosystem/posit_messages.py"
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.temp = Path(tmp.name)
        self.ledger = self.temp / "ledger.json"
        self.messages = self.temp / "messages.json"
        self.report = self.temp / "posit.demo.root.json"

    def run_gate(self, mode, *, check=False):
        return subprocess.run(
            [
                str(self.script), mode, "--ledger", str(self.ledger),
                "--messages", str(self.messages), "--json-dir", str(self.temp),
                "--report-prefix", "posit.", "demo",
            ],
            check=check,
            capture_output=True,
            text=True,
        )

    def test_one_word_message_change_has_readable_unified_diff(self):
        self.ledger.write_text(json.dumps({
            "findings": [{
                "package": "demo", "code": "RY010", "path": "R/x.R",
                "line": 1, "column": 1,
            }]
        }))
        self.report.write_text(json.dumps([{
            "path": "/cache/demo/R/x.R", "code": "RY010",
            "line": 1, "column": 1, "severity": "warning",
            "message": "variable `old` is not bound",
        }]))
        self.run_gate("update", check=True)
        document = json.loads(self.messages.read_text())
        entry = next(iter(document["findings"].values()))
        entry["message"] = "variable `new` is not bound"
        self.messages.write_text(json.dumps(document, indent=2) + "\n")

        result = self.run_gate("check")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('-      "message": "variable `new` is not bound"', result.stderr)
        self.assertIn('+      "message": "variable `old` is not bound"', result.stderr)
        self.assertIn("demo::RY010::R/x.R:1:1", result.stderr)

    def test_selected_packages_are_replaced_without_pruning_unselected_packages(self):
        self.ledger.write_text(json.dumps({
            "findings": [{
                "package": "demo", "code": "RY010", "path": "R/x.R",
                "line": 1, "column": 1,
            }]
        }))
        self.report.write_text(json.dumps([{
            "path": "/cache/demo/R/x.R", "code": "RY010",
            "line": 1, "column": 1, "severity": "warning",
            "message": "current",
        }]))
        self.run_gate("update", check=True)
        document = json.loads(self.messages.read_text())
        obsolete_demo = "demo::RY010::R/obsolete.R:2:1"
        unselected = "other::RY010::R/preserved.R:3:1"
        document["findings"][obsolete_demo] = {
            "package": "demo", "code": "RY010", "path": "R/obsolete.R",
            "line": 2, "column": 1, "severity": "warning",
            "message": "obsolete",
        }
        document["findings"][unselected] = {
            "package": "other", "code": "RY010", "path": "R/preserved.R",
            "line": 3, "column": 1, "severity": "warning",
            "message": "preserved",
        }
        self.messages.write_text(json.dumps(document, indent=2) + "\n")

        check = self.run_gate("check")
        self.assertNotEqual(check.returncode, 0)
        self.assertIn(f'-    "{obsolete_demo}"', check.stderr)
        self.assertNotIn(f'-    "{unselected}"', check.stderr)

        self.run_gate("update", check=True)
        updated = json.loads(self.messages.read_text())
        self.assertNotIn(obsolete_demo, updated["findings"])
        self.assertIn(unselected, updated["findings"])

    def test_duplicate_identity_records_every_message(self):
        row = {"package": "demo", "code": "RY091", "path": "R/x.R",
               "line": 5, "column": 3}
        self.ledger.write_text(json.dumps({"findings": [row, dict(row)]}))
        self.report.write_text(json.dumps([
            {"path": "/cache/demo/R/x.R", "code": "RY091", "line": 5,
             "column": 3, "severity": "warning",
             "message": "missing required argument `yes`"},
            {"path": "/cache/demo/R/x.R", "code": "RY091", "line": 5,
             "column": 3, "severity": "warning",
             "message": "missing required argument `no`"},
        ]))
        self.run_gate("update", check=True)
        document = json.loads(self.messages.read_text())
        entry = next(iter(document["findings"].values()))
        self.assertEqual(
            entry["messages"],
            ["missing required argument `no`",
             "missing required argument `yes`"],
        )

        entry["messages"][0] = "missing required argument `no` (edited)"
        self.messages.write_text(json.dumps(document, indent=2) + "\n")
        result = self.run_gate("check")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing required argument `no` (edited)", result.stderr)


if __name__ == "__main__":
    unittest.main()
