"""Build and exercise the optional extras archive alongside a verified base package."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

from compat import inspect_program
from package import LIMIT, ROOT, VERSION, digest, fetch, unpack, write_json

LOCK = json.loads((ROOT / "extras.lock.json").read_bytes())


def build_goawk(entry, program):
    """Windows ARM64 lacks an upstream build. This module uses only the Go standard library."""
    env = dict(os.environ, GOOS="windows", GOARCH="arm64", CGO_ENABLED="0", GOFLAGS="",
               GOENV="off", GOPROXY="off", GOSUMDB="off", GOWORK="off", GOTOOLCHAIN="local")
    version = subprocess.check_output(["go", "env", "GOVERSION"], env=env, text=True).strip()
    if version != entry["build"]:
        raise ValueError(f"expected {entry['build']}, found {version}")
    prefix = "goawk-" + Path(entry["url"]).stem + "/"
    with tempfile.TemporaryDirectory(prefix="goawk ") as tmp, zipfile.ZipFile(fetch(entry)) as source:
        for item in source.infolist():
            name = item.filename.removeprefix(prefix)
            if name == item.filename or name.endswith("_test.go"):
                continue
            if not re.fullmatch(r"go\.mod|goawk\.go|(?:internal|interp|lexer|parser)/(?:\w+/)*\w+\.go", name):
                continue
            dest = Path(tmp) / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(source.read(item))
        subprocess.run(["go", "build", "-trimpath", "-buildvcs=false", "-ldflags=-s -w",
                        "-o", program.resolve(), "."], cwd=tmp, env=env, check=True, timeout=300)


def read_program(key, suffix, entry, licenses):
    if key in ("fdfind", "jqfull"):
        return unpack(entry, ("fd" if key == "fdfind" else "jq") + suffix, licenses)
    # The ast-grep ZIP also ships sg. Keep only the canonical executable.
    filename = {"astgrep": "ast-grep", "goawk": "goawk"}[key] + suffix
    path = fetch(entry)
    wheel = entry["url"].endswith(".whl")
    if wheel or entry["url"].endswith(".zip"):
        with zipfile.ZipFile(path) as archive:
            if wheel:
                # Extract a standalone manylinux executable. Never invoke pip or wheel scripts.
                prefix = "ast_grep_cli-" + LOCK["versions"]["astgrep"]
                filename = prefix + ".data/scripts/ast-grep"
                info = prefix + ".dist-info"
                if digest(archive.read(info + "/licenses/LICENSE")) != LOCK["notices"]["astgrep"]["sha256"]:
                    raise ValueError("ast-grep wheel license mismatch")
                sbom = archive.read(info + "/sboms/ast-grep.cyclonedx.json")
                (licenses / "ast-grep.cyclonedx.json").write_bytes(sbom)
            if archive.getinfo(filename).file_size > LIMIT:
                raise ValueError(f"oversized archive member: {filename}")
            return archive.read(filename)
    with tarfile.open(path, "r:gz") as archive:
        item = archive.getmember(filename)
        if not item.isfile() or item.size > LIMIT:
            raise ValueError(f"invalid archive member: {filename}")
        with archive.extractfile(item) as source:
            return source.read(LIMIT + 1)


def stage(platform, dest):
    suffix = ".exe" if platform.startswith("windows-") else ""
    assets = LOCK["platforms"][platform]
    manifest = {"schemaVersion": 1, "platform": platform}
    reports = {}
    dest.mkdir()
    shutil.copyfile(ROOT / "LICENSE", dest / "LICENSE")
    licenses = dest / "licenses"
    licenses.mkdir()
    notices = {key: entry for key, entry in LOCK["notices"].items() if key.split("-")[0] in assets}
    for key, entry in notices.items():
        shutil.copyfile(fetch(entry), licenses / f"{key}.txt")
    for key, entry in assets.items():
        program = dest / (key + suffix)
        if "build" in entry:
            if (key, platform) != ("goawk", "windows-aarch64"):
                raise ValueError(f"unexpected build: {key} for {platform}")
            build_goawk(entry, program)
        else:
            program.write_bytes(read_program(key, suffix, entry, licenses))
        program.chmod(0o755)
        reports[key] = inspect_program(program, platform)
        manifest[key] = {"version": LOCK["versions"][key], "sha256": digest(program.read_bytes())}
    write_json(dest / "manifest.json", manifest)
    write_json(dest / "sources.json", {
        "version": VERSION, "platform": platform, "assets": assets,
        "notices": notices, "compatibility": reports,
    })


def compress(platform, folder, archive):
    windows = platform.startswith("windows-")
    files = sorted(p for p in folder.rglob("*") if p.is_file())
    if windows:
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for p in files:
                z.write(p, p.relative_to(folder.parent))
    else:
        with tarfile.open(archive, "x:gz", compresslevel=9) as z:
            for p in files:
                z.add(p, arcname=p.relative_to(folder.parent))
    size = archive.stat().st_size
    raw = sum(p.stat().st_size for p in files)
    print(f"{archive.name} {size} compressed bytes / {raw} installed bytes", flush=True)
    if size > (14 if windows else 12) * 1024**2 or raw > (68 if windows else 60) * 1024**2:
        raise ValueError("extras size budget exceeded")
    return files


def package(platform, output):
    windows = platform.startswith("windows-")
    binary = "runanvil.exe" if windows else "runanvil"
    base = output / f"runanvil-{VERSION}-{platform}"
    if not (base / binary).is_file() or (base / "extras").exists():
        raise ValueError(f"expected a clean base package at {base}")
    name = f"runanvil-extras-{VERSION}-{platform}" + (".zip" if windows else ".tar.gz")
    archive = output / name
    checksum = output / (name + ".sha256")
    if archive.exists() or checksum.exists():
        raise FileExistsError(archive)
    with tempfile.TemporaryDirectory(prefix="runanvil extras ") as tmp:
        folder = Path(tmp) / "extras"
        stage(platform, folder)
        candidate = Path(tmp) / name
        files = compress(platform, folder, candidate)
        installed = shutil.copytree(base, Path(tmp) / "runtime")
        if windows:
            with zipfile.ZipFile(candidate) as z:
                z.extractall(installed)
        else:
            with tarfile.open(candidate) as z:
                z.extractall(installed, filter="data")
        for p in files:
            if digest((installed / p.relative_to(tmp)).read_bytes()) != digest(p.read_bytes()):
                raise ValueError(f"round-trip mismatch: {p.name}")
        subprocess.run(["node", ROOT / "scripts/test-extras.mjs", base / binary, installed / binary],
                       cwd=ROOT, check=True, timeout=240)
        shutil.copyfile(candidate, archive)
    checksum.write_text(f"{digest(archive.read_bytes())}  {name}\n", encoding="ascii", newline="\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=LOCK["platforms"])
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    args = parser.parse_args()
    package(args.platform, args.output.resolve())
