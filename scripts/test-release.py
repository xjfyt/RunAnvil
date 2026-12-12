import hashlib
from pathlib import Path
import tempfile
import unittest

from package import LOCK, VERSION
from extras import LOCK as EXTRAS
from release import RUNNERS, matrix, validate, verify


class ReleaseTest(unittest.TestCase):
    def test_tags(self):
        self.assertFalse(validate("v1.2.3", "1.2.3"))
        self.assertFalse(validate("1.2.3.4", "1.2.3"))
        self.assertTrue(validate("v1.2.3-beta.1", "1.2.3-beta.1"))
        self.assertTrue(validate("1.2.3-alpha.0", "1.2.3-alpha.0"))
        for tag in ["v1.2.03", "v1.2.3beta", "v1.2.3-beta.01", "1.2.4", "1.2.3-beta.1", "1.2.3/x"]:
            with self.assertRaises(ValueError):
                validate(tag, "1.2.3")

    def test_matrix(self):
        self.assertEqual(len(matrix("all")["include"]), 6)
        self.assertEqual(set(LOCK["platforms"]), set(RUNNERS))
        self.assertEqual(set(EXTRAS["platforms"]), set(RUNNERS))
        for platform in RUNNERS:
            self.assertEqual(len(matrix(platform)["include"]), 1)
            commands = {"goawk", "astgrep"}
            if platform.startswith("windows-"):
                commands.update(["fdfind", "jqfull"])
            self.assertEqual(set(EXTRAS["platforms"][platform]), commands)
        with self.assertRaises(ValueError):
            matrix("missing")

    def test_complete_set(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for platform in RUNNERS:
                ext = ".zip" if platform.startswith("windows-") else ".tar.gz"
                for name in ["runanvil", "runanvil-extras"]:
                    file = root / f"{name}-{VERSION}-{platform}{ext}"
                    data = file.name.encode()
                    file.write_bytes(data)
                    (root / (file.name + ".sha256")).write_text(
                        f"{hashlib.sha256(data).hexdigest()}  {file.name}\n", encoding="utf8")
            verify(root)
            self.assertEqual(len((root / "SHA256SUMS").read_text().splitlines()), 12)
            unexpected = root / "other.zip"
            unexpected.touch()
            with self.assertRaises(ValueError):
                verify(root)
            unexpected.unlink()
            file.write_bytes(b"damaged")
            with self.assertRaises(ValueError):
                verify(root)
            file.unlink()
            with self.assertRaises(FileNotFoundError):
                verify(root)


if __name__ == "__main__":
    unittest.main()
