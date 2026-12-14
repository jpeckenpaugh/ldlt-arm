#!/usr/bin/env python3
"""Stage Debian bookworm/armel static binaries for the browser demo.

Resolves packages from the Debian bookworm main ``binary-armel`` Packages
index, downloads the .deb files, verifies their SHA256, extracts the requested
executables with ``ar`` + :mod:`tarfile` (no dpkg-deb), checks that each file is
a 32-bit little-endian ARM EABI static executable, and installs it plus a
manifest under ``web/linux/binaries/``.

The output directory is gitignored: the binaries are large and fetchable, so
only this script is committed.

Usage::

    python3 scripts/stage-armel-binaries.py
    python3 scripts/stage-armel-binaries.py --refresh
    python3 scripts/stage-armel-binaries.py --out /tmp/staged

The generated manifest is consumed by ``web/linux/linux.js``; each entry looks
like::

    {
      "name": "bash",
      "file": "bash",
      "path": "bin/bash",
      "mode": 493,
      "size": 1953668,
      "sha256": "...",
      "package": "bash-static",
      "version": "5.2.15-2+b13",
      "description": "GNU Bash static",
      "test": "--version"
    }

A target may instead be pinned to an explicit URL by adding ``url`` and
``sha256`` fields. Pinned .debs bypass the Packages index but are still
hash-checked.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import lzma
import os
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUT = REPO_ROOT / "web" / "linux" / "binaries"
DEBIAN_MIRROR = "https://deb.debian.org/debian"
PACKAGES_URL = f"{DEBIAN_MIRROR}/dists/bookworm/main/binary-armel/Packages.xz"
UPLOAD_CAP = 24 * 1024 * 1024  # share_add_file staging buffer: 24 MiB
EM_ARM = 40
PT_INTERP = 3
EF_ARM_EABIMASK = 0xFF000000

# Exactly ten binaries. ``member`` is the path inside the .deb's data.tar,
# ``name``/``file`` is the clean name installed in web/linux/binaries/.
#
# All ten targets below resolve in Debian 12 (bookworm) armel main. If Debian
# drops one, add another bookworm armel static package here (for example
# ``golang-github-anacrolix-missinggo-bin-static``) and record the substitution
# in the table below so the count stays at ten.
TARGETS = [
    {
        "name": "bash",
        "file": "bash",
        "package": "bash-static",
        "member": "bin/bash-static",
        "description": "GNU Bash static",
        "test": "--version",
    },
    {
        "name": "busybox",
        "file": "busybox",
        "package": "busybox-static",
        "member": "bin/busybox",
        "description": "BusyBox static rescue shell",
        "test": "--help",
    },
    {
        "name": "zsh",
        "file": "zsh",
        "package": "zsh-static",
        "member": "bin/zsh-static",
        "description": "Z shell static",
        "test": "--version",
    },
    {
        "name": "gpgv",
        "file": "gpgv",
        "package": "gpgv-static",
        "member": "usr/bin/gpgv-static",
        "description": "GnuPG signature verifier static",
        "test": "--version",
    },
    {
        "name": "e2fsck",
        "file": "e2fsck",
        "package": "e2fsck-static",
        "member": "sbin/e2fsck.static",
        "description": "e2fsck static ext2/3/4 checker",
        "test": "-V",
    },
    {
        "name": "dar",
        "file": "dar",
        "package": "dar-static",
        "member": "usr/bin/dar_static",
        "description": "Disk ARchive static",
        "test": "--version",
    },
    {
        "name": "cdebootstrap",
        "file": "cdebootstrap",
        "package": "cdebootstrap-static",
        "member": "usr/bin/cdebootstrap-static",
        "description": "Debian bootstrap static",
        "test": "--version",
    },
    {
        "name": "qemu-arm",
        "file": "qemu-arm",
        "package": "qemu-user-static",
        "member": "usr/bin/qemu-arm-static",
        "description": "QEMU user-mode ARM emulator static",
        "test": "--version",
    },
    {
        "name": "qemu-aarch64",
        "file": "qemu-aarch64",
        "package": "qemu-user-static",
        "member": "usr/bin/qemu-aarch64-static",
        "description": "QEMU user-mode AArch64 emulator static",
        "test": "--version",
    },
    {
        "name": "qemu-i386",
        "file": "qemu-i386",
        "package": "qemu-user-static",
        "member": "usr/bin/qemu-i386-static",
        "description": "QEMU user-mode i386 emulator static",
        "test": "--version",
    },
]


class StageError(RuntimeError):
    pass


def log(message: str) -> None:
    print(message, flush=True)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def download(url: str, cache: Path, label: str) -> bytes:
    """Download *url* to *cache* (if not already there) and return its bytes."""
    if cache.is_file():
        return cache.read_bytes()
    cache.parent.mkdir(parents=True, exist_ok=True)
    log(f"  downloading {label}: {url}")
    try:
        with urllib.request.urlopen(url, timeout=120) as response:
            data = response.read()
    except urllib.error.URLError as error:
        raise StageError(f"download failed for {url}: {error}") from error
    if not data:
        raise StageError(f"download returned no data: {url}")
    cache.write_bytes(data)
    return data


def parse_packages(text: str) -> dict[str, dict[str, str]]:
    """Parse a Debian Packages file into ``{package: fields}``."""
    packages: dict[str, dict[str, str]] = {}
    for block in re.split(r"\n\s*\n", text):
        if not block.strip():
            continue
        fields: dict[str, str] = {}
        key = None
        for line in block.splitlines():
            if line[:1] in (" ", "\t"):
                if key:
                    fields[key] += "\n" + line.strip()
                continue
            if ":" not in line:
                continue
            key, _, value = line.partition(":")
            key = key.strip()
            fields[key] = value.strip()
        name = fields.get("Package")
        if name:
            packages[name] = fields
    return packages


def load_packages(cache: Path, url: str, refresh: bool) -> dict[str, dict[str, str]]:
    columns = cache.with_suffix(".xz")
    if refresh and columns.exists():
        columns.unlink()
    raw = download(url, columns, "Packages.xz")
    try:
        text = lzma.decompress(raw).decode("utf-8", errors="replace")
    except lzma.LZMAError as error:
        raise StageError(f"{url} is not a valid xz stream: {error}") from error
    return parse_packages(text)


def ar_members(deb: Path) -> list[str]:
    try:
        result = subprocess.run(
            ["ar", "t", str(deb)], check=True, capture_output=True, text=True
        )
    except (OSError, subprocess.CalledProcessError) as error:
        raise StageError(f"ar t failed for {deb}: {error}") from error
    return result.stdout.split()


def ar_extract(deb: Path, member: str) -> bytes:
    try:
        result = subprocess.run(
            ["ar", "p", str(deb), member], check=True, capture_output=True
        )
    except (OSError, subprocess.CalledProcessError) as error:
        raise StageError(f"ar p {member} failed for {deb}: {error}") from error
    if not result.stdout:
        raise StageError(f"{deb}: ar member {member} is empty")
    return result.stdout


def deb_data_tar(deb: Path) -> bytes:
    members = ar_members(deb)
    data_members = [name for name in members if name.startswith("data.tar")]
    if len(data_members) != 1:
        raise StageError(f"{deb}: expected one data.tar member, found {data_members}")
    return ar_extract(deb, data_members[0])


def read_member(deb: Path, wanted: str) -> tuple[bytes, int]:
    """Return (bytes, mode) for *wanted* from a .deb's data.tar."""
    raw = deb_data_tar(deb)
    try:
        archive = tarfile.open(fileobj=io.BytesIO(raw), mode="r:*")
    except tarfile.TarError as error:
        raise StageError(f"{deb}: cannot open data.tar: {error}") from error
    with archive:
        for member in archive:
            if not member.isfile():
                continue
            name = member.name
            if name.startswith("./"):
                name = name[2:]
            if name != wanted:
                continue
            extracted = archive.extractfile(member)
            if extracted is None:
                raise StageError(f"{deb}: cannot read {wanted}")
            return extracted.read(), member.mode
    raise StageError(f"{deb}: executable member {wanted} not found")


