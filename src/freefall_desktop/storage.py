"""Owner-only desktop records. Never truncate the last good copy."""

import json
import os
import stat
from tempfile import NamedTemporaryFile

from freefall.private_dir import make_private_dir


MAX_BYTES = 16_777_216


def private(path):
    make_private_dir(path.parent)
    info = path.parent.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise PermissionError("Freefall needs a private folder")


def read(path, default):
    private(path)
    try:
        info = path.lstat()
    except FileNotFoundError:
        return default
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077 or info.st_size > MAX_BYTES:
        raise PermissionError("Unsafe data file")
    return json.loads(path.read_text(encoding="utf-8"))


def write(path, data):
    private(path)
    with NamedTemporaryFile(dir=path.parent, delete=False) as f:
        try:
            f.write(json.dumps(data, ensure_ascii=False, allow_nan=False).encode())
            if f.tell() > MAX_BYTES:
                raise ValueError("Data file too large")
            f.close()
            os.replace(f.name, path)
        finally:
            if os.path.exists(f.name):
                os.unlink(f.name)
