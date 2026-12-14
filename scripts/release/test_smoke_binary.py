import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "release" / "smoke-binary.sh"


def _workspace_version() -> str:
    for line in (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8").splitlines():
        if line.startswith('version = "') and line.endswith('"'):
            return line[len('version = "') : -1]
    raise AssertionError("workspace version not found in Cargo.toml")


def _fake_ry_script(version: str) -> bytes:
    return (
        "#!/usr/bin/env bash\n"
        'if [[ "${1:-}" == "--version" ]]; then\n'
        f'  echo "ry {version}"\n'
        "  exit 0\n"
        "fi\n"
        'if [[ "${1:-}" == "check" && "${2:-}" == "smoke.R" ]]; then\n'
        '  echo "smoke.R:2:1: error: [RY040] cannot apply arithmetic op to `character` and `integer`"\n'
        "  exit 1\n"
        "fi\n"
        "exit 2\n"
    ).encode("utf-8")


def _link_minimal_tools(bin_dir: Path, names: list[str]) -> None:
    for name in names:
        located = shutil.which(name)
        if located is None:
            raise AssertionError(f"required tool not found on PATH: {name}")
        (bin_dir / name).symlink_to(located)


@unittest.skipIf(os.name == "nt", "POSIX shell harness tests smoke-binary.sh fallback paths")
class SmokeBinaryTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.version = _workspace_version()
        self.artifacts = self.root / "artifacts"
        self.artifacts.mkdir()
        archive = self.artifacts / "ry-cli-x86_64-pc-windows-msvc.zip"
        with zipfile.ZipFile(archive, "w") as zf:
            info = zipfile.ZipInfo("ry.exe")
            info.external_attr = 0o755 << 16
            zf.writestr(info, _fake_ry_script(self.version))

    def test_windows_zip_falls_back_to_powershell_when_unzip_missing(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        _link_minimal_tools(bin_dir, ["bash", "env", "head", "mkdir", "mktemp", "rm", "sed"])
        log = self.root / "ps.log"

        cygpath = bin_dir / "cygpath"
        cygpath.write_text(
            "#!/usr/bin/env bash\n"
            'if [[ "$1" != "-aw" ]]; then exit 9; fi\n'
            'printf "WIN:%s\\n" "$2"\n',
            encoding="utf-8",
        )
        cygpath.chmod(0o755)

        powershell = bin_dir / "powershell.exe"
        powershell.write_text(
            f"#!{sys.executable}\n"
            "import os, pathlib, sys, zipfile\n"
            f'pathlib.Path({str(log)!r}).write_text('
            'f"{os.environ[\'RY_SMOKE_ARCHIVE\']}\\n{os.environ[\'RY_SMOKE_DEST\']}\\n{sys.argv[1:]}\\n")\n'
            "src = os.environ['RY_SMOKE_ARCHIVE'].removeprefix('WIN:')\n"
            "dst = os.environ['RY_SMOKE_DEST'].removeprefix('WIN:')\n"
            "with zipfile.ZipFile(src) as zf:\n"
            "    zf.extractall(dst)\n"
            "exe = pathlib.Path(dst) / 'ry.exe'\n"
            "exe.chmod(0o755)\n",
            encoding="utf-8",
        )
        powershell.chmod(stat.S_IRWXU | stat.S_IRGRP | stat.S_IXGRP | stat.S_IROTH | stat.S_IXOTH)

        env = {"PATH": str(bin_dir), "HOME": str(self.root)}
        result = subprocess.run(
            ["bash", str(SCRIPT), "x86_64-pc-windows-msvc", str(self.artifacts)],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("x86_64-pc-windows-msvc: smoke check passed", result.stdout)
        logged = log.read_text(encoding="utf-8").splitlines()
        self.assertTrue(logged[0].startswith("WIN:"))
        self.assertTrue(logged[1].startswith("WIN:"))
        self.assertIn("Expand-Archive", logged[2])

    def test_windows_zip_errors_clearly_when_no_extractor_exists(self):
        bin_dir = self.root / "bin-empty"
        bin_dir.mkdir()
        _link_minimal_tools(bin_dir, ["bash", "env", "head", "mkdir", "mktemp", "rm", "sed"])

        env = {"PATH": str(bin_dir), "HOME": str(self.root)}
        result = subprocess.run(
            ["bash", str(SCRIPT), "x86_64-pc-windows-msvc", str(self.artifacts)],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no zip extractor found", result.stdout)


if __name__ == "__main__":
    unittest.main()
