"""Unsigned, single-wrapper 7z package for hosts providing their own Coreutils."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from package import LOCK, ROOT, VERSION, stage


def inventory(root):
    files = {}
    for path in root.rglob("*"):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError(f"unexpected runtime entry: {path.name}")
        if path.is_file():
            with path.open("rb") as source:
                files[path.relative_to(root)] = hashlib.file_digest(source, "sha256").hexdigest()
    return files


def check_runtime(folder, platform, binary):
    program = folder / binary
    caps = json.loads(subprocess.check_output([program, "capabilities"], timeout=15))
    windows = platform.startswith("windows-")
    required = {"ripgrep", "fastsh"} if windows else {"ripgrep", "fd", "jq"}
    configured = {name for name, fact in caps["components"].items() if fact["configured"]}
    if (caps["version"] != VERSION or caps["schemaVersion"] != 1
            or "{os}-{arch}".format(**caps["platform"]) != platform
            or caps["hostSupervisedExec"] != windows or configured != required
            or not all(caps["registry"][flag] for flag in ("batchSlice", "symbolOutline", "smartDiff"))):
        raise ValueError("extracted runtime capability mismatch")
    if not (folder / "LICENSE").is_file() or not (folder / "licenses/rust-dependencies.json").is_file():
        raise ValueError("missing runtime licenses")
    output = subprocess.check_output([program, "--root", folder, "exec", "--", "files",
                                      "--no-ignore", "--max-depth", "1", "--ext", "json", "."], timeout=15)
    if b"sources.json" not in output:
        raise ValueError("runtime file listing failed")
    if windows:
        with tempfile.TemporaryDirectory(prefix="runanvil text ") as tmp:
            (Path(tmp) / "input.txt").write_bytes(b"foo red\nfoo blue\n")
            (Path(tmp) / "data.json").write_bytes('{"field":"中文值"}'.encode())
            for argv, expected in [
                (["awk", "{print $2}", "input.txt"], "red\nblue"),
                (["sed", "s/foo/bar/g", "input.txt"], "bar red\nbar blue"),
                (["jq", "-r", ".field", "data.json"], "中文值"),
            ]:
                result = subprocess.check_output([program, "--root", tmp, "exec", "--", *argv], timeout=15)
                if result.decode().strip() != expected:
                    raise ValueError(f"unexpected {argv[0]} output")
                print(f"PASS {argv[0]}")
        for suite, case in [
            ("host_supervision_cli", "hosted_cli_with_verified_ripgrep_preserves_order_delimiters_and_exit_codes"),
            ("supervised_cli", "windows::packaged_backends_preserve_limits_quiet_mode_and_no_matches"),
        ]:
            result = subprocess.check_output(
                ["cargo", "test", "--locked", "--test", suite, case, "--", "--ignored", "--exact"],
                cwd=ROOT, env={**os.environ, "CARGO_TERM_COLOR": "never", "RUNANVIL_TEST_EXE": str(program)}, timeout=240)
            if b"1 passed" not in result:
                raise ValueError(f"packaged test did not run: {case}")
            print(f"PASS {case}")


def package_runtime(platform, output):
    archiver = shutil.which("7zz") or shutil.which("7z")
    if not archiver:
        raise FileNotFoundError("7zz or 7z required for runtime packaging")
    output.mkdir(parents=True, exist_ok=True)
    name = f"runanvil-runtime-{VERSION}-{platform}.7z"
    archive = output / name
    checksum = output / (name + ".sha256")
    if archive.exists() or checksum.exists():
        raise FileExistsError(name)
    with tempfile.TemporaryDirectory(prefix="runanvil runtime ", dir=output) as tmp:
        root = Path(tmp)
        source = root / "source"
        binary = stage(platform, source / "runanvil", runtime=True)
        staged = inventory(source)
        packed = root / name
        # Plain LZMA2, no architecture filters. Keep decoder memory bounded.
        subprocess.run([archiver, "a", "-t7z", "-mx=7", "-m0=LZMA2:d=16m", "-mf=off", "-ms=16m",
                        "-mmt=1", "-mtm=off", "-mta=off", "-mtc=off", "-bd", "-bb0", packed, "--", "runanvil"],
                       cwd=source, timeout=180, check=True)
        raw = sum((source / p).stat().st_size for p in staged)
        size = packed.stat().st_size
        if size > 10 * 1024**2 or raw > 26 * 1024**2:
            raise ValueError("runtime size budget exceeded")
        unpacked = root / "extracted"
        subprocess.run([archiver, "x", "-bd", "-bb0", "-y", f"-o{unpacked}", "--", packed],
                       cwd=root, timeout=90, check=True)
        if inventory(unpacked) != staged:
            raise ValueError("runtime archive round-trip mismatch")
        check_runtime(unpacked / "runanvil", platform, binary)
        digest = hashlib.sha256(packed.read_bytes()).hexdigest()
        packed.rename(archive)
        checksum.write_text(f"{digest}  {name}\n", encoding="ascii", newline="\n")
        print(f"{name} {size} compressed bytes / {raw} installed bytes, sha256={digest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("platform", choices=LOCK["platforms"])
    parser.add_argument("--output", type=Path, default=ROOT / "dist/runtime")
    parser.add_argument("--tag")
    args = parser.parse_args()
    if args.tag is not None and args.tag != f"runtime-v{VERSION}":
        parser.error("runtime tag must match Cargo.toml")
    package_runtime(args.platform, args.output.resolve())