def elf_check(data: bytes) -> str:
    """Validate a 32-bit LSB ARM EABI static ELF; return a short description."""
    if len(data) < 52 or data[:4] != b"\x7fELF":
        raise StageError("not an ELF file")
    if data[4] != 1:
        raise StageError(f"ELF class {data[4]} is not 32-bit")
    if data[5] != 1:
        raise StageError(f"ELF data encoding {data[5]} is not little-endian")
    e_type, e_machine = struct.unpack_from("<HH", data, 16)
    if e_machine != EM_ARM:
        raise StageError(f"e_machine={e_machine}, expected {EM_ARM} (ARM)")
    e_flags = struct.unpack_from("<I", data, 36)[0]
    eabi = (e_flags & EF_ARM_EABIMASK) >> 24
    if eabi == 0:
        raise StageError("ELF is not tagged as ARM EABI")
    e_phoff = struct.unpack_from("<I", data, 28)[0]
    e_phentsize = struct.unpack_from("<H", data, 42)[0]
    e_phnum = struct.unpack_from("<H", data, 44)[0]
    if e_phentsize < 32:
        raise StageError(f"unexpected ELF program-header size {e_phentsize}")
    for index in range(e_phnum):
        offset = e_phoff + index * e_phentsize
        if offset + 32 > len(data):
            raise StageError("truncated ELF program headers")
        p_type = struct.unpack_from("<I", data, offset)[0]
        if p_type == PT_INTERP:
            raise StageError("ELF has PT_INTERP (dynamically linked)")
    kind = "ET_EXEC" if e_type == 2 else f"e_type={e_type}"
    return f"ELF32 LSB ARM EABI{eabi} {kind}, no PT_INTERP"


