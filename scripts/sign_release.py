"""Optionally sign a verified SHA256SUMS with Ed25519 and check before publishing."""

import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile

# RFC 8410, section 10.1. SubjectPublicKeyInfo for id-Ed25519 plus 32 raw bytes.
ED25519_PREFIX = bytes.fromhex("302a300506032b6570032100")


class SigningError(Exception):
    pass


def openssl(*args):
    # The CLI never needs the release environment variables or a terminal.
    try:
        return subprocess.run(
            ["openssl", *args], check=True, timeout=15,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        raise SigningError(f"OpenSSL {args[0]} failed. Check OpenSSL 3 and PEM configuration.") from None


def write_key(directory, kind, value):
    pem = value.strip()
    label = f"{kind} KEY"
    if not re.fullmatch(rf"-----BEGIN {label}-----\r?\n[A-Za-z0-9+/=\r\n]+\r?\n-----END {label}-----", pem):
        raise SigningError(f"Expected one unencrypted {label} PEM block.")
    with tempfile.NamedTemporaryFile(dir=directory, delete=False) as file:
        file.write(pem.encode("ascii") + b"\n")
        return file.name


def sign(manifest):
    private = os.environ.pop("RUNANVIL_SIGNING_KEY", "")
    public = os.environ.pop("RUNANVIL_VERIFY_KEY", "")
    if manifest.name != "SHA256SUMS" or manifest.is_symlink() or not manifest.is_file():
        raise SigningError("Expected a regular SHA256SUMS file.")
    signature = manifest.with_suffix(".sig")
    if signature.exists() or signature.is_symlink():
        raise SigningError("Unexpected existing SHA256SUMS.sig. Use a clean release directory.")
    if not private and not public:
        print("Signing skipped. No release keys configured. SHA256SUMS is unsigned.")
        return
    if not private or not public:
        raise SigningError("Set both RUNANVIL_SIGNING_KEY and RUNANVIL_VERIFY_KEY.")
    if not 0 < manifest.stat().st_size <= 1024 * 1024:
        raise SigningError("Invalid SHA256SUMS size.")

    # pkeyutl needs key paths. Keep them outside the distribution directory.
    with tempfile.TemporaryDirectory(prefix="runanvil-sign-") as directory:
        signing_key = write_key(directory, "PRIVATE", private)
        verify_key = write_key(directory, "PUBLIC", public)
        expected = openssl("pkey", "-pubin", "-in", verify_key, "-pubout", "-outform", "DER")
        if len(expected) != 44 or not expected.startswith(ED25519_PREFIX):
            raise SigningError("Expected an Ed25519 verification key.")
        actual = openssl("pkey", "-in", signing_key, "-passin", "pass:", "-pubout", "-outform", "DER")
        if actual != expected:
            raise SigningError("Signing key does not match verification key.")

        signed = openssl("pkeyutl", "-sign", "-rawin", "-inkey", signing_key,
                         "-passin", "pass:", "-in", manifest)
        if len(signed) != 64:
            raise SigningError("Unexpected Ed25519 signature size.")
        # Verify the exact file to publish. Never leave partial signatures in dist.
        with tempfile.TemporaryDirectory(dir=manifest.parent) as staging:
            staged = Path(staging) / signature.name
            staged.write_bytes(signed)
            openssl("pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", verify_key,
                    "-sigfile", staged, "-in", manifest)
            staged.replace(signature)
    print("Signed and verified SHA256SUMS.sig (Ed25519).")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    try:
        sign(parser.parse_args().manifest)
    except SigningError as error:
        parser.error(str(error))
    except OSError:
        parser.error("Unable to read SHA256SUMS or create temporary files.")
