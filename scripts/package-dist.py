#!/usr/bin/env python3
"""Package selected, already-built binaries and an allowlisted source snapshot.

No third-party Python dependencies; works on Python 3.9+.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tarfile
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def version(root):
    manifest = (root / "Cargo.toml").read_text(encoding="utf-8")
    package = manifest.split("[package]", 1)[1].split("\n[", 1)[0]
    match = re.search(r'^version\s*=\s*"([0-9][A-Za-z0-9.+-]*)"', package, re.M)
    if not match:
        raise ValueError("Cannot read safe package version from Cargo.toml")
    return match.group(1)


def sources(root):
    files = []
    for name in ("Cargo.toml", "Cargo.lock", "README.md", "CHANGELOG.md", "VALIDATION.md", ".gitignore"):
        f = root / name
        if f.is_file():
            files.append(f)
    for folder in ("src", "tests", "scripts", ".github"):
        for f in (root / folder).rglob("*"):
            if f.is_file() and not f.is_symlink() and "__pycache__" not in f.parts and f.suffix != ".pyc":
                files.append(f)
    return sorted(files)


def zip_files(path, files):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for source, name in files:
            archive.write(source, name)
    with zipfile.ZipFile(path) as archive:
        bad = archive.testzip()
        if bad:
            raise ValueError(f"ZIP integrity failure: {bad}")


def inspect_binary(path, platform):
    with path.open("rb") as stream:
        h = stream.read(64)
        if platform == "linux-x64":
            if len(h) < 20 or h[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", h, 18)[0] != 62:
                raise ValueError(f"Not a Linux x64 ELF binary: {path}")
        else:
            if len(h) != 64 or h[:2] != b"MZ":
                raise ValueError(f"Not a Windows executable: {path}")
            stream.seek(struct.unpack_from("<I", h, 60)[0])
            pe = stream.read(26)
            if len(pe) != 26 or pe[:4] != b"PE\0\0" or struct.unpack_from("<H", pe, 4)[0] != 0x8664 or pe[24:26] != b"\x0b\x02":
                raise ValueError(f"Not a Windows x64 PE32+ binary: {path}")


def command_output(command):
    try:
        p = subprocess.run(command, capture_output=True, text=True, timeout=20, check=True)
        return p.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return "unavailable"


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def package(root, binaries, toolchain, tests_state="not-run-by-packager", build_method="packaging-existing-artifacts"):
    release = version(root)
    # Validate all inputs before replacing existing distributions.
    for platform, binary in binaries:
        inspect_binary(binary, platform)
    dist = root / "dist"
    dist.mkdir(exist_ok=True)
    produced = []
    with tempfile.TemporaryDirectory(prefix=".package-", dir=dist) as temporary:
        stage = Path(temporary)
        source_zip = stage / f"MinifyAll-{release}-source.zip"
        zip_files(source_zip, [(f, "MinifyAll/" + f.relative_to(root).as_posix()) for f in sources(root)])
        produced.append(source_zip)
        build_info = {
            "version": release,
            "platforms": [platform for platform, _ in binaries],
            "rust_toolchain": toolchain,
            "rustc": command_output(["rustup", "run", toolchain, "rustc", "-vV"]),
            "container_os": Path("/etc/os-release").read_text() if Path("/etc/os-release").exists() else "unknown",
            "panic": "unwind",
            "tests": tests_state,
            "build_method": build_method,
            "windows_execution_tested": False,
        }
        info = stage / "BUILDINFO.json"
        info.write_text(json.dumps(build_info, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        produced.append(info)
        for platform, binary in binaries:
            name = "MinifyAll.exe" if platform == "windows-x64" else "MinifyAll"
            folder = stage / platform
            folder.mkdir()
            copied = folder / name
            shutil.copy2(binary, copied)
            copied.chmod(0o755)
            content = [(copied, name)]
            for filename in ("README.md", "CHANGELOG.md", "VALIDATION.md"):
                if (root / filename).is_file():
                    content.append((root / filename, filename))
            content.append((info, "BUILDINFO.json"))
            prefix = f"MinifyAll-{release}-{platform}"
            if platform == "windows-x64":
                archive = stage / (prefix + ".zip")
                zip_files(archive, content)
            else:
                archive = stage / (prefix + ".tar.gz")
                with tarfile.open(archive, "w:gz", compresslevel=9) as tar:
                    for f, label in content:
                        tar.add(f, arcname=prefix + "/" + label, recursive=False)
                with tarfile.open(archive, "r:gz") as tar:
                    for member in tar.getmembers():
                        if member.isfile():
                            with tar.extractfile(member) as f:
                                while f.read(1024 * 1024):
                                    pass
            produced.extend([copied, archive])
        checksums = stage / "SHA256SUMS"
        checksums.write_text("".join(sha256(f) + "  " + f.relative_to(stage).as_posix() + "\n" for f in produced), encoding="utf-8")
        produced.append(checksums)
        for f in produced:
            dest = dist / f.relative_to(stage)
            dest.parent.mkdir(parents=True, exist_ok=True)
            os.replace(f, dest)
            print(dest)
    return dist


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--linux-binary", type=Path)
    parser.add_argument("--windows-binary", type=Path)
    parser.add_argument("--toolchain", default="1.100.0")
    parser.add_argument("--tests-state", choices=("passed", "skipped", "not-run-by-packager"), default="not-run-by-packager")
    parser.add_argument("--build-method", default="packaging-existing-artifacts")
    args = parser.parse_args()
    binaries = []
    if args.linux_binary:
        binaries.append(("linux-x64", args.linux_binary))
    if args.windows_binary:
        binaries.append(("windows-x64", args.windows_binary))
    package(ROOT, binaries, args.toolchain, args.tests_state, args.build_method)


if __name__ == "__main__":
    main()
