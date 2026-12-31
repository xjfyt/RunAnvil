"""Offline checks for the host runtime build and its public packaging contract."""
import json
import os
from pathlib import Path
import tempfile
import tomllib
import unittest
from unittest.mock import patch
import zlib

from package import ROOT, LOCK, VERSION
from package_runtime import runtime_digest
from standalone import SOURCES, cargo_environment, edit, notices


class StandaloneTests(unittest.TestCase):
    def test_size_profile_is_scoped_to_host_builds(self):
        with patch.dict("os.environ", {"CARGO_PROFILE_RELEASE_OPT_LEVEL": "3"}):
            for target in ("x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-unknown-linux-musl"):
                self.assertEqual(cargo_environment(target)["CARGO_PROFILE_RELEASE_OPT_LEVEL"], "s")
            self.assertEqual(os.environ["CARGO_PROFILE_RELEASE_OPT_LEVEL"], "3")

    def test_host_package_has_only_the_executable(self):
        for binary in ("runanvil.exe", "runanvil"):
            with self.subTest(binary=binary), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                folder = root / "runanvil"
                folder.mkdir()
                exe = folder / binary
                exe.write_bytes(b"worker")
                digest = runtime_digest(root, binary)
                for extra in (folder / "licenses", folder / "components", root / "docs"):
                    extra.mkdir()
                    with self.assertRaises(ValueError):
                        runtime_digest(root, binary)
                    extra.rmdir()
                for extra in (folder / "LICENSE", root / "README", folder / "worker.dll"):
                    extra.touch()
                    with self.assertRaises(ValueError):
                        runtime_digest(root, binary)
                    extra.unlink()
                exe.write_bytes(b"replacement")
                self.assertNotEqual(digest, runtime_digest(root, binary))
                exe.write_bytes(b"")
                with self.assertRaises(ValueError):
                    runtime_digest(root, binary)

    def test_jemalloc_atomics_only_for_linux_arm64_musl(self):
        key = "CFLAGS_aarch64_unknown_linux_musl"
        with patch("standalone.os.environ", {"CFLAGS": "-g", key: "-fPIC"}):
            env = cargo_environment("aarch64-unknown-linux-musl")
            self.assertEqual(env["CFLAGS"], "-g")
            self.assertEqual(env[key], "-fPIC -mno-outline-atomics")
            for target in ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin"):
                self.assertEqual(cargo_environment(target)[key], "-fPIC")
        with patch("standalone.os.environ", {}):
            self.assertEqual(cargo_environment("aarch64-unknown-linux-musl")[key], "-mno-outline-atomics")

    def test_lock(self):
        lock = tomllib.loads((ROOT / "scripts/runtime.Cargo.lock").read_text("utf8"))
        versions = {p["name"]: p["version"] for p in lock["package"] if "source" not in p}
        self.assertEqual(versions["runanvil"], VERSION)
        for name, package, key in [("fastsh", "fastsh", "fastsh"),
                                   ("rg", "ripgrep", "ripgrep"), ("fd", "fd-find", "fd")]:
            self.assertEqual(versions[package], LOCK["versions"][key])
            self.assertEqual(versions[package], SOURCES[name][1].removeprefix("v"))
            self.assertRegex(SOURCES[name][2], r"^[0-9a-f]{40}$")
        for package in lock["package"]:
            if "source" in package:
                self.assertRegex(package["checksum"], r"^[0-9a-f]{64}$")

    def test_unknown_source_shapes_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            file = Path(tmp) / "source.rs"
            file.write_text("from from")
            for text in ["from", "missing"]:
                with self.assertRaises(ValueError):
                    edit(file, text, "to")
            self.assertEqual(file.read_text(), "from from")

    def test_embedded_notice_deduplication(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            packages = []
            for key in ("first", "second"):
                folder = root / key
                folder.mkdir()
                (folder / "LICENSE").write_bytes(b"identical permission\n")
                packages.append({"name": key, "version": "1", "license": "MIT", "repository": "",
                                 "manifest_path": str(folder / "Cargo.toml")})
            with patch("standalone.subprocess.check_output", return_value=json.dumps({"packages": packages})):
                data = notices(root, "fixture", [])
            self.assertEqual(data, zlib.decompress((root / "notices.deflate").read_bytes(), -15))
            self.assertEqual(data.count(b"identical permission"), 1)
            for name in [b"first-1/LICENSE", b"second-1/LICENSE", b"RunAnvil"]:
                self.assertIn(name, data)


if __name__ == "__main__":
    unittest.main()
