#!/usr/bin/env python3
"""Decrypt a snapshot archive safely, then ask Keystone to verify its manifest."""
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
import tempfile

source, target = map(Path, sys.argv[1:])
binary = os.environ.get("KEYSTONE_BIN", "keystone")
if source.is_dir():
    subprocess.run([binary, "restore", str(source), str(target)], check=True)
    sys.exit(0)
identity = os.environ.get("AGE_IDENTITY")
if not identity:
    sys.exit("AGE_IDENTITY must point to an age private identity file")
with tempfile.TemporaryDirectory(prefix="keystone-restore-") as temporary:
    temporary = Path(temporary)
    archive = temporary / "snapshot.tar"
    with archive.open("xb") as f:
        subprocess.run(["age", "-d", "-i", identity, str(source)], stdout=f, check=True)
    root = None
    seen = set()
    with tarfile.open(archive, "r:") as tar:
        for member in tar:
            name = PurePosixPath(member.name)
            parts = name.parts
            if not parts or any(p in (".", "..") for p in parts) or name.is_absolute():
                raise ValueError("unsafe archive path")
            if not re.fullmatch(r"\d{8}T\d{6}Z", parts[0]):
                raise ValueError("invalid snapshot name")
            if root is None:
                root = parts[0]
            if parts[0] != root or member.name in seen:
                raise ValueError("multiple roots or duplicate archive member")
            seen.add(member.name)
            if not (member.isdir() or member.isfile()):
                raise ValueError("archive links and special files are refused")
            path = temporary.joinpath(*parts)
            if member.isdir():
                path.mkdir(mode=0o700, parents=True, exist_ok=True)
            else:
                path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                input_file = tar.extractfile(member)
                if input_file is None:
                    raise ValueError("unreadable archive member")
                with path.open("xb") as output:
                    while block := input_file.read(65536):
                        output.write(block)
    if root is None:
        raise ValueError("empty archive")
    subprocess.run([binary, "restore", str(temporary / root), str(target)], check=True)
