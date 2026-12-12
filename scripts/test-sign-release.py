"""Use throwaway keys only. Never pass a configured release key to the test processes."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import sign_release

KEYS = ("RUNANVIL_SIGNING_KEY", "RUNANVIL_VERIFY_KEY")
ENV = {k: v for k, v in os.environ.items() if k not in KEYS}


def key_pair(algorithm="ED25519"):
    private = subprocess.run(
        ["openssl", "genpkey", "-algorithm", algorithm], env=ENV, capture_output=True, check=True,
    ).stdout
    public = subprocess.run(
        ["openssl", "pkey", "-pubout"], input=private, env=ENV, capture_output=True, check=True,
    ).stdout
    return private.decode("ascii"), public.decode("ascii")


class SigningTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.private, cls.public = key_pair()

    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="runanvil signing ")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.manifest = self.root / "SHA256SUMS"
        self.manifest.write_bytes(b"0" * 64 + b"  runanvil.tar.gz\n")
        self.signature = self.root / "SHA256SUMS.sig"

    def invoke(self, private="", public="", *, success=True):
        env = dict(ENV, TMPDIR=str(self.root), TEMP=str(self.root), TMP=str(self.root))
        env.update(zip(KEYS, (private, public)))
        result = subprocess.run(
            [sys.executable, sign_release.__file__, str(self.manifest)], env=env,
            capture_output=True, timeout=30,
        )
        output = (result.stdout + result.stderr).decode("utf8", "replace")
        for value in (private, public):
            for line in value.splitlines():
                if len(line) > 15 and line in output:
                    self.fail("Key material appeared in release logs.")
        self.assertEqual(result.returncode == 0, success, output)
        self.assertEqual(self.signature.exists(), bool(success and private))
        self.assertEqual(set(self.root.iterdir()), {self.manifest, self.signature}
                         if self.signature.exists() else {self.manifest})
        return output

    def verify(self):
        key = self.root / "release.pub.pem"
        key.write_bytes(self.public.encode("ascii"))
        result = subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", key, "-rawin",
             "-in", self.manifest, "-sigfile", self.signature],
            env=ENV, capture_output=True, timeout=15,
        )
        return result.returncode == 0

    def test_unsigned(self):
        self.assertIn("unsigned", self.invoke())

    def test_incomplete_or_invalid(self):
        self.invoke(self.private, success=False)
        self.invoke("", self.public, success=False)
        self.invoke(self.private, self.private, success=False)
        self.invoke(self.private + self.private, self.public, success=False)
        self.invoke("-----BEGIN PRIVATE KEY-----\ninvalidBase64KeyData\n-----END PRIVATE KEY-----",
                    self.public, success=False)
        self.invoke(self.private, key_pair()[1], success=False)
        self.invoke(*key_pair("ED448"), success=False)

    def test_stale_signature(self):
        self.signature.write_bytes(b"old")
        with patch.dict(os.environ, dict.fromkeys(KEYS, "")):
            with self.assertRaises(sign_release.SigningError):
                sign_release.sign(self.manifest)
        self.assertEqual(self.signature.read_bytes(), b"old")

    def test_signature_and_tampering(self):
        original = self.manifest.read_bytes()
        self.assertIn("verified", self.invoke(self.private, self.public))
        self.assertEqual(self.signature.stat().st_size, 64)
        self.assertEqual(self.manifest.read_bytes(), original)
        self.assertTrue(self.verify())
        self.manifest.write_bytes(original.replace(b"\n", b"\r\n"))
        self.assertFalse(self.verify())
        self.manifest.write_bytes(original)
        damaged = bytearray(self.signature.read_bytes())
        damaged[0] ^= 1
        self.signature.write_bytes(damaged)
        self.assertFalse(self.verify())

    def test_verification_failure_never_publishes(self):
        original = sign_release.openssl

        def corrupt_before_verify(*args):
            self.assertFalse(any(key in os.environ for key in KEYS), "Unexpected key in child environment.")
            if "-sign" in args and os.name == "posix":
                private = Path(args[args.index("-inkey") + 1])
                for path in (private, private.parent):
                    self.assertEqual(path.stat().st_mode & 0o077, 0)
            if "-verify" in args:
                Path(args[args.index("-sigfile") + 1]).write_bytes(bytes(64))
            return original(*args)

        with patch.dict(os.environ, dict(zip(KEYS, (self.private, self.public)))):
            with patch.object(sign_release, "openssl", corrupt_before_verify):
                with self.assertRaisesRegex(sign_release.SigningError, "pkeyutl"):
                    sign_release.sign(self.manifest)
        self.assertEqual(list(self.root.iterdir()), [self.manifest])


if __name__ == "__main__":
    unittest.main()
