"""Check the architecture and loader requirements of each installed executable."""

from pathlib import Path
import re
import struct
import subprocess
import sys


def _pe(data, arm):
    if data[:2] != b"MZ":
        raise ValueError("missing PE DOS header")
    offset, = struct.unpack_from("<I", data, 60)
    signature, machine = struct.unpack_from("<4sH", data, offset)
    if signature != b"PE\0\0" or machine != (0xaa64 if arm else 0x8664):
        raise ValueError("wrong Windows architecture")
    optional = offset + 24
    flags, magic = struct.unpack_from("<HH", data, optional - 2)
    if magic != 0x20b or not flags & 2 or flags & 0x2000:
        raise ValueError("expected a 64-bit PE executable")
    subsystem = struct.unpack_from("<HH", data, optional + 48)
    if subsystem > (10, 0):
        raise ValueError(f"Windows subsystem version too high: {subsystem}")
    return {"format": "PE32+", "subsystemVersion": ".".join(map(str, subsystem))}


def _macho(data, arm):
    magic, cpu, _, kind, count, size = struct.unpack_from("<6I", data)
    if magic != 0xfeedfacf or cpu != (0x100000c if arm else 0x1000007) or kind != 2:
        raise ValueError("expected a thin Mach-O executable of the requested architecture")
    end = 32 + size
    if end > len(data):
        raise ValueError("truncated Mach-O commands")
    offset = 32
    minimum = None
    dependencies = []
    for _ in range(count):
        cmd, length = struct.unpack_from("<II", data, offset)
        if length < 8 or offset + length > end:
            raise ValueError("invalid Mach-O command length")
        block = data[offset:offset + length]
        if cmd == 0x32:  # LC_BUILD_VERSION
            target, minimum = struct.unpack_from("<II", block, 8)
            if target != 1:
                raise ValueError("expected macOS platform")
        elif cmd == 0x24:  # LC_VERSION_MIN_MACOSX
            minimum, = struct.unpack_from("<I", block, 8)
        elif cmd in (0xc, 0x80000018, 0x8000001f):
            start, = struct.unpack_from("<I", block, 8)
            name = block[start:].split(b"\0", 1)[0].decode()
            if not name.startswith(("/usr/lib/", "/System/Library/")):
                raise ValueError(f"non-system dylib: {name}")
            dependencies.append(name)
        offset += length
    if offset != end or not minimum:
        raise ValueError("missing or malformed macOS version information")
    version = f"{minimum >> 16}.{minimum >> 8 & 255}.{minimum & 255}"
    if minimum > (12 << 16):
        raise ValueError(f"requires macOS {version}, maximum deployment target is 12.0")
    return {"format": "Mach-O", "deploymentTarget": version, "libraries": dependencies}


def _elf(data, arm, path):
    if data[:6] != b"\x7fELF\x02\x01":
        raise ValueError("expected little-endian ELF64")
    kind, machine = struct.unpack_from("<HH", data, 16)
    if kind not in (2, 3) or machine != (183 if arm else 62):
        raise ValueError("wrong ELF architecture or type")
    if not sys.platform.startswith("linux"):
        raise ValueError("ELF loader verification requires Linux readelf")
    info = subprocess.check_output(["readelf", "-W", "-l", "-d", "-V", str(path)],
                                   env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, text=True)
    if "LOAD" not in info:
        raise ValueError("no loadable ELF program")
    versions = [tuple(map(int, v.split("."))) for v in re.findall(r"\bGLIBC_(\d+(?:\.\d+)+)", info)]
    highest = max(versions, default=(0, 0))
    if highest > (2, 28):
        raise ValueError(f"requires glibc newer than 2.28: {highest}")
    interp = re.search(r"Requesting program interpreter: ([^\]]+)", info)
    needed = re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", info)
    if path.name == "astgrep":
        loader = "/lib/ld-linux-aarch64.so.1" if arm else "/lib64/ld-linux-x86-64.so.2"
        allowed = {"libdl.so.2", "libgcc_s.so.1", "libpthread.so.0", "libm.so.6", "libc.so.6"}
        if not interp or interp[1] != loader or not versions or not needed or set(needed) - allowed:
            raise ValueError(f"unexpected manylinux runtime: {interp} {needed}")
        return {"format": "ELF64", "static": False, "interpreter": loader,
                "libraries": needed, "maxGlibc": ".".join(map(str, highest))}
    if interp or needed:
        raise ValueError(f"expected static Linux executable, got {interp} {needed}")
    return {"format": "ELF64", "static": True}


def inspect_program(path: Path, platform: str) -> dict:
    os_name, arch = platform.split("-", 1)
    if arch not in ("x86_64", "aarch64"):
        raise ValueError(f"unexpected architecture {arch}")
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"not a regular file: {path.name}")
    data = path.read_bytes()
    try:
        arm = arch == "aarch64"
        if os_name == "macos":
            report = _macho(data, arm)
        elif os_name == "windows":
            report = _pe(data, arm)
        elif os_name == "linux":
            report = _elf(data, arm, path)
        else:
            raise ValueError(f"unknown platform {platform}")
    except (ValueError, struct.error) as exc:
        raise ValueError(f"{path.name}: {exc}") from exc
    return {"platform": platform, "bytes": len(data), **report}
