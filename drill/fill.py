"""Takes almost all free space of this disposable runner's disk. fill.py FILE LEAVE_MB ; delete FILE and FILE.more to undo."""
import fcntl, os, struct, sys, time
assert os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted'
path, leave = sys.argv[1], int(sys.argv[2]) << 20
free = lambda: (lambda s: s.f_bavail * s.f_frsize)(os.statvfs('/System/Volumes/Data'))
fd = os.open(path, os.O_CREAT | os.O_RDWR); size = 0
step, end = 8 << 30, time.time() + 90
while free() - leave >= 1 << 20 and step >= 1 << 20:
    want = min(free() - leave, step)
    try: fcntl.fcntl(fd, 42, struct.pack('Iiqqq', 4, 3, 0, want, 0))
    except OSError: step >>= 1; continue
    size += want; os.ftruncate(fd, size)
# The system refuses to reserve the last gigabytes: write them.
more, block = os.open(path + '.more', os.O_CREAT | os.O_WRONLY), os.urandom(1 << 20)
while free() - leave >= 1 << 20 and time.time() < end:
    try: os.write(more, block)
    except OSError as e: print('stopped', e); os.fsync(more); break
os.fsync(more); left = free() >> 20
print('free MB', left); sys.exit(left > (leave >> 20) + 20)
