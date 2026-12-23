"""List the first entries of an archive as JSON. Nothing is extracted."""
import json, resource, shutil, signal, subprocess, sys, tarfile, zipfile

LIMIT = 200
path, kind = sys.argv[1:]
resource.setrlimit(resource.RLIMIT_AS, (768 * 1024 * 1024,) * 2)


class Deadline(Exception):
    pass


def expire(*_):
    raise Deadline


# Show what was read so far instead of nothing when a member takes long to skip.
signal.signal(signal.SIGALRM, expire)
signal.alarm(5)

entries = []
count = size = 0
complete = False
child = None


def add(name, length, folder):
    text = name[:512].encode('utf-8', 'replace').decode('utf-8')
    entries.append([text, length, folder])


try:
    if kind == 'zip':
        with zipfile.ZipFile(path) as archive:
            members = archive.infolist()
            count = len(members)
            size = sum(member.file_size for member in members)
            for member in members[:LIMIT]:
                add(member.filename, member.file_size, member.is_dir())
            complete = True
    else:
        if kind == 'tar':
            archive = tarfile.open(path, 'r:')
        elif kind == 'tar.zst' and shutil.which('zstd'):
            child = subprocess.Popen(['zstd', '-dcq', '--', path], stdout=subprocess.PIPE,
                                     stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            archive = tarfile.open(fileobj=child.stdout, mode='r|')
        else:
            archive = tarfile.open(path, 'r|*')
        for member in archive:
            if count == LIMIT:
                break
            add(member.name, member.size, member.isdir())
            count += 1
            size += member.size
        else:
            complete = True
except (Deadline, tarfile.TarError, EOFError, OSError):
    if not entries:
        raise
finally:
    signal.alarm(0)
    if child:
        child.kill()
json.dump({'entries': entries, 'count': count, 'size': size, 'complete': complete}, sys.stdout)
