"""Build pinned command engines into the host runtime. No extraction at run time."""
from pathlib import Path
import json
import os
import zlib
import shutil
import subprocess
import tarfile
import tempfile

from package import ROOT, LOCK, fetch

CACHE = ROOT / ".runanvil"
TARGET = CACHE / "native/target"
SOURCES = {
    "fd": ("sharkdp/fd", "v10.5.2", "b2a287b3993768e0ec52f0852916917f23fb2a38"),
    "rg": ("BurntSushi/ripgrep", "16.0.0", "669cb4c755db20b26c3af3d923c042ae224c7496"),
    "fastsh": ("QwinkleTee/fastsh", "v1.4.3", "768c27c4c48845333852ad8a34e519568f15d468"),
}


def checkout(build, name):
    repo, tag, rev = SOURCES[name]
    source = CACHE / name
    if not source.exists():
        subprocess.run(["git", "clone", "--no-checkout", "--depth=1", "--branch", tag,
                        f"https://github.com/{repo}.git", source], check=True, timeout=180)
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip() != rev:
        raise ValueError(f"unexpected {name} revision")
    dest = build / name
    with tempfile.TemporaryFile() as stream:
        subprocess.run(["git", "archive", "--format=tar", rev], stdout=stream, check=True, cwd=source)
        stream.seek(0)
        with tarfile.open(fileobj=stream) as archive:
            archive.extractall(dest, filter="data")
    return dest


def edit(path, old, new, count=1):
    text = path.read_text("utf8")
    if text.count(old) != count:
        raise ValueError(f"unexpected source shape in {path}: {old}")
    path.write_text(text.replace(old, new), encoding="utf8", newline="\n")


def prepare(build):
    rg = checkout(build, "rg")
    edit(rg / "Cargo.toml", "[[bin]]", "[lib]\npath = \"crates/core/main.rs\"\n\n[[bin]]")
    # Never report the host repository's commit as ripgrep's own build ID.
    script = rg / "build.rs"
    text = script.read_text("utf8").split("fn set_git_revision_hash() {")[0]
    script.write_text(text + 'fn set_git_revision_hash() { println!("cargo:rustc-env=RIPGREP_BUILD_GIT_HASH='
                      + SOURCES["rg"][2][:10] + '"); }\n', "utf8")
    edit(rg / "crates/core/main.rs", "fn main() -> ExitCode", "pub fn main() -> ExitCode")
    edit(rg / "crates/core/flags/parse.rs", "std::env::args_os().skip(1)", "std::env::args_os().skip(2)", 2)
    fd = checkout(build, "fd")
    edit(fd / "Cargo.toml", "[[bin]]", "[lib]\npath = \"src/main.rs\"\n\n[[bin]]")
    edit(fd / "src/main.rs", "fn main() {", "pub fn main() {")
    edit(fd / "src/main.rs", "Opts::parse()",
         'Opts::parse_from(std::iter::once(std::ffi::OsString::from("fd")).chain(std::env::args_os().skip(2)))')
    fast = checkout(build, "fastsh")
    manifest = fast / "Cargo.toml"
    edit(manifest, "[package]", "[package]\nbuild = false")
    lines = manifest.read_text("utf8").splitlines()
    manifest.write_text("\n".join(line for line in lines if not line.startswith(
        ("rmcp =", "schemars =", "clap ="))) + "\n", "utf8")
    # Keep the upstream root, current-directory, raw-output and quiet CLI semantics.
    text = (fast / "src/main.rs").read_text("utf8")
    head = text[text.index("fn resolve_cli_root_from_env"):text.index("fn main() ->")]
    output = text[text.index("fn env_flag_truthy"):text.index("async fn async_main")]
    begin = text.index("            let resolved_root = resolve_cli_root(None)?;")
    end = text.index("            let sent_stdout_bytes", begin)
    run = text[begin:end].replace("let raw_bytes =", "let _raw_bytes =")
    fastlib = (ROOT / "scripts/fastsh.rs").read_text("utf8").replace("// UPSTREAM_HELPERS", head + output)
    (fast / "src/lib.rs").write_text(fastlib.replace("// UPSTREAM_RUN", run), "utf8")
    (build / "build.rs").write_text('fn main() { println!("cargo::rustc-cfg=runanvil_single"); }', "utf8")
    adapter = Path("integrations/omnidiff/lock.json")
    (build / adapter.parent).mkdir(parents=True, exist_ok=True)
    shutil.copyfile(ROOT / adapter, build / adapter)
    shutil.copytree(ROOT / "src", build / "src", dirs_exist_ok=True)
    shutil.copyfile(ROOT / "Cargo.toml", build / "Cargo.toml")
    with (build / "Cargo.toml").open("a", encoding="utf8") as f:
        f.write("""
[dependencies.miniz_oxide]
version = "0.8"

[target.'cfg(unix)'.dependencies.fd-find]
path = "fd"
default-features = false
features = ["completions"]

[dependencies.ripgrep]
path = "rg"

[target.'cfg(windows)'.dependencies.fastsh]
path = "fastsh"
""")


