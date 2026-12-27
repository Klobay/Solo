#!/usr/bin/env python3
"""Attaches the files to install to the setup program.

Usage: make-setup.py <setup program> <output> <file>...
Give <file> as path or path=name-inside. See crates/solo-setup/src/payload.rs.
"""
import hashlib
import io
import os
import pathlib
import struct
import subprocess
import sys
import tarfile

setup, out, *files = sys.argv[1:]
packed = io.BytesIO()
with tarfile.open(fileobj=packed, mode="w", format=tarfile.USTAR_FORMAT) as tar:
    for item in files:
        path, _, name = item.partition("=")
        data = pathlib.Path(path).read_bytes()
        info = tarfile.TarInfo(name or os.path.basename(path))
        info.size = len(data)
        info.mode = 0o755 if name in ("solo", "solo.exe") else 0o644
        tar.addfile(info, io.BytesIO(data))
raw = packed.getvalue()
small = subprocess.run(["zstd", "-19", "-T0", "--check", "-c"], input=raw, stdout=subprocess.PIPE, check=True).stdout
with open(out, "wb") as file:
    file.write(pathlib.Path(setup).read_bytes())
    file.write(small)
    file.write(struct.pack("<QQ", len(small), len(raw)))
    file.write(hashlib.sha256(small).digest())
    file.write(b"SOLO PAYLOAD v1\n")
os.chmod(out, 0o755)
print(f"{out}: {os.path.getsize(out) / 1e6:.1f} MB")