def file_check(path: Path) -> None:
    if not shutil.which("file"):
        log("  note: `file` not found; relying on ELF header checks")
        return
    result = subprocess.run(
        ["file", "-b", str(path)], capture_output=True, text=True, check=False
    )
    description = result.stdout.strip()
    log(f"  file: {description}")
    lowered = description.lower()
    for needle in ("elf 32-bit", "arm", "statically linked"):
        if needle not in lowered:
            raise StageError(f"{path}: `file` does not report {needle!r}: {description}")


def resolve_package(
    target: dict[str, str],
    packages: dict[str, dict[str, str]],
    cache: Path,
    mirror: str,
) -> tuple[bytes, str, str]:
    """Return (deb bytes, version, sha256) for a target."""
    if "url" in target:
        expected = target.get("sha256")
        if not expected:
            raise StageError(
                f"{target['name']}: pinned target needs an explicit sha256"
            )
        url = target["url"]
        name = Path(url).name or f"{target['package']}.deb"
        data = download(url, cache / name, target["package"])
        digest = sha256_bytes(data)
        if digest != expected:
            raise StageError(
                f"{name}: SHA256 mismatch\n  expected {expected}\n  actual   {digest}"
            )
        return data, target.get("version", "pinned"), digest

    package = target["package"]
    fields = packages.get(package)
    if fields is None:
        raise StageError(
            f"{package}: not in the Packages index; substitute another bookworm "
            "armel static package in TARGETS"
        )
    filename = fields.get("Filename")
    expected = fields.get("SHA256")
    version = fields.get("Version", "?")
    if not filename or not expected:
        raise StageError(f"{package}: Packages entry lacks Filename/SHA256")
    url = f"{mirror}/{filename}"
    data = download(url, cache / Path(filename).name, f"{package} {version}")
    digest = sha256_bytes(data)
    if digest != expected:
        raise StageError(
            f"{package}: SHA256 mismatch\n  expected {expected}\n  actual   {digest}"
        )
    return data, version, digest


