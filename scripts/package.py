"""Build an archive from a native release and pinned upstream assets. Python 3.11+."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
import urllib.request
import zipfile

from compat import inspect_program

ROOT = Path(__file__).resolve().parents[1]
LOCK = json.loads((ROOT / "assets.lock.json").read_bytes())
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf8"))["package"]["version"]
LIMIT = 64 * 1024 * 1024
CACHE = ROOT / ".runanvil" / "assets"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fetch(entry):
    url = entry["url"]
    if not url.startswith(("https://github.com/", "https://raw.githubusercontent.com/",
                           "https://files.pythonhosted.org/packages/")):
        raise ValueError(f"unexpected source: {url}")
    CACHE.mkdir(parents=True, exist_ok=True)
    path = CACHE / entry["sha256"]
    if path.is_file():
        data = path.read_bytes()
    else:
        for attempt in range(3):
            try:
                with urllib.request.urlopen(url, timeout=60) as source:
                    data = source.read(LIMIT + 1)
                break
            except OSError:
                if attempt == 2:
                    raise
                time.sleep(2 ** attempt)
    if len(data) > LIMIT or not data or digest(data) != entry["sha256"]:
        raise ValueError(f"invalid asset: {url}")
    if not path.exists():
        with tempfile.NamedTemporaryFile(dir=CACHE, delete=False) as f:
            f.write(data)
        os.replace(f.name, path)
    return path


def unpack(entry, filename, licenses):
    """Read only requested regular files. Never extract archive-provided paths."""
    path = fetch(entry)
    url = entry["url"]
    if not url.endswith((".tar.gz", ".zip")):
        return path.read_bytes()
    zipped = url.endswith(".zip")
    with zipfile.ZipFile(path) if zipped else tarfile.open(path, "r:gz") as archive:
        found = {}
        for item in archive.infolist() if zipped else archive:
            name = item.filename if zipped else item.name
            if not zipped and not item.isfile():
                continue
            leaf = name.rsplit("/", 1)[-1]
            if leaf not in (filename, "LICENSE-MIT", "LICENSE-APACHE", "COPYING", "UNLICENSE"):
                continue
            if leaf in found or (item.file_size if zipped else item.size) > LIMIT:
                raise ValueError(f"invalid archive entry: {name}")
            with archive.open(item) if zipped else archive.extractfile(item) as source:
                found[leaf] = source.read(LIMIT + 1)
        data = found.pop(filename)
        if filename != "coreutils.exe" and "LICENSE-MIT" not in found:
            raise ValueError(f"missing upstream license: {url}")
        for leaf, text in found.items():
            (licenses / f"{filename}-{leaf}.txt").write_bytes(text)
        return data


def build_macos_jq(entry, licenses):
    """The upstream macOS releases require 14.0. Build jq and its regex engine together."""
    with tempfile.TemporaryDirectory(prefix="runanvil-jq-") as tmp:
        with tarfile.open(fetch(entry), "r:gz") as archive:
            archive.extractall(tmp, filter="data")
        source = Path(tmp) / ("jq-" + LOCK["versions"]["jq"])
        shutil.copyfile(source / "vendor/oniguruma/COPYING", licenses / "jq-oniguruma.txt")
        env = dict(os.environ, MACOSX_DEPLOYMENT_TARGET="12.0",
                   CFLAGS="-O2 -mmacosx-version-min=12.0", LDFLAGS="-mmacosx-version-min=12.0")
        subprocess.run(["./configure", "--disable-docs", "--disable-shared", "--enable-static",
                        "--with-oniguruma=builtin"], cwd=source, env=env, check=True, timeout=180)
        subprocess.run(["make", "-j3"], cwd=source, env=env, check=True, timeout=300)
        return (source / "jq").read_bytes()


def write_json(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf8", newline="\n")


def cargo_notices(licenses):
    target = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
    target = target.replace("-linux-gnu", "-linux-musl")
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", target], cwd=ROOT))
    records = []
    for package in meta["packages"]:
        if package["id"] == meta["resolve"]["root"]:
            continue
        key = package["name"] + "-" + package["version"]
        records.append({"name": key, "license": package["license"], "source": package["repository"]})
        root = Path(package["manifest_path"]).parent
        for file in sorted(root.glob("LICENSE*")):
            if file.is_file():
                shutil.copyfile(file, licenses / f"{key}-{file.name}")
    write_json(licenses / "rust-dependencies.json", records)


def stage(platform, dest, *, runtime=False):
    windows = platform.startswith("windows-")
    suffix = ".exe" if windows else ""
    binary = "runanvil" + suffix
    target = ROOT / "target"
    if platform.startswith("linux-"):
        target /= platform.split("-", 1)[1] + "-unknown-linux-musl"
    source = target / "release" / binary
    compatibility = {binary: inspect_program(source, platform)}
    caps = json.loads(subprocess.check_output([source, "capabilities"]))
    if caps["version"] != VERSION or "{os}-{arch}".format(**caps["platform"]) != platform:
        raise ValueError("cargo version or native target mismatch")
    dest.mkdir(parents=True, exist_ok=False)
    components = dest / "components"
    components.mkdir()
    licenses = dest / "licenses"
    licenses.mkdir()
    shutil.copy2(source, dest / binary)
    shutil.copyfile(ROOT / "LICENSE", dest / "LICENSE")
    if not runtime:
        shutil.copyfile(ROOT / "README.md", dest / "README.md")
        shutil.copytree(ROOT / "docs", dest / "docs", ignore=shutil.ignore_patterns(".*"))
        clients = Path("clients/node")
        (dest / clients).mkdir(parents=True)
        for script in ["runanvil.mjs", "example.mjs", "bench.mjs", "git-status.mjs"]:
            shutil.copyfile(ROOT / clients / script, dest / clients / script)
        adapter = Path("integrations/omnidiff")
        (dest / adapter).mkdir(parents=True)
        for file in ["install.py", "lock.json"]:
            shutil.copyfile(ROOT / adapter / file, dest / adapter / file)
    manifest = {"schemaVersion": 1, "platform": platform}
    assets = LOCK["platforms"][platform]
    if runtime and windows:
        # This host profile relies on its own Coreutils installation.
        assets = {key: assets[key] for key in ("ripgrep", "fastsh")}
    notices = {key: value for key, value in LOCK["notices"].items() if key.split("-")[0] in assets}
    for key, entry in notices.items():
        shutil.copyfile(fetch(entry), licenses / f"{key}.txt")
    cargo_notices(licenses)
    for key, entry in assets.items():
        filename = ("rg" if key == "ripgrep" else key) + suffix
        if entry.get("build") == "macos-source" and key == "jq" and platform.startswith("macos-"):
            data = build_macos_jq(entry, licenses)
        else:
            data = unpack(entry, filename, licenses)
        program = components / filename
        program.write_bytes(data)
        program.chmod(0o755)
        compatibility[filename] = inspect_program(program, platform)
        if key == "jq":
            reported = subprocess.check_output([program, "--version"], text=True).strip()
            if reported != "jq-" + LOCK["versions"]["jq"]:
                raise ValueError(f"unexpected jq version {reported}")
        manifest[key] = {"version": LOCK["versions"][key], "sha256": digest(data)}
    write_json(components / "manifest.json", manifest)
    write_json(dest / "sources.json", {
        "version": VERSION, "platform": platform, "binarySha256": digest(source.read_bytes()),
        "assets": assets, "notices": notices, "compatibility": compatibility,
    })
    return binary


def package(platform, output):
    name = f"runanvil-{VERSION}-{platform}"
    folder = output / name
    windows = platform.startswith("windows-")
    archive = output / (name + (".zip" if windows else ".tar.gz"))
    if archive.exists():
        raise FileExistsError(archive)
    binary = stage(platform, folder)
    files = sorted(p for p in folder.rglob("*") if p.is_file())
    if windows:
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for p in files:
                z.write(p, p.relative_to(output))
    else:
        with tarfile.open(archive, "x:gz", compresslevel=9) as z:
            for p in files:
                z.add(p, arcname=p.relative_to(output))
    size = archive.stat().st_size
    raw = sum(p.stat().st_size for p in files)
    print(f"{archive.name} {size} compressed bytes / {raw} installed bytes", flush=True)
    if size > (16 if windows else 8) * 1024**2 or raw > (36 if windows else 18) * 1024**2:
        raise ValueError("distribution size budget exceeded")
    # Exercise what consumers unpack, not the build directory.
    with tempfile.TemporaryDirectory(prefix="runanvil unpack ") as tmp:
        if windows:
            with zipfile.ZipFile(archive) as z:
                z.extractall(tmp)
        else:
            with tarfile.open(archive) as z:
                z.extractall(tmp, filter="data")
        unpacked = Path(tmp) / name
        for p in files:
            if digest((unpacked / p.relative_to(folder)).read_bytes()) != digest(p.read_bytes()):
                raise ValueError(f"round-trip mismatch: {p.name}")
        subprocess.run(["node", ROOT / "scripts/test-client.mjs", unpacked / binary, "--packaged"],
                       cwd=ROOT, check=True, timeout=180)
        # Only local fixtures run during packaging. Never call Codex or assert timings here.
        for bench in ["bench-resident.mjs", "bench-agent-navigation.mjs"]:
            subprocess.run(["node", ROOT / "scripts" / bench, unpacked / binary, "--smoke"],
                           cwd=ROOT, check=True, timeout=120)
        tests = ["test-package", "test-protocol", "test-workspace", "test-git-status", "test-resident"]
        if windows:
            # Only the extracted distribution provides a verified ripgrep next to the CLI.
            subprocess.run(["cargo", "test", "--locked", "--test", "host_supervision_cli",
                            "--", "--include-ignored"],
                           cwd=ROOT, check=True, timeout=180,
                           env={**os.environ, "RUNANVIL_TEST_EXE": str(unpacked / binary)})
            subprocess.run(["cargo", "test", "--locked", "--test", "supervised_cli",
                            "windows::packaged_backends_preserve_limits_quiet_mode_and_no_matches", "--",
                            "--ignored", "--exact"],
                           cwd=ROOT, check=True, timeout=180,
                           env={**os.environ, "RUNANVIL_TEST_EXE": str(unpacked / binary)})
            tests.append("test-staged")
        for test in tests:
            subprocess.run(["node", ROOT / "scripts" / (test + ".mjs"), unpacked / binary],
                           cwd=ROOT, check=True, timeout=240)
    (output / (archive.name + ".sha256")).write_text(
        f"{digest(archive.read_bytes())}  {archive.name}\n", encoding="utf8", newline="\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("platform", choices=LOCK["platforms"])
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    args = parser.parse_args()
    package(args.platform, args.output.resolve())
