#!/usr/bin/env python3
"""Hermetic distribution-script contracts; no real containers or network."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tarfile
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("packager", ROOT / "scripts/package-dist.py")
packager = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packager)

MOCK = '''#!/usr/bin/env python3
import json,os,sys
from pathlib import Path
p=Path(os.environ["DBX_STATE"])
state=json.loads(p.read_text())
with open(os.environ["DBX_LOG"],"a") as f:f.write(json.dumps(sys.argv[1:])+"\\n")
if sys.argv[1]=="list":
 print("ID | NAME | STATUS | IMAGE")
 for n in state.get("names",[]):print("id | "+n+" | Running | image")
elif sys.argv[1]=="create":
 if state.get("create_failure"):sys.exit(23)
 state.setdefault("names",[]).append("build");p.write_text(json.dumps(state))
elif sys.argv[1]=="enter":
 sys.exit(state.get("enter_failure",0))
else:sys.exit(90)
'''


class DistributionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.project = self.base / "project with spaces"
        self.project.mkdir()
        shutil.copytree(ROOT / "scripts", self.project / "scripts", ignore=shutil.ignore_patterns("__pycache__"))
        for name in ("Cargo.toml", "Cargo.lock", "README.md", "CHANGELOG.md", ".gitignore"):
            shutil.copy2(ROOT / name, self.project / name)
        for folder in ("src", "tests", ".github"):
            (self.project / folder).mkdir()
        (self.project / "src/main.rs").write_text("fn main() {}")
        self.bin = self.base / "mock-bin"
        self.bin.mkdir()
        (self.bin / "distrobox").write_text(MOCK)
        (self.bin / "distrobox").chmod(0o755)
        self.state = self.base / "state.json"
        self.log = self.base / "log.jsonl"
        self.env = dict(os.environ, PATH=str(self.bin) + os.pathsep + os.environ["PATH"], DBX_STATE=str(self.state), DBX_LOG=str(self.log))

    def host(self, args=(), names=(), **state):
        self.state.write_text(json.dumps(dict(names=list(names), **state)))
        if self.log.exists():
            self.log.unlink()
        r = subprocess.run(["bash", str(self.project / "scripts/build-dist.sh"), *args], env=self.env, capture_output=True, text=True)
        calls = [json.loads(s) for s in self.log.read_text().splitlines()] if self.log.exists() else []
        return r, calls

    def test_create_only_when_missing_and_preserve_space_paths(self):
        r, calls = self.host(["--target", "windows", "--jobs", "3"], names=["build-old"])
        self.assertEqual(r.returncode, 0, r.stderr)
        create = next(c for c in calls if c[0] == "create")
        self.assertEqual(create[create.index("--name") + 1], "build")
        self.assertEqual(create[create.index("--volume") + 1], f"{self.project}:{self.project}:rw")
        enter = calls[-1]
        self.assertIn("MINIFYALL_ROOT=" + str(self.project), enter)
        self.assertIn(str(self.project / "scripts/build-in-container.sh"), enter)
        self.assertEqual(enter[enter.index("--target") + 1], "windows")
        self.assertEqual(enter[enter.index("--jobs") + 1], "3")
        self.assertEqual(self.state.read_text().count('"build"'), 1)

    def test_reuse_existing_without_create(self):
        r, calls = self.host(["--target", "linux", "--skip-tests", "--no-bootstrap"], names=["build"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(any(c[0] == "create" for c in calls))
        enter = calls[-1]
        self.assertEqual(enter[enter.index("--skip-tests") + 1], "1")
        self.assertEqual(enter[enter.index("--bootstrap") + 1], "0")

    def test_container_creation_failure_stops_before_enter(self):
        r, calls = self.host(create_failure=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(any(c[0] == "enter" for c in calls))

    def test_build_failure_is_propagated(self):
        r, _ = self.host(names=["build"], enter_failure=37)
        self.assertEqual(r.returncode, 37)
        self.assertFalse((self.project / "dist").exists())

    def test_argument_validation_before_touching_container(self):
        for args in (["--jobs", "0"], ["--target", "invalid"], ["--target"]):
            r, calls = self.host(args)
            self.assertNotEqual(r.returncode, 0)
            self.assertEqual(calls, [])

    def test_source_archive_is_allowlisted_and_has_scripts(self):
        for n in ("target/secret", ".build/cache/secret", "dist/old.exe", "attachments/private"):
            f = self.project / n
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text("do not publish")
        dist = packager.package(self.project, [], "not-installed")
        archive = dist / ("MinifyAll-" + packager.version(self.project) + "-source.zip")
        with zipfile.ZipFile(archive) as z:
            self.assertIsNone(z.testzip())
            names = z.namelist()
            self.assertIn("MinifyAll/scripts/build-dist.sh", names)
            self.assertIn("MinifyAll/Cargo.lock", names)
            self.assertFalse(any("secret" in n or "/dist/" in n or "/.build/" in n for n in names))
            mode = z.getinfo("MinifyAll/scripts/build-dist.sh").external_attr >> 16
            self.assertTrue(mode & 0o111)

    def test_binary_packages_are_arch_checked_and_hash_verified(self):
        elf = bytearray(64)
        elf[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<H", elf, 18, 62)
        pe = bytearray(128)
        pe[:2] = b"MZ"
        struct.pack_into("<I", pe, 60, 64)
        pe[64:68] = b"PE\0\0"
        struct.pack_into("<H", pe, 68, 0x8664)
        pe[88:90] = b"\x0b\x02"
        linux, windows = self.base / "linux", self.base / "windows"
        linux.write_bytes(elf)
        windows.write_bytes(pe)
        dist = packager.package(self.project, [("linux-x64", linux), ("windows-x64", windows)], "not-installed")
        for line in (dist / "SHA256SUMS").read_text().splitlines():
            digest, name = line.split("  ", 1)
            self.assertEqual(hashlib.sha256((dist / name).read_bytes()).hexdigest(), digest)
        with zipfile.ZipFile(next(dist.glob("*-windows-x64.zip"))) as z:
            self.assertEqual(z.read("MinifyAll.exe"), pe)
        with tarfile.open(next(dist.glob("*-linux-x64.tar.gz"))) as t:
            member = next(m for m in t.getmembers() if m.name.endswith("/MinifyAll"))
            self.assertEqual(t.extractfile(member).read(), elf)
            self.assertTrue(member.mode & 0o111)
        # A wrong binary must not replace previous successfully-created outputs.
        old = (dist / "SHA256SUMS").read_bytes()
        windows.write_bytes(b"not PE")
        with self.assertRaises(ValueError):
            packager.package(self.project, [("windows-x64", windows)], "not-installed")
        self.assertEqual((dist / "SHA256SUMS").read_bytes(), old)


if __name__ == "__main__":
    unittest.main()
