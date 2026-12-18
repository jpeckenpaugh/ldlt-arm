#!/usr/bin/env python3
"""Replace one file inside an A9FS share.bin archive.

Usage:
    python3 misc/lodolite-loader/update-share.py SHARE_BIN LOADER_BIN

The input archive is rewritten atomically in place (or to --output PATH).
All existing entries and their modes are preserved; only the `lodolite-loader`
file is replaced with LOADER_BIN and mode 0755.
"""

import argparse
import hashlib
import os
import struct
import sys
import tempfile

MAGIC = b"A9FS"
VERSION = 1
TARGET = b"lodolite-loader"


def parse(data):
    if data[:4] != MAGIC:
        raise ValueError("not an A9FS archive")
    version, count = struct.unpack_from("<II", data, 4)
    if version != VERSION:
        raise ValueError(f"unsupported A9FS version {version}")
    pos = 12
    entries = []
    for i in range(count):
        if pos + 7 > len(data):
            raise ValueError(f"truncated entry {i}")
        kind = data[pos]
        mode = struct.unpack_from("<H", data, pos + 1)[0]
        plen = struct.unpack_from("<I", data, pos + 3)[0]
        pos += 7
        if kind not in (0, 1) or plen == 0 or pos + plen > len(data):
            raise ValueError(f"bad entry {i}")
        path = data[pos : pos + plen]
        pos += plen
        if kind == 0:
            if pos + 8 > len(data):
                raise ValueError(f"truncated size for {path!r}")
            size = struct.unpack_from("<Q", data, pos)[0]
            pos += 8
            if pos + size > len(data):
                raise ValueError(f"truncated data for {path!r}")
            payload = data[pos : pos + size]
            pos += size
        else:
            payload = None
        entries.append((kind, mode, path, payload))
    if pos != len(data):
        raise ValueError(f"trailing bytes: {len(data) - pos}")
    return entries


def pack(entries):
    out = bytearray()
    out += MAGIC
    out += struct.pack("<II", VERSION, len(entries))
    for kind, mode, path, payload in entries:
        out += bytes((kind,))
        out += struct.pack("<H", mode)
        out += struct.pack("<I", len(path))
        out += path
        if kind == 0:
            out += struct.pack("<Q", len(payload))
            out += payload
    return bytes(out)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("share", help="input A9FS share.bin")
    parser.add_argument("loader", help="new lodolite-loader binary")
    parser.add_argument("-o", "--output", help="output path (default: replace input)")
    args = parser.parse_args()

    with open(args.share, "rb") as f:
        data = f.read()
    entries = parse(data)
    with open(args.loader, "rb") as f:
        loader = f.read()
    if not loader.startswith(b"\x7fELF"):
        raise ValueError("loader is not an ELF binary")

    replaced = False
    updated = []
    for kind, mode, path, payload in entries:
        if path == TARGET:
            updated.append((0, 0o755, path, loader))
            replaced = True
        else:
            updated.append((kind, mode, path, payload))
    if not replaced:
        raise ValueError(f"{TARGET.decode()} not found in archive")

    packed = pack(updated)
    # Sanity-check the round trip before touching the destination.
    parse(packed)

    output = args.output or args.share
    out_dir = os.path.dirname(os.path.abspath(output)) or "."
    fd, tmp = tempfile.mkstemp(prefix=".share-", dir=out_dir)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(packed)
        try:
            mode = os.stat(args.share).st_mode & 0o777
            os.chmod(tmp, mode)
        except OSError:
            pass
        os.replace(tmp, output)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise

    digest = hashlib.sha256(packed).hexdigest()
    loader_digest = hashlib.sha256(loader).hexdigest()
    print(
        f"==> installed {output}: {len(packed)} bytes "
        f"(loader {len(loader)} bytes, sha256 {loader_digest}, archive sha256 {digest})"
    )


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"update-share.py: {error}", file=sys.stderr)
        sys.exit(1)
