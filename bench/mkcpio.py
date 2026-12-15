#!/usr/bin/env python3
"""Pack the bench binary into a minimal Linux initramfs (newc cpio).

    mkcpio.py <out.cpio> <bench-binary>

The archive holds just:  /init (the bench)  /dev/console  /proc
The kernel opens /dev/console for init's stdin/stdout/stderr, so the
device node has to be in the archive. Writing the archive ourselves (rather
than with mknod + cpio) means no root is needed.
"""
import sys


def entry(name, mode, data=b"", rdev=(0, 0), ino=[0]):
    ino[0] += 1
    name_b = name.encode() + b"\0"
    fields = [
        ino[0],        # inode
        mode,          # type + permissions
        0, 0,          # uid, gid (root)
        1,             # nlink
        0,             # mtime: fixed, so the archive is reproducible
        len(data),     # file size
        0, 0,          # device of the file itself
        rdev[0], rdev[1],  # for device nodes: major, minor
        len(name_b),   # name length, including the NUL
        0,             # checksum (unused in newc)
    ]
    out = b"070701" + b"".join(b"%08x" % f for f in fields) + name_b
    out += b"\0" * (-len(out) % 4)  # header + name padded to 4 bytes
    out += data + b"\0" * (-len(data) % 4)
    return out


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    out_path, bench_path = sys.argv[1], sys.argv[2]
    with open(bench_path, "rb") as f:
        bench = f.read()
    archive = b"".join([
        entry("dev", 0o040755),
        entry("dev/console", 0o020600, rdev=(5, 1)),  # char device 5:1
        entry("proc", 0o040755),
        entry("init", 0o100755, bench),
        entry("TRAILER!!!", 0),
    ])
    with open(out_path, "wb") as f:
        f.write(archive)


if __name__ == "__main__":
    main()
