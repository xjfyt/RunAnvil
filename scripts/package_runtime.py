"""Unsigned, single-wrapper 7z package for hosts providing their own Coreutils."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile

from package import LOCK, ROOT, VERSION
from standalone import stage_standalone


def runtime_digest(root, binary):
    """Reject even empty sidecar directories before hashing the sole executable."""
    folder = root / "runanvil"
    program = folder / binary
    for parent, expected in ((root, folder), (folder, program)):
        if ([p.name for p in parent.iterdir()] != [expected.name]
                or expected.is_symlink()
                or (os.name == "nt" and expected.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT)):
            raise ValueError("expected exactly one runtime executable")
        if expected == folder and not folder.is_dir():
            raise ValueError("invalid runtime directory")
    if not program.is_file() or not program.stat().st_size:
        raise ValueError("missing or empty runtime executable")
    with program.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def check_commands(program):
    """Check the extracted runtime without relying on a host Coreutils install."""
    with tempfile.TemporaryDirectory(prefix="runanvil smoke ") as tmp:
        root = Path(tmp).resolve()
        for name, text in [
            ("before.txt", "one\ntwo\nthree\n"),
            ("after.txt", "one\nother\nthree\n"),
            ("发票 示例.py", "def issue_invoice(entry, tax):\n    return entry + tax\n"),
            ("events.log", "ok\nok\nok\nfatal error\n"),
            ("日志 示例.txt", "before\nAPIxv1\nError api.v1\nlast\n"),
            ("sample.json", '{"text":"中文"}\n'),
        ]:
            (root / name).write_bytes(text.encode())

        def probe(argv, status=0, meaning=None, backend=None):
            result = subprocess.run([program, "--root", root, "exec", "--json", "--", *argv],
                                    capture_output=True, timeout=15)
            receipt = json.loads(result.stdout)
            if (result.returncode != status or receipt["exitCode"] != status
                    or receipt.get("exitMeaning") != meaning or receipt["termination"] != "exited"
                    or not receipt["captureComplete"] or receipt["stdoutTruncated"] or receipt["stderrTruncated"]
                    or (backend is not None and receipt["backend"] != backend)
                    or bool(receipt["stderrText"]) != (status == 2)):
                raise ValueError(f"unexpected runtime result for {argv}: {receipt}")
            return receipt["stdoutText"].strip()

        for command in [["files", "--ext", "py", "--limit", "1", "."], ["fd", "--glob", "*.py", "."]]:
            if Path(probe(command)).name != "发票 示例.py":
                raise ValueError(f"wrong file from {command[0]}")
        if "1: def issue_invoice(entry, tax)" not in probe(["outline", "--symbols", "--contains", "invoice", "发票 示例.py"]):
            raise ValueError("symbol name or line number mismatch")
        lines = probe(["slice", "--batch", "-C", "0", "before.txt:2", "after.txt:2", "before.txt:2"])
        if [line for line in lines.splitlines() if line.startswith("2:")] != ["2: two", "2: other", "2: two"]:
            raise ValueError("slice order or duplicate segment mismatch")
        compact = probe(["compact", "events.log"]).splitlines()
        if compact.count("ok") != 1 or compact[-1] != "fatal error":
            raise ValueError("log compaction mismatch")
        if probe(["ripgrep", "--no-config", "-n", "fatal", "events.log"]) != "4:fatal error":
            raise ValueError("search line number mismatch")
        # MiWork uses the rg selector. On Windows the ripgrep smoke test above
        # exercises a different component and cannot cover this command.
        engine = "fastsh" if os.name == "nt" else "ripgrep"
        for args, expected in [
            (["-ni", "-C", "1", "error"], "2-APIxv1\n3:Error api.v1\n4-last"),
            (["-nFi", "API.V1"], "3:Error api.v1"),
            (["-n", "-i", "-A", "1", "error"], "3:Error api.v1\n4-last"),
            (["-n", "-B1", "Error"], "2-APIxv1\n3:Error api.v1"),
        ]:
            if probe(["rg", *args, "日志 示例.txt"], backend=engine) != expected:
                raise ValueError(f"unexpected single-file rg output: {args}")
        if probe(["rg", "-ni", "absent", "日志 示例.txt"], 1, "noMatch", engine):
            raise ValueError("unexpected rg output without a match")
        for pattern, name in [("[", "日志 示例.txt"), ("error", "missing.log")]:
            if probe(["rg", "-n", pattern, name], 2, backend=engine):
                raise ValueError("unexpected rg output on failure")
        if probe(["jq", "-r", ".text", "sample.json"]) != "中文":
            raise ValueError("UTF-8 JSON mismatch")
        if probe(["diff", "--smart", "before.txt", "before.txt"]):
            raise ValueError("unexpected difference")
        if '2:1 "two" -> 2:1 "other"' not in probe(["diff", "--smart", "before.txt", "after.txt"], 1, "different"):
            raise ValueError("wrong change location")
        if probe(["files", "--quiet", "--ext", "absent", "."], 1, "noMatch"):
            raise ValueError("unexpected quiet output")
        probe(["diff", "--smart", "before.txt", "missing.txt"], 2)
        print("PASS 18 extracted host runtime commands")


def check_runtime(folder, platform, binary, notices):
    program = folder / binary
    windows = platform.startswith("windows-")
    full = json.loads(subprocess.check_output([program, "capabilities"], timeout=15))
    if windows:
        # The MiWork provisioner reads the compact receipt from a worker
        # without PATH or user environment settings.
        env = {"TMP": str(folder), "TEMP": str(folder)}
        if system_root := os.environ.get("SystemRoot"):
            env["SystemRoot"] = system_root
        compact = json.loads(subprocess.check_output(
            [program, "capabilities", "--compact"], cwd=folder, env=env, timeout=8))
    else:
        compact = json.loads(subprocess.check_output([program, "capabilities", "--compact"], timeout=8))
    caps = compact
    required = {"ripgrep", "fastsh"} if windows else {"ripgrep", "fd", "jq"}
    configured = {name for name, fact in caps["components"].items() if fact["configured"]}
    if (caps["runtimeLayout"] != "single-executable-v1"
            or caps["version"] != VERSION or caps["schemaVersion"] != 1
            or "{os}-{arch}".format(**caps["platform"]) != platform
            or caps["hostSupervisedExec"] != windows or configured != required
            or caps["registry"]["lsNames"] != windows
            or caps["registry"]["fileReaders"] != windows
            or not all(caps["registry"][flag] for flag in ("batchSlice", "symbolOutline", "smartDiff"))):
        raise ValueError("extracted runtime capability mismatch")
    fields = ("schemaVersion", "version", "platform", "runtimeLayout", "components", "hostSupervisedExec")
    if (any(full[key] != compact[key] for key in fields)
            or any(full["registry"][key] != compact["registry"][key]
                   for key in ("lsNames", "fileReaders", "batchSlice", "symbolOutline", "smartDiff"))):
        raise ValueError("compact and full capabilities disagree on the host contract")
    if subprocess.check_output([program, "--licenses"], timeout=15) != notices:
        raise ValueError("runtime notices mismatch")
    # The managed generation contains exactly one executable, even after use.
    if list(folder.iterdir()) != [program]:
        raise ValueError("unexpected runtime payload")
    if not windows:
        script = "rg --version && fd --version && jq --version"
        output = subprocess.check_output(
            [program, "--root", folder, "run", "--dialect", "posix", script], timeout=15)
        for name in ["ripgrep", "fd", "jq"]:
            if LOCK["versions"][name].encode() not in output:
                raise ValueError(f"wrong linked {name} version")
    with tempfile.TemporaryDirectory(prefix="runanvil untrusted ") as tmp:
        # A standalone binary must not bind optional manifests, even if supplied explicitly.
        result = subprocess.run([program, "--components", tmp, "capabilities"],
                                capture_output=True, timeout=8)
        if result.returncode != 125 or b"does not accept --components" not in result.stderr:
            raise ValueError("standalone runtime allowed external components")
    check_commands(program)
    if windows:
        with tempfile.TemporaryDirectory(prefix="runanvil text ") as tmp:
            (Path(tmp) / "input.txt").write_bytes(b"foo red\nfoo blue\n")
            (Path(tmp) / "data.json").write_bytes('{"field":"中文值"}'.encode())
            for argv, expected in [
                (["ls", "--names", "-1A"], "data.json\ninput.txt"),
                (["cat", "--read-file", "input.txt"], "foo red\nfoo blue"),
                (["head", "--read-file", "-n", "1", "input.txt"], "foo red"),
                (["tail", "--read-file", "-c", "5", "input.txt"], "blue"),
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
            ("host_supervision_cli", "hosted_fastsh_readers_preserve_raw_bytes_and_reject_follow_mode"),
            ("host_supervision_cli", "hosted_rg_preserves_context_and_distinguishes_errors"),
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
        binary, notices = stage_standalone(platform, source / "runanvil")
        staged = runtime_digest(source, binary)
        packed = root / name
        # Plain LZMA2, no architecture filters. Keep decoder memory bounded.
        subprocess.run([archiver, "a", "-t7z", "-mx=7", "-m0=LZMA2:d=16m", "-mf=off", "-ms=16m",
                        "-mmt=1", "-mtm=off", "-mta=off", "-mtc=off", "-bd", "-bb0", packed, "--", "runanvil"],
                       cwd=source, timeout=180, check=True)
        raw = (source / "runanvil" / binary).stat().st_size
        size = packed.stat().st_size
        if size > 10 * 1024**2 or raw > 26 * 1024**2:
            raise ValueError("runtime size budget exceeded")
        unpacked = root / "extracted"
        subprocess.run([archiver, "x", "-bd", "-bb0", "-y", f"-o{unpacked}", "--", packed],
                       cwd=root, timeout=90, check=True)
        if runtime_digest(unpacked, binary) != staged:
            raise ValueError("runtime archive round-trip mismatch")
        check_runtime(unpacked / "runanvil", platform, binary, notices)
        if runtime_digest(unpacked, binary) != staged:
            raise ValueError("runtime wrote files in its installation")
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
