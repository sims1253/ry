import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest


class TestEmbeddedTypeshedScript(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.script = Path(__file__).with_name("test_embedded_typeshed.sh")
        self.typeshed = self.root / "r-typeshed"
        inf = self.typeshed / "tests/inference"
        inf.mkdir(parents=True)
        (inf / "sample-clean.R").write_text("x <- 1L\n", encoding="utf-8")
        (inf / "sample-diag.R").write_text('y <- "a" + 1L\n', encoding="utf-8")
        (inf / "dump-sample.R").write_text("x <- 1L\n", encoding="utf-8")
        (inf / "expectations.json").write_text(
            json.dumps(
                {
                    "sample-clean": [],
                    "sample-diag": [
                        {"code": "RY040", "severity": "error", "line": 1, "column": 6}
                    ],
                }
            ),
            encoding="utf-8",
        )
        (inf / "dump-expectations.json").write_text(
            json.dumps({"sample": {"bindings": {"x": "integer<len=1>"}}}),
            encoding="utf-8",
        )

        emb = inf / "embedded"
        emb.mkdir(parents=True)
        (emb / "network-effects-clean.R").write_text("f <- function() 1L\n", encoding="utf-8")
        (emb / "network-effects-diag.R").write_text(
            'utils::download.file("https://example.invalid/a", tempfile())\n',
            encoding="utf-8",
        )
        (emb / "dump-version-drift.R").write_text("r <- TRUE\n", encoding="utf-8")
        (emb / "expectations.json").write_text(
            json.dumps(
                {
                    "network-effects-clean": [],
                    "network-effects-diag": [
                        {"code": "RY124", "severity": "warning", "line": 1, "column": 1}
                    ],
                }
            ),
            encoding="utf-8",
        )
        (emb / "dump-expectations.json").write_text(
            json.dumps({"version-drift": {"bindings": {"r": "logical<len=1>"}}}),
            encoding="utf-8",
        )

    def make_fake_ry(
        self,
        witness_diag: bool = True,
        diag_match: bool = True,
        embedded_diag_match: bool = True,
    ) -> Path:
        ry_bin = self.root / "fake-ry"
        ry_bin.write_text(
            f"""#!/usr/bin/env python3
import json, os, pathlib, sys

args = sys.argv[1:]
if "--typeshed" in args:
    sys.stderr.write("forbidden --typeshed override\\n")
    sys.exit(9)
if pathlib.Path("ry.toml").exists():
    sys.stderr.write("forbidden ry.toml override\\n")
    sys.exit(9)
assert os.environ.get("RY_NO_INSTALLED_LIBRARIES") == "1"

if args[0] == "check":
    target_path = pathlib.Path(args[-1])
    target = target_path.name
    # Check fixtures must be staged outside tests/ so path-based suppressions
    # like RY124 do not mask diagnostics.
    assert "tests" not in target_path.parts, f"fixture not staged outside tests/: {{target_path}}"
    if target in ("sample-clean.R", "network-effects-clean.R"):
        print("[]")
    elif target == "sample-diag.R":
        if {diag_match!r}:
            print(json.dumps([{{"code": "RY040", "severity": "error", "line": 1, "column": 6}}]))
        else:
            print("[]")
    elif target == "network-effects-diag.R":
        if {embedded_diag_match!r}:
            print(json.dumps([{{"code": "RY124", "severity": "warning", "line": 1, "column": 1}}]))
        else:
            print("[]")
    elif target == "embedded_provenance_witness.R":
        if {witness_diag!r}:
            print(json.dumps([{{"code": "RY040", "severity": "error", "line": 1, "column": 1}}]))
        else:
            print("[]")
    else:
        sys.exit(2)
elif args[0] == "dump-types":
    target = pathlib.Path(args[-1]).name
    if target == "sample.R":
        print(json.dumps({{
            "files": [{{"scopes": [{{"bindings": [{{"name": "x", "type": "integer<len=1>"}}]}}]}}]
        }}))
    elif target == "version-drift.R":
        print(json.dumps({{
            "files": [{{"scopes": [{{"bindings": [{{"name": "r", "type": "logical<len=1>"}}]}}]}}]
        }}))
    else:
        sys.exit(2)
else:
    sys.exit(2)
""",
            encoding="utf-8",
        )
        ry_bin.chmod(ry_bin.stat().st_mode | stat.S_IXUSR)
        return ry_bin

    def test_passes_without_typeshed_override(self):
        ry_bin = self.make_fake_ry(witness_diag=True, diag_match=True)
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        self.assertIn("all 7 checks passed", res.stdout)
        self.assertIn("embedded check network-effects-diag", res.stdout)
        self.assertIn("embedded dump version-drift", res.stdout)

    def test_fails_when_embedded_provenance_witness_loses_ry040(self):
        ry_bin = self.make_fake_ry(witness_diag=False, diag_match=True)
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("embedded provenance witness", res.stderr)

    def test_fails_when_fixture_diagnostics_diverge(self):
        ry_bin = self.make_fake_ry(witness_diag=True, diag_match=False)
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("check sample-diag", res.stderr)

    def test_fails_when_embedded_fixture_diagnostics_diverge(self):
        ry_bin = self.make_fake_ry(embedded_diag_match=False)
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("embedded check network-effects-diag", res.stderr)

    def test_fails_when_embedded_suite_directory_is_missing(self):
        shutil.rmtree(self.typeshed / "tests/inference/embedded")
        ry_bin = self.make_fake_ry()
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("tests/inference/embedded", res.stderr)

    def test_rejects_ry_toml_inside_typeshed_dir(self):
        ry_bin = self.make_fake_ry(witness_diag=True, diag_match=True)
        (self.typeshed / "ry.toml").write_text('typeshed = ["stubs"]\n', encoding="utf-8")
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("ry.toml", res.stderr)
