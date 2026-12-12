"""Verify a user-supplied OmniDiff release archive and install its executable offline."""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import stat
import sys
import tarfile
import tempfile
import zipfile

LOCK = json.loads(Path(__file__).with_name("lock.json").read_bytes())
ARCHIVE_LIMIT = 16 * 1024**2
PROGRAM_LIMIT = 64 * 1024**2


def native_platform():
    system = {"win32": "windows", "darwin": "macos", "linux": "linux"}.get(sys.platform, sys.platform)
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    return f"{system}-{arch}"


def check_path(path, *, directory=False):
    info = path.lstat()
    reparse = getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    matches = stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode)
    if not matches or reparse:
        raise ValueError(f"expected a real {'directory' if directory else 'file'}: {path}")
    return info


def read_file(path, limit):
    if check_path(path).st_size > limit:
        raise ValueError(f"file exceeds size limit: {path}")
    with path.open("rb") as source:
        data = source.read(limit + 1)
    if not 0 < len(data) <= limit:
        raise ValueError(f"unexpected file size: {path}")
    return data


def verify(data, expected, label):
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f"{label} SHA-256 mismatch")


def read_binary(path, entry, name):
    data = read_file(path, ARCHIVE_LIMIT)
    verify(data, entry["sha256"], "archive")
    # Only read the expected regular file. No archive path becomes an output path.
    stream = io.BytesIO(data)
    if name.endswith(".exe"):
        with zipfile.ZipFile(stream) as archive:
            matches = [item for item in archive.infolist() if item.filename == name]
            if len(matches) != 1 or stat.S_IFMT(matches[0].external_attr >> 16) not in (0, stat.S_IFREG):
                raise ValueError(f"expected one regular {name}")
            if matches[0].file_size > PROGRAM_LIMIT:
                raise ValueError("oversized OmniDiff executable")
            with archive.open(matches[0]) as source:
                binary = source.read(PROGRAM_LIMIT + 1)
    else:
        with tarfile.open(fileobj=stream, mode="r:gz") as archive:
            matches = [item for item in archive if item.name == name]
            if len(matches) != 1 or not matches[0].isfile():
                raise ValueError(f"expected one regular {name}")
            if matches[0].size > PROGRAM_LIMIT:
                raise ValueError("oversized OmniDiff executable")
            with archive.extractfile(matches[0]) as source:
                binary = source.read(PROGRAM_LIMIT + 1)
    if not 0 < len(binary) <= PROGRAM_LIMIT:
        raise ValueError("unexpected OmniDiff executable size")
    verify(binary, entry["binarySha256"], name)
    return binary


def install(base, archive):
    target = native_platform()
    entry = LOCK["platforms"].get(target)
    if not entry:
        raise ValueError(f"no supported OmniDiff {LOCK['version']} archive for {target}")
    suffix = ".exe" if target.startswith("windows-") else ""
    base = base.absolute()
    for directory in [*reversed(base.parents), base, base / "components"]:
        check_path(directory, directory=True)
    check_path(base / ("runanvil" + suffix))
    manifest = json.loads(read_file(base / "components" / "manifest.json", 16 * 1024))
    if not isinstance(manifest, dict) or manifest.get("schemaVersion") != 1 or manifest.get("platform") != target:
        raise ValueError(f"expected a RunAnvil base package for {target}")

    name = "omnidiff" + suffix
    binary = read_binary(archive, entry, name)
    directory = base / "providers"
    directory.mkdir(exist_ok=True)
    check_path(directory, directory=True)
    dest = directory / name
    if dest.exists() or dest.is_symlink():
        verify(read_file(dest, PROGRAM_LIMIT), entry["binarySha256"], f"existing {name}")
        if os.name != "nt" and not os.access(dest, os.X_OK):
            raise ValueError(f"existing file is not executable: {dest}")
        return dest

    # Publish only the verified, complete file. Neither operation replaces a concurrent installation.
    temp = tempfile.NamedTemporaryFile(dir=directory, prefix=".omnidiff-", delete=False)
    staged = Path(temp.name)
    try:
        with temp:
            temp.write(binary)
            if os.name != "nt":
                os.fchmod(temp.fileno(), 0o755)
        if os.name == "nt":
            os.rename(staged, dest)
        else:
            os.link(staged, dest)
    finally:
        staged.unlink(missing_ok=True)
    return dest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path, help="extracted RunAnvil base directory")
    parser.add_argument("archive", type=Path, help="local official OmniDiff release ZIP or tar.gz")
    args = parser.parse_args()
    try:
        print(install(args.base, args.archive))
    except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as exc:
        parser.error(str(exc))
