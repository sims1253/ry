#!/usr/bin/env python3
"""timing.py measures one command and reports outliers in both directions
without failing on them."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("timing.py")


def artifact(directory, rows, ry="ry 0.0.0"):
    """rows: (package, suite, cpu_s, identities)."""
    (directory / "reports").mkdir(parents=True)
    lines = [f"# ry: {ry}", "# manifest: demo (tier full)",
             "package\tsuite\twall_s\tcpu_s\tmax_rss_kib\tdiagnostics"]
    for package, suite, cpu, identities in rows:
        lines.append(f"{package}\t{suite}\t{cpu}\t{cpu}\t2048\t{len(identities)}")
        (directory / "reports" / f"{package}.{suite}.txt").write_text(
            "".join(f"{identity}\n" for identity in identities))
    (directory / "timings.tsv").write_text("\n".join(lines) + "\n")
    return directory


class TimingTest(unittest.TestCase):
    def setUp(self):
        self.temp = Path(tempfile.mkdtemp())
        self.addCleanup(subprocess.run, ["rm", "-rf", str(self.temp)], check=True)

    def timing(self, *args):
        return subprocess.run([sys.executable, str(SCRIPT), *args], text=True, capture_output=True)

    def test_run_captures_stdout_and_exit_status(self):
        output = self.temp / "out.json"
        result = self.timing("run", str(output), "--", sys.executable, "-c",
                             "print('[]'); raise SystemExit(3)")
        self.assertEqual(result.returncode, 3)
        self.assertEqual(output.read_text(), "[]\n")
        wall, cpu, rss = result.stdout.strip().split("\t")
        self.assertGreaterEqual(float(wall), 0)
        self.assertGreaterEqual(float(cpu), 0)
        self.assertGreater(int(rss), 0)

    def test_compare_reports_both_directions_and_diagnostic_churn(self):
        base = artifact(self.temp / "base", [
            ("slow", "R", 0.9, ["a"]), ("slow", "root", 1.0, ["a"]),
            ("fast", "root", 4.0, ["x", "y"]),
            ("tiny", "root", 0.01, []),
            ("same", "root", 2.0, ["p"]),
            ("gone", "root", 1.0, []),
        ], ry="ry 0.12.0")
        head = artifact(self.temp / "head", [
            # The R/ row would be a speedup; the root row must win.
            ("slow", "R", 0.1, ["a"]), ("slow", "root", 3.0, ["a", "b", "c"]),
            ("fast", "root", 1.0, ["y"]),
            ("tiny", "root", 0.05, []),  # 5x, but under the noise floor
            ("same", "root", 2.0, ["p"]),
            ("new", "root", 1.0, []),
        ], ry="ry 0.13.0")
        result = self.timing("compare", str(base), str(head))
        self.assertEqual(result.returncode, 0, result.stderr)
        report = result.stdout
        slowdowns = report.split("### Largest slowdowns")[1].split("###")[0]
        speedups = report.split("### Largest speedups")[1].split("###")[0]
        changes = report.split("### Largest diagnostic-set changes")[1]
        self.assertIn("| slow | root | 1.00 | 3.00 | 3.00x |", slowdowns)
        self.assertNotIn("tiny", report.split("###")[1] + speedups)
        self.assertIn("| fast | root | 4.00 | 1.00 | 0.25x |", speedups)
        self.assertNotIn("same", slowdowns + speedups + changes)
        self.assertLess(changes.index("| slow |"), changes.index("| fast |"))
        self.assertIn("| slow | 1 | 3 | +2 | -0 |", changes)
        self.assertIn("| fast | 2 | 1 | +0 | -1 |", changes)
        self.assertIn("Only in base: gone", report)
        self.assertIn("Only in head: new", report)
        self.assertIn("Base: ry 0.12.0", report)

    def test_compare_pairs_the_same_suite(self):
        # A --local artifact has only R/ rows; never pair them with root rows.
        base = artifact(self.temp / "base", [("glue", "R", 1.0, ["a"])])
        head = artifact(self.temp / "head", [("glue", "R", 1.0, ["a"]), ("glue", "root", 3.0, ["a", "b"])])
        report = self.timing("compare", str(base), str(head)).stdout
        self.assertEqual(report.count("None."), 3, report)

    def test_incomplete_artifact_is_an_input_error(self):
        base = artifact(self.temp / "base", [("glue", "root", 1.0, ["a"])])
        (base / "reports" / "glue.root.txt").unlink()
        result = self.timing("compare", str(base), str(base))
        self.assertEqual(result.returncode, 2)
        self.assertIn("not a complete timing artifact", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_top_limits_each_table(self):
        rows = [(f"p{i}", "root", 1.0, []) for i in range(5)]
        base = artifact(self.temp / "base", rows)
        head = artifact(self.temp / "head", [(f"p{i}", "root", 1.0 + i, []) for i in range(5)])
        report = self.timing("compare", str(base), str(head), "--top", "2").stdout
        slowdowns = report.split("### Largest slowdowns")[1].split("###")[0]
        self.assertEqual(slowdowns.count("| p"), 2)
        self.assertIn("| p4 |", slowdowns)

    def test_min_seconds_rejects_negative_nan_and_inf(self):
        base = artifact(self.temp / "base", [("glue", "root", 1.0, [])])
        for bad in ("-0.1", "nan", "inf", "-inf"):
            result = self.timing("compare", str(base), str(base), f"--min-seconds={bad}")
            self.assertEqual(result.returncode, 2, bad)
            self.assertIn("finite non-negative", result.stderr, bad)
        ok = self.timing("compare", str(base), str(base), "--min-seconds", "0")
        self.assertEqual(ok.returncode, 0, ok.stderr)

    def test_load_rejects_invalid_numeric_fields(self):
        cases = [
            ("neg-wall", "-1.0\t1.0\t2048\t0"),
            ("nan-wall", "nan\t1.0\t2048\t0"),
            ("inf-wall", "inf\t1.0\t2048\t0"),
            ("neg-cpu", "1.0\t-0.5\t2048\t0"),
            ("nan-cpu", "1.0\tnan\t2048\t0"),
            ("inf-cpu", "1.0\tinf\t2048\t0"),
            ("neg-rss", "1.0\t1.0\t-1\t0"),
            ("neg-diag", "1.0\t1.0\t2048\t-1"),
        ]
        good = artifact(self.temp / "good", [("glue", "root", 1.0, [])])
        for name, nums in cases:
            bad = self.temp / name
            (bad / "reports").mkdir(parents=True)
            (bad / "reports" / "glue.root.txt").write_text("")
            (bad / "timings.tsv").write_text(
                "# ry: ry 0.0.0\n"
                "package\tsuite\twall_s\tcpu_s\tmax_rss_kib\tdiagnostics\n"
                f"glue\troot\t{nums}\n"
            )
            result = self.timing("compare", str(good), str(bad))
            self.assertEqual(result.returncode, 2, name)
            self.assertIn("not a complete timing artifact", result.stderr, name)
            self.assertNotIn("Traceback", result.stderr, name)


if __name__ == "__main__":
    unittest.main()