def stage_target(
    target: dict[str, str],
    packages: dict[str, dict[str, str]],
    cache: Path,
    out_dir: Path,
    mirror: str,
) -> dict[str, object]:
    name = target["name"]
    package = target["package"]
    log(f"==> {name} ({package})")
    deb_bytes, version, deb_sha = resolve_package(target, packages, cache, mirror)
    deb_path = cache / f"{package}-{re.sub(r'[^A-Za-z0-9._+-]', '_', version)}.deb"
    deb_path.write_bytes(deb_bytes)

    try:
        data, member_mode = read_member(deb_path, target["member"])
    except StageError:
        raise
    if len(data) > UPLOAD_CAP:
        raise StageError(
            f"{name}: {len(data)} bytes exceeds the {UPLOAD_CAP} byte (24 MiB) upload cap"
        )
    if len(data) < 4:
        raise StageError(f"{name}: extracted member is empty")

    # Validate before writing so a partial/bad file never lands in web/.
    elf_summary = elf_check(data)
    log(f"  {target['member']} from {package} {version} ({len(data)} bytes)")
    log(f"  elf: {elf_summary}; deb sha256 {deb_sha}")

    dest = out_dir / target["file"]
    dest.write_bytes(data)
    os.chmod(dest, 0o755)
    file_check(dest)

    digest = sha256_bytes(data)
    if digest != sha256_bytes(dest.read_bytes()):
        raise StageError(f"{name}: installed file changed after write")
    log(f"  staged {dest.relative_to(REPO_ROOT) if dest.is_relative_to(REPO_ROOT) else dest} "
        f"mode 0755 sha256 {digest}")

    return {
        "name": name,
        "file": target["file"],
        "path": f"bin/{name}",
        "mode": 0o755,
        "size": len(data),
        "sha256": digest,
        "package": package,
        "version": version,
        "description": target["description"],
        "test": target["test"],
    }


def write_manifest(out_dir: Path, entries: list[dict[str, object]]) -> Path:
    if len(entries) != 10:
        raise StageError(f"expected exactly 10 staged binaries, got {len(entries)}")
    import json

    manifest = out_dir / "manifest.json"
    manifest.write_text(json.dumps(entries, indent=2) + "\n", encoding="utf-8")
    os.chmod(manifest, 0o644)
    return manifest


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Stage ten Debian bookworm armel static binaries for the browser demo."
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=DEFAULT_OUT,
        help=f"output directory (default: {DEFAULT_OUT.relative_to(REPO_ROOT)})",
    )
    parser.add_argument(
        "--packages-url",
        default=PACKAGES_URL,
        help=f"Packages.xz URL (default: {PACKAGES_URL})",
    )
    parser.add_argument(
        "--mirror",
        default=DEBIAN_MIRROR,
        help=f"Debian mirror for .deb downloads (default: {DEBIAN_MIRROR})",
    )
    parser.add_argument(
        "--cache",
        type=Path,
        default=None,
        help="download cache directory (default: a temp dir per run)",
    )
    parser.add_argument(
        "--refresh",
        action="store_true",
        help="ignore a cached Packages.xz and download it again",
    )
    args = parser.parse_args(argv)

    out_dir: Path = args.out
    if not out_dir.is_absolute():
        out_dir = (Path.cwd() / out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    temp_root: Path | None = None
    if args.cache:
        cache = args.cache.resolve()
        cache.mkdir(parents=True, exist_ok=True)
    else:
        temp_root = Path(tempfile.mkdtemp(prefix="stage-armel-"))
        cache = temp_root

    try:
        log(f"resolving packages from {args.packages_url}")
        packages = load_packages(cache / "Packages", args.packages_url, args.refresh)
        log(f"index has {len(packages)} package(s)")

        entries = []
        for target in TARGETS:
            entries.append(
                stage_target(target, packages, cache, out_dir, args.mirror)
            )

        manifest = write_manifest(out_dir, entries)
        total = sum(int(entry["size"]) for entry in entries)
        log(
            f"staged {len(entries)} binaries ({total} bytes) in {out_dir}\n"
            f"manifest: {manifest}"
        )
        for entry in entries:
            log(
                f"  {entry['name']:<12} {entry['package']:<22} "
                f"{entry['version']:<28} {entry['size']:>9}  {entry['sha256']}"
            )
    except StageError as error:
        print(f"stage-armel-binaries: error: {error}", file=sys.stderr)
        return 1
    finally:
        if temp_root is not None:
            shutil.rmtree(temp_root, ignore_errors=True)

    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