def prepare_jq(build, platform):
    source = fetch(LOCK["platforms"]["macos-x86_64"]["jq"])
    with tarfile.open(source, "r:gz") as archive:
        archive.extractall(build, filter="data")
    jq = build / ("jq-" + LOCK["versions"]["jq"])
    env = dict(os.environ, CFLAGS="-Os -fPIC")
    if platform.startswith("linux-"):
        env["CC"] = "musl-gcc"
    else:
        env["MACOSX_DEPLOYMENT_TARGET"] = "12.0"
    subprocess.run(["./configure", "--disable-docs", "--disable-shared", "--enable-static",
                    "--with-oniguruma=builtin"], cwd=jq, env=env, check=True, timeout=180)
    subprocess.run(["make", "-j3"], cwd=jq, env=env, check=True, timeout=300)
    # Build the original command entry with the same generated headers and options.
    edit(jq / "src/main.c", "int main(int argc, char* argv[]) {", "int runanvil_jq(int argc, char* argv[]) {")
    subprocess.run(["make", "-W", "src/main.c", "src/main.o"], cwd=jq, env=env, check=True, timeout=120)
    subprocess.run(["ar", "rcs", "libjqentry.a", "src/main.o"], cwd=jq, check=True)
    for path in ["libjqentry.a", ".libs/libjq.a", "vendor/oniguruma/src/.libs/libonig.a"]:
        shutil.copy2(jq / path, build)
    (build / "build.rs").write_text("""
fn main() {
    println!("cargo::rustc-cfg=runanvil_single");
    println!("cargo::rustc-link-search=native={}", env!("CARGO_MANIFEST_DIR"));
    for name in ["jqentry", "jq", "onig"] {
        println!("cargo::rustc-link-lib=static={name}");
    }
}
""", "utf8")
    return [jq / "COPYING", jq / "vendor/oniguruma/COPYING"]


def notices(build, target, extra):
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", target], cwd=build))
    records = []
    groups = {}

    def add(label, file):
        text = file.read_bytes().replace(b"\r\n", b"\n").strip()
        if not text:
            raise ValueError(f"empty notice: {label}")
        groups.setdefault(text, []).append(label)

    add("RunAnvil", ROOT / "LICENSE")
    for path in extra:
        add(str(path.relative_to(build)).replace("\\", "/"), path)
    for package in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        name = package["name"] + "-" + package["version"]
        records.append(f"{name} {package['license']} {package['repository'] or ''}")
        folder = Path(package["manifest_path"]).parent
        for pattern in ["LICENSE*", "COPYRIGHT*", "NOTICE*", "COPYING*"]:
            for file in sorted(folder.glob(pattern)):
                if file.is_file():
                    add(name + "/" + file.name, file)
    header = "\n".join(records).encode()
    payload = header + b"\n" + b"".join(
        b"\n" + ", ".join(names).encode() + b"\n" + text + b"\n" for text, names in groups.items())
    if len(payload) > 16 * 1024**2:
        raise ValueError("runtime notice limit exceeded")
    (build / "notices.deflate").write_bytes(zlib.compress(payload, 9, wbits=-15))
    return payload


def stage_standalone(platform, dest):
    CACHE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sources-", dir=CACHE) as temp:
        return compile_runtime(Path(temp), platform, dest)


def cargo_environment(target):
    # Only the single-file host build trades inlining for a smaller download.
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET), CARGO_PROFILE_RELEASE_OPT_LEVEL="s")
    if target == "aarch64-unknown-linux-musl":
        # ripgrep uses jemalloc on 64-bit musl. Its configure probes link
        # atomics too, so use ARMv8 instructions without GCC's outline helpers.
        key = "CFLAGS_aarch64_unknown_linux_musl"
        env[key] = (env.get(key, "") + " -mno-outline-atomics").strip()
    return env


def compile_runtime(build, platform, dest):
    from compat import inspect_program
    prepare(build)
    shutil.copy2(ROOT / "scripts/runtime.Cargo.lock", build / "Cargo.lock")
    target = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
    args = ["cargo", "build", "--release", "--locked"]
    folder = TARGET
    if platform.startswith("linux-"):
        target = target.replace("-linux-gnu", "-linux-musl")
        args.extend(["--target", target])
        folder /= target
    windows = platform.startswith("windows-")
    payload = notices(build, target, [] if windows else prepare_jq(build, platform))
    env = cargo_environment(target)
    if platform.startswith("macos-"):
        env["MACOSX_DEPLOYMENT_TARGET"] = "12.0"
    subprocess.run(args, cwd=build, check=True, timeout=1800, env=env)
    binary = "runanvil.exe" if windows else "runanvil"
    program = folder / "release" / binary
    inspect_program(program, platform)
    dest.mkdir(parents=True, exist_ok=False)
    shutil.copy2(program, dest / binary)
    return binary, payload
