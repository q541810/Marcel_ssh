# Sent over the existing SSH session. No files or services are installed.
# Only stream tags, validated device IDs and optional segment numbers/sizes leave this process.
import ctypes
import json
import os
import re
import select
import struct
import sys

libc = ctypes.CDLL(None, use_errno=True)
fd = libc.inotify_init1(os.O_CLOEXEC)
if fd < 0:
    sys.exit(1)

os.write(1, b"MSYNC-WATCH-1\n")
if not select.select([0], [], [], 10)[0]:
    sys.exit(1)
root, own = json.loads(sys.stdin.buffer.readline())
root = root.encode("utf-8")
own = own.encode("ascii")

CLOSE_WRITE, MOVED_TO, CREATE = 0x8, 0x80, 0x100
DELETE_SELF, MOVE_SELF, OVERFLOW, IGNORED = 0x400, 0x800, 0x4000, 0x8000
ONLYDIR, DONT_FOLLOW, ISDIR = 0x01000000, 0x02000000, 0x40000000
mask = CLOSE_WRITE | MOVED_TO | CREATE | DELETE_SELF | MOVE_SELF | ONLYDIR | DONT_FOLLOW
watches = {}
header = struct.Struct("iIII")


def watch(path, kind, device=None):
    wd = libc.inotify_add_watch(fd, path, mask)
    if wd < 0:
        raise OSError(ctypes.get_errno())
    watches[wd] = (path, kind, device)


def child(parent, kind, name, device=None):
    path = os.path.join(parent, name)
    if os.path.islink(path) or not os.path.isdir(path):
        return None
    if kind == b"root" and name != own and re.fullmatch(b"[a-zA-Z0-9_-]{1,64}", name):
        watch(path, b"C", name)
        for sub in (b"conv", b"sec"):
            child(path, b"C", sub, name)
        return b"C"
    if kind == b"C" and name in (b"conv", b"sec"):
        stream = b"D" if name == b"conv" else b"S"
        watch(path, stream, device)
        return stream
    if kind == b"D" and re.fullmatch(b"(checkpoint|snap)-[0-9]+", name):
        watch(path, b"snapshot", device)
        if any(os.path.isfile(os.path.join(path, n)) for n in (b"manifest.msync", b"index.msync")):
            return b"D"
    return None


# Install the parent first. Never recurse into blobs, local files or unknown directories.
watch(root, b"root")
for entry in os.scandir(root):
    if entry.is_dir(follow_symlinks=False):
        child(root, b"root", entry.name)
os.write(1, b"R")

while True:
    ready = select.select([0, fd], [], [], 30)[0]
    if 0 in ready:  # stdin closes with the SSH channel, even when there are no events
        break
    if not ready:
        os.write(1, b".")
        continue
    data = os.read(fd, 65536)
    offset = 0
    hints = {}
    while offset < len(data):
        wd, flags, _, size = header.unpack_from(data, offset)
        offset += header.size
        name = data[offset:offset + size].split(b"\0", 1)[0]
        offset += size
        if flags & (OVERFLOW | MOVE_SELF):
            sys.exit(1)
        if wd not in watches:
            continue
        parent, kind, device = watches[wd]
        hint = None
        segment = None
        if flags & (DELETE_SELF | IGNORED):
            watches.pop(wd)
            if kind == b"root":
                sys.exit(1)
        elif flags & ISDIR:
            # The first file may already exist before the child watch is installed.
            hint = child(parent, kind, name, device)
        # Publishing a temporary file with link/unlink produces CREATE, not MOVED_TO.
        elif flags & (CLOSE_WRITE | MOVED_TO | CREATE):
            if kind == b"snapshot" and name in (b"manifest.msync", b"index.msync"):
                hint = b"D"
            elif kind in (b"C", b"D", b"S") and re.fullmatch(b"(seg|snap)-[0-9]+[.]msync", name):
                hint = kind
                # Only canonical incremental files can use the direct read hint.
                # Other names and snapshots keep the original directory notification.
                if kind in (b"D", b"S") and re.fullmatch(b"seg-[0-9]{12}[.]msync", name):
                    try:
                        size = os.lstat(os.path.join(parent, name)).st_size
                        segment = struct.pack(">QQ", int(name[4:16]), max(0, size))
                    except OSError:
                        pass
        if hint:
            # A newly created device can already have files in several streams.
            key = hint + bytes([len(device)]) + device if device else hint
            if key in hints and hints[key] != segment:
                segment = None
            hints[key] = segment
    if hints:
        pending = memoryview(b"".join(
            b"+" + key + segment if segment else (b"@" + key if len(key) > 1 else key)
            for key, segment in hints.items()
        ))
        while pending:
            pending = pending[os.write(1, pending):]
