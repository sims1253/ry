import json
import os
from pathlib import Path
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

    def make_fake_ry(self, witness_diag: bool = True, diag_match: bool = True) -> Path:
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
    target = pathlib.Path(args[-1]).name
    if target == "sample-clean.R":
        print("[]")
    elif target == "sample-diag.R":
        if {diag_match!r}:
            print(json.dumps([{{"code": "RY040", "severity": "error", "line": 1, "column": 6}}]))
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
    print(json.dumps({{
        "files": [{{"scopes": [{{"bindings": [{{"name": "x", "type": "integer<len=1>"}}]}}]}}]
    }}))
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
        self.assertIn("all 4 checks passed", res.stdout)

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

    def test_match_arg_asserts_strict_scalar_narrowing_for_default_several_ok(self):
        inf = self.typeshed / "tests/inference"
        (inf / "dump-match-arg.R").write_text(
            'a <- match.arg("a", c("a", "b"))\n'
            'b <- match.arg(c("a", "b"), c("a", "b", "c"), several.ok = TRUE)\n',
            encoding="utf-8",
        )
        dump_path = inf / "dump-expectations.json"
        dump_data = json.loads(dump_path.read_text(encoding="utf-8"))
        dump_data["match-arg"] = {
            "bindings": {"a": "character<len=?>", "b": "character<len=?>"}
        }
        dump_path.write_text(json.dumps(dump_data), encoding="utf-8")

        ry_bin = self.root / "fake-ry-match-arg"
        ry_bin.write_text(
            """#!/usr/bin/env python3
import json, pathlib, sys

args = sys.argv[1:]
if args[0] == "check":
    target = pathlib.Path(args[-1]).name
    if target == "sample-clean.R":
        print("[]")
    elif target == "sample-diag.R":
        print(json.dumps([{"code": "RY040", "severity": "error", "line": 1, "column": 6}]))
    elif target == "embedded_provenance_witness.R":
        print(json.dumps([{"code": "RY040", "severity": "error", "line": 1, "column": 1}]))
    else:
        sys.exit(2)
elif args[0] == "dump-types":
    target = pathlib.Path(args[-1]).name
    if target == "sample.R":
        bindings = [{"name": "x", "type": "integer<len=1>"}]
    elif target == "match-arg.R":
        bindings = [
            {"name": "a", "type": "character<len=1>"},
            {"name": "b", "type": "character<len=?>"},
        ]
    else:
        sys.exit(2)
    print(json.dumps({"files": [{"scopes": [{"bindings": bindings}]}]}))
else:
    sys.exit(2)
""",
            encoding="utf-8",
        )
        ry_bin.chmod(ry_bin.stat().st_mode | stat.S_IXUSR)
        res = subprocess.run(
            ["bash", str(self.script), str(ry_bin), str(self.typeshed)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        self.assertIn("all 5 checks passed", res.stdout)
