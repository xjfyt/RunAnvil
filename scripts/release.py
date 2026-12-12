"""Validate the release ref and use the same six names for build and publication."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re

from package import VERSION

RUNNERS = {
    "linux-x86_64": "ubuntu-24.04",
    "linux-aarch64": "ubuntu-24.04-arm",
    "windows-x86_64": "windows-2025",
    "windows-aarch64": "windows-11-arm",
    "macos-x86_64": "macos-15-intel",
    "macos-aarch64": "macos-15",
}
NUMBER = r"(?:0|[1-9][0-9]*)"
TAG = re.compile(rf"v?({NUMBER}\.{NUMBER}\.{NUMBER})(?:\.{NUMBER})?(-(alpha|beta)\.{NUMBER})?")


def validate(tag, version=VERSION):
    match = TAG.fullmatch(tag)
    if not match or match[1] + (match[2] or "") != version:
        raise ValueError(f"expected a version tag matching {version}")
    return bool(match[2])


def matrix(target):
    if target != "all" and target not in RUNNERS:
        raise ValueError(f"unknown target: {target}")
    return {"include": [{"platform": name, "runner": runner}
                         for name, runner in RUNNERS.items() if target in ("all", name)]}


def validate_runtime(tag, version=VERSION):
    if tag != "runtime-v" + version:
        raise ValueError("runtime tag must match Cargo.toml")
    return validate(tag.removeprefix("runtime-"), version)


def verify(directory, *, runtime=False):
    checksums = []
    expected = set()
    for target in RUNNERS:
        if runtime:
            expected.add(f"runanvil-runtime-{VERSION}-{target}.7z")
            continue
        ext = ".zip" if target.startswith("windows-") else ".tar.gz"
        for prefix in ("runanvil", "runanvil-extras"):
            expected.add(f"{prefix}-{VERSION}-{target}{ext}")
    allowed = expected | {name + ".sha256" for name in expected} | {"SHA256SUMS"}
    if any(p.is_symlink() or not p.is_file() or p.name not in allowed for p in directory.iterdir()):
        raise ValueError("unexpected release file")
    for name in sorted(expected):
        archive = directory / name
        if not archive.stat().st_size:
            raise ValueError(f"empty archive: {name}")
        checksum = f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {name}\n"
        if checksum != (directory / (name + ".sha256")).read_text(encoding="utf8"):
            raise ValueError(f"invalid archive checksum: {name}")
        checksums.append(checksum)
    (directory / "SHA256SUMS").write_text("".join(checksums), encoding="ascii", newline="\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--verify", type=Path)
    parser.add_argument("--runtime", action="store_true")
    args = parser.parse_args()
    if args.verify:
        verify(args.verify, runtime=args.runtime)
    else:
        pushed = os.environ["GITHUB_EVENT_NAME"] == "push"
        check_tag = validate_runtime if args.runtime else validate
        pre = pushed and check_tag(os.environ["GITHUB_REF_NAME"])
        jobs = matrix("all" if pushed else os.environ.get("BUILD_TARGET", "all"))
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf8") as out:
            print("matrix=" + json.dumps(jobs), file=out)
            print(f"prerelease={str(pre).lower()}", file=out)
