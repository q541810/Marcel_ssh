# One read-only SSH request. The client supplies the directory through stdin.
# No keys, no globbing, no files created. A short reply means "retry via SFTP".
import json
import os
import stat
import sys


def send(data):
    pending = memoryview(data)
    while pending:
        pending = pending[os.write(1, pending):]


def list_segments(parent, after, limit):
    # Only metadata. Never infer continuity from the cursor or from directory order.
    import struct
    rows = bytearray()
    with os.scandir(parent) as files:
        for entry in files:
            name = entry.name
            if not name.startswith("seg-") or not name.endswith(".msync"):
                continue
            number = name[4:-6]
            if not number.isascii() or not number.isdigit():
                continue
            seq = int(number)
            if seq <= after or seq >= 1 << 64:
                continue
            info = entry.stat(follow_symlinks=False)
            if stat.S_ISDIR(info.st_mode):
                continue
            if not stat.S_ISREG(info.st_mode) or len(rows) >= limit * 16:
                # Never send a partial listing. Let the client retry via SFTP.
                raise ValueError
            rows.extend(struct.pack(">QQ", seq, info.st_size))
    send(struct.pack(">I", len(rows) // 16))
    send(rows)


def read_batch():
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    send(b"MSYNC-READ-1\n")
    directory, entries = json.loads(sys.stdin.buffer.readline())
    if not directory.startswith("/"):
        return
    parent = os.open("/", flags)
    for component in directory.split("/")[1:]:
        if component in ("", ".", ".."):
            return
        child = os.open(component.encode("utf-8"), flags, dir_fd=parent)
        os.close(parent)
        parent = child
    if isinstance(entries, dict):
        list_segments(parent, entries["after"], entries["limit"])
        os.close(parent)
        send(b"DONE\n")
        return
    for seq, size in entries:
        filename = "seg-{:012d}.msync".format(seq)
        fd = os.open(filename, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(fd, "rb") as f:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_size != size:
                return
            data = f.read(size + 1)
            if len(data) != size:
                return
            send(data)
    os.close(parent)
    send(b"DONE\n")


try:
    read_batch()
except (OSError, ValueError, OverflowError):
    pass
