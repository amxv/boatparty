"""Journal the regular files included in a move, then remove unchanged copies."""
import contextlib
import json
import os
import stat
import sys
import tarfile
import uuid

action, source, archive = sys.argv[1:]
journal = archive + ".manifest"
# Journal the directory tar actually reads. Cleanup opens every ancestor
# with O_NOFOLLOW, even if an alias used at pack time has since moved.
# Keep the leaf itself unresolved so the regular-file policy still applies.
parent, leaf = os.path.split(source.rstrip("/") or "/")
source = os.path.abspath(os.path.join(os.path.realpath(parent), leaf))
if source == "/":
    sys.exit("refusing to move /")


def identity(info):
    return [info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns]


def pack():
    files = {}
    def capture(entry):
        path = os.path.join(os.path.dirname(source), entry.name)
        if entry.isdir():
            return entry
        if not entry.isfile():
            raise ValueError("fetch --move requires regular files and directories")
        files[path] = identity(os.lstat(path))
        return entry
    os.makedirs(os.path.dirname(archive), exist_ok=True)
    with tarfile.open(archive, "w:gz", dereference=False) as tar:
        tar.add(source, arcname=os.path.basename(source), filter=capture)
    with open(journal, "x") as out:
        json.dump(files, out)
    print(os.stat(archive).st_size)


def clean(path, saved):
    # Pin every ancestor by descriptor. A concurrent symlink swap must not
    # redirect an unlink. Claim the final name before inspecting it again.
    dirs = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    with contextlib.ExitStack() as stack:
        fd = os.open("/", dirs)
        stack.callback(os.close, fd)
        parts = path.lstrip("/").split("/")
        for part in parts[:-1]:
            fd = os.open(part, dirs, dir_fd=fd)
            stack.callback(os.close, fd)
        name = parts[-1]
        def snapshot(n):
            return identity(os.stat(n, dir_fd=fd, follow_symlinks=False))
        if snapshot(name) != saved:
            return
        held = ".boatparty-move-" + uuid.uuid4().hex
        os.rename(name, held, src_dir_fd=fd, dst_dir_fd=fd)
        if snapshot(held)[:-1] == saved[:-1]:
            os.unlink(held, dir_fd=fd)
        else:
            # Restore without replacing a new arrival. On a conflict keep
            # both and report the location of the retained entry.
            try:
                os.link(held, name, src_dir_fd=fd, dst_dir_fd=fd, follow_symlinks=False)
            except OSError as exc:
                raise RuntimeError(f"retained changed file at {os.path.join(os.path.dirname(path), held)}") from exc
            os.unlink(held, dir_fd=fd)


if action == "pack":
    pack()
else:
    with open(journal) as stream:
        files = json.load(stream)
    for path, saved in files.items():
        try:
            clean(path, saved)
        except (FileNotFoundError, NotADirectoryError):
            continue
    os.unlink(journal)
