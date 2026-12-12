"""Exercise the offline installer with local synthetic archives only."""

import hashlib
import io
import json
import os
from pathlib import Path
import stat
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "integrations" / "omnidiff"))
import install as installer


def digest(data):
    return hashlib.sha256(data).hexdigest()


class InstallTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="runanvil offline ")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.base = self.root / "base"
        self.providers = self.base / "providers"
        self.components = self.base / "components"
        self.components.mkdir(parents=True)
        self.archive = self.root / "archive"
        self.binary = b"test fixture, never executed"

    def fixture(self, target="linux-x86_64", *, link=False):
        windows = target.startswith("windows-")
        suffix = ".exe" if windows else ""
        (self.base / ("runanvil" + suffix)).write_bytes(b"fixture")
        (self.components / "manifest.json").write_text(json.dumps({
            "schemaVersion": 1, "platform": target,
        }))
        name = "omnidiff" + suffix
        if windows:
            with zipfile.ZipFile(self.archive, "w") as z:
                info = zipfile.ZipInfo(name)
                if link:
                    info.external_attr = (stat.S_IFLNK | 0o777) << 16
                z.writestr(info, self.binary)
                z.writestr("../unwanted", b"ignored")
        else:
            with tarfile.open(self.archive, "w:gz") as z:
                info = tarfile.TarInfo(name)
                if link:
                    info.type = tarfile.SYMTYPE
                    info.linkname = "other"
                else:
                    info.size = len(self.binary)
                z.addfile(info, io.BytesIO(self.binary))
        self.entry = {"sha256": digest(self.archive.read_bytes()), "binarySha256": digest(self.binary)}
        self.enterContext(patch.object(installer, "native_platform", return_value=target))
        self.enterContext(patch.dict(installer.LOCK["platforms"], {target: self.entry}))
        return self.providers / name

    def install(self):
        return installer.install(self.base, self.archive)

    def test_lock(self):
        self.assertEqual(installer.LOCK["schemaVersion"], 1)
        self.assertEqual(set(installer.LOCK["platforms"]), {
            "windows-x86_64", "linux-aarch64", "linux-x86_64", "macos-aarch64", "macos-x86_64",
        })
        for target, entry in installer.LOCK["platforms"].items():
            self.assertTrue(entry["url"].startswith(
                "https://github.com/ivankovic/omnidiff/releases/download/v" + installer.LOCK["version"] + "/"))
            if target.startswith("linux-"):
                self.assertTrue(entry["url"].endswith("-linux-musl.tar.gz"))
            for key in ("sha256", "binarySha256"):
                self.assertRegex(entry[key], r"^[a-f0-9]{64}$")

    def test_tar_and_zip_install_once(self):
        for target in ("linux-x86_64", "windows-x86_64"):
            with self.subTest(target=target):
                path = self.fixture(target)
                self.assertEqual(self.install(), path)
                self.assertEqual(path.read_bytes(), self.binary)
                mtime = path.stat().st_mtime_ns
                self.assertEqual(self.install(), path)
                self.assertEqual(path.stat().st_mtime_ns, mtime)
                if os.name != "nt":
                    self.assertTrue(os.access(path, os.X_OK))
                self.assertFalse((self.base / "unwanted").exists())
                self.assertEqual(list(self.providers.iterdir()), [path])
                path.unlink()

    def test_unsupported_platform_and_mismatched_base(self):
        self.fixture()
        with patch.object(installer, "native_platform", return_value="windows-aarch64"):
            with self.assertRaisesRegex(ValueError, "no supported"):
                self.install()
        (self.components / "manifest.json").write_text('{"schemaVersion":1,"platform":"macos-x86_64"}')
        with self.assertRaisesRegex(ValueError, "base package"):
            self.install()
        self.assertFalse(self.providers.exists())

    def test_wrong_digests_leave_no_installation(self):
        self.fixture()
        self.entry["binarySha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "omnidiff SHA-256"):
            self.install()
        self.archive.write_bytes(b"invalid")
        with self.assertRaisesRegex(ValueError, "archive SHA-256"):
            self.install()
        self.assertFalse(self.providers.exists())

    def test_size_limits(self):
        self.fixture()
        for limit in ("ARCHIVE_LIMIT", "PROGRAM_LIMIT"):
            with patch.object(installer, limit, 1), self.assertRaises(ValueError):
                self.install()
        self.assertFalse(self.providers.exists())

    def test_archive_link(self):
        for target in ("linux-aarch64", "windows-x86_64"):
            self.fixture(target, link=True)
            with self.assertRaisesRegex(ValueError, "regular"):
                self.install()
        self.assertFalse(self.providers.exists())

    def test_existing_unknown_file_is_untouched(self):
        path = self.fixture()
        self.providers.mkdir()
        path.write_bytes(b"keep")
        with self.assertRaisesRegex(ValueError, "existing"):
            self.install()
        self.assertEqual(path.read_bytes(), b"keep")

    def test_linked_directory_and_destination(self):
        path = self.fixture()
        other = self.root / "other"
        other.mkdir()
        try:
            self.providers.symlink_to(other, target_is_directory=True)
        except OSError as exc:
            self.skipTest(f"symlinks unavailable: {exc}")
        with self.assertRaises(ValueError):
            self.install()
        self.assertFalse(list(other.iterdir()))
        self.providers.unlink()
        self.providers.mkdir()
        path.symlink_to(other / "missing")
        with self.assertRaises(ValueError):
            self.install()
        self.assertTrue(path.is_symlink())
        self.assertFalse(list(other.iterdir()))


if __name__ == "__main__":
    unittest.main()
