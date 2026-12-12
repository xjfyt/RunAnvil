"""CI-only smoke test. Install the original release into a disposable base copy."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from compat import inspect_program
from package import ROOT, VERSION, fetch


def check(platform, output):
    base = output / f"runanvil-{VERSION}-{platform}"
    suffix = ".exe" if platform.startswith("windows-") else ""
    adapter = Path("integrations/omnidiff")
    lock = json.loads((base / adapter / "lock.json").read_bytes())
    if platform not in lock["platforms"]:
        if platform != "windows-aarch64":
            raise ValueError(f"missing OmniDiff pin for {platform}")
        print("No upstream Windows ARM64 asset. Base package checked unavailable provider.")
        return
    if (base / "providers").exists():
        raise ValueError("expected a clean base package")
    archive = fetch(lock["platforms"][platform])
    with tempfile.TemporaryDirectory(prefix="runanvil provider ") as tmp:
        installed = shutil.copytree(base, Path(tmp).resolve() / "runtime")
        program = installed / ("runanvil" + suffix)
        subprocess.run([sys.executable, installed / adapter / "install.py", installed, archive],
                       check=True, timeout=60)
        provider = installed / "providers" / ("omnidiff" + suffix)
        print(inspect_program(provider, platform), flush=True)
        subprocess.run(["node", ROOT / "scripts/test-omnidiff.mjs", program],
                       check=True, timeout=180)
        provider.write_bytes(b"not the pinned executable")
        rejected = subprocess.run([program, "capabilities"], capture_output=True, timeout=15)
        if rejected.returncode != 125 or b"SHA-256" not in rejected.stderr:
            raise ValueError("a modified OmniDiff must fail verification")
        invalid = subprocess.run([program, "exec", "--allow-fallback", "--json", "--", "omnidiff", "a", "b"],
                                 capture_output=True, timeout=15)
        if invalid.returncode != 125 or json.loads(invalid.stderr)["phase"] != "verification":
            raise ValueError("a modified provider must not trigger fallback")
        subprocess.run([program, "exec", "--", "ripgrep", "--version"], check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    args = parser.parse_args()
    check(args.platform, args.output.resolve())
