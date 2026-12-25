"""Takes almost all free space of this disposable runner's disk. fill.py FILE LEAVE_MB ; delete FILE to undo."""
import fcntl, os, struct, sys
assert os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted'
path, leave = sys.argv[1], int(sys.argv[2]) << 20
free = lambda: (lambda s: s.f_bavail * s.f_frsize)(os.statvfs('/System/Volumes/Data'))
fd = os.open(path, os.O_CREAT | os.O_RDWR); size = 0
for _ in range(60):
    want = free() - leave
    if want < 1 << 20: break
    want = min(want, 8 << 30)
    try: fcntl.fcntl(fd, 42, struct.pack('Iiqqq', 4, 3, 0, want, 0))
    except OSError as e: print('stopped', e); break
    size += want; os.ftruncate(fd, size)
print('free MB', free() >> 20)
