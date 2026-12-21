"""Real-input helpers for the C2 lane on BGK: kernel (uinput) pointer and keys, xdotool only to
place the pointer and to read windows. Run under bgk-visible-run with
`uv run --with evdev --with pillow python SCRIPT`."""
import json, os, shutil, subprocess as sp, tempfile, time
from pathlib import Path
from evdev import AbsInfo, UInput, ecodes as e
from PIL import Image

REPO = Path(__file__).resolve().parents[3]
LANE = Path(os.environ.get('LANE', os.environ.get('TMPDIR', str(REPO / '.devkit/c2-chrome')))).resolve()
LANE.mkdir(parents=True, exist_ok=True)
FIXTURE = Path(os.environ.get('FIXTURE', str(REPO / 'desktop/tests/fixtures/print/marked-two-page.pdf'))).resolve()
OUT = Path(os.environ.get('OUT', str(LANE / 'out/run'))).resolve()
OUT.mkdir(parents=True, exist_ok=True)
EXE = Path(os.environ['EXE'])


def xd(*args, check=False):
    return sp.run(['xdotool', *map(str, args)], capture_output=True, timeout=10, check=check, text=True).stdout.strip()


def wait(fn, label, deadline=20):
    until = time.monotonic() + deadline
    while time.monotonic() < until:
        value = fn()
        if value:
            return value
        time.sleep(0.05)
    raise TimeoutError(label)


KEYS = {'CTRL': 'LEFTCTRL', 'ALT': 'LEFTALT', 'SHIFT': 'LEFTSHIFT', 'RETURN': 'ENTER', 'ESCAPE': 'ESC',
        'SUPER': 'LEFTMETA'}


class App:
    def __init__(self, names, label='app', env=None, args=()):
        self.label = label
        self.work = Path(tempfile.mkdtemp(prefix='c2-', dir=LANE))
        self.files = []
        for name in names:
            shutil.copy(FIXTURE, self.work / name)
            self.files.append(self.work / name)
        self.log = OUT / f'{label}.jsonl'
        self.env = {**os.environ, 'XDG_CONFIG_HOME': str(self.work / 'config'), 'XDG_DATA_HOME': str(self.work / 'data'),
                    'XDG_CACHE_HOME': str(self.work / 'cache'), 'EVB_NEXT_STORE_DIR': str(self.work / 'store'),
                    'EVB_NEXT_WORKSPACE_LOG': str(self.log),
                    'LC_ALL': 'C.UTF-8', 'LANG': 'en_US.UTF-8', **(env or {})}
        self.args = list(args)

    def __enter__(self):
        self.log.unlink(missing_ok=True)
        self.err = open(OUT / f'{self.label}.err', 'w')
        diagnostic = ['--log', str(self.log), '--size', '1000x800'] if os.environ.get('NOLOG') != '1' else []
        self.proc = sp.Popen([str(EXE), *diagnostic, *self.args, *map(str, self.files)],
                             env=self.env, stdout=self.err, stderr=sp.STDOUT, start_new_session=True)
        self.kb = UInput({e.EV_KEY: list(range(1, 128))}, name='C2 test keyboard')
        # An absolute pointer, as a virtual machine's tablet: the compositor puts it where we say,
        # wherever its pointer was before.
        root = xd('getdisplaygeometry').split()
        self.screen = (int(root[0]), int(root[1]))
        self.mouse = UInput({e.EV_KEY: [e.BTN_LEFT, e.BTN_RIGHT, e.BTN_MIDDLE],
                             e.EV_ABS: [(e.ABS_X, AbsInfo(0, 0, self.screen[0] - 1, 0, 0, 0)),
                                        (e.ABS_Y, AbsInfo(0, 0, self.screen[1] - 1, 0, 0, 0))]},
                            name='C2 test tablet')
        self.win = wait(lambda: (xd('search', '--onlyvisible', '--pid', self.proc.pid).splitlines() or [None])[0],
                        'visible window', 40)
        time.sleep(4)
        xd('windowactivate', '--sync', self.win)
        return self

    def __exit__(self, *exc):
        if exc[0]:
            self.snap('failed')
        for device in (self.mouse, self.kb):
            device.close()
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(5)
            except sp.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(5)
        self.err.close()
        shutil.rmtree(self.work, ignore_errors=True)

    # Windows
    def windows(self):
        return xd('search', '--onlyvisible', '--pid', self.proc.pid).split()

    def name(self, win=None):
        return xd('getwindowname', win or self.win)

    def names(self):
        return {w: self.name(w) for w in self.windows()}

    def geometry(self, win=None):
        text = xd('getwindowgeometry', '--shell', win or self.win)
        return {k: int(v) for k, v in (line.split('=') for line in text.splitlines()) if k in 'XYWIDTHHEIGHT'}

    def snap(self, name, win=None, frame=0):
        """The compositor's picture of the window (Xwayland's own copy can lag the presented frame).
        `frame` widens the crop to show the window's frame and its surroundings."""
        path = OUT / f'{self.label}-{name}.png'
        screen = OUT / 'screen.png'
        sp.run(['spectacle', '-b', '-n', '-f', '-o', str(screen)], timeout=30, check=False,
               capture_output=True)
        g = self.geometry(win)
        image = Image.open(screen)
        box = (max(0, g['X'] - frame), max(0, g['Y'] - frame),
               min(image.width, g['X'] + g['WIDTH'] + frame), min(image.height, g['Y'] + g['HEIGHT'] + frame))
        image.crop(box).save(path)
        screen.unlink()
        return path

    # Diagnostic log
    def rows(self):
        if not self.log.exists():
            return []
        return [json.loads(x) for x in self.log.read_text().splitlines() if x.endswith('}')]

    def last(self, kind, pred=lambda r: True):
        return next((r for r in reversed(self.rows()) if r.get('event') == kind and pred(r)), None)

    # Input
    def activate(self, win=None):
        xd('windowactivate', '--sync', win or self.win)
        time.sleep(0.3)

    def move(self, x, y, win=None):
        target = win or self.win
        # Another app's window may overlap this one: input goes only to this window in front.
        if xd('getactivewindow') != str(target):
            xd('windowraise', target)
            xd('windowactivate', '--sync', target)
            time.sleep(0.3)
        if xd('getactivewindow') != str(target):
            raise RuntimeError(f'window {target} is not in front')
        g = self.geometry(target)
        self.mouse.write(e.EV_ABS, e.ABS_X, round(g['X'] + x))
        self.mouse.write(e.EV_ABS, e.ABS_Y, round(g['Y'] + y))
        self.mouse.syn()
        time.sleep(0.06)

    def press(self, button, down):
        self.mouse.write(e.EV_KEY, {1: e.BTN_LEFT, 2: e.BTN_MIDDLE, 3: e.BTN_RIGHT}[button], int(down))
        self.mouse.syn()

    def click(self, x, y, button=1, win=None, settle=0.8):
        self.move(x, y, win)
        self.press(button, True)
        time.sleep(0.04)
        self.press(button, False)
        time.sleep(settle)

    def drag(self, start, end, win=None, steps=24, settle=1.0):
        self.move(*start, win=win)
        self.press(1, True)
        time.sleep(0.1)
        for i in range(1, steps + 1):
            t = i / steps
            self.move(start[0] + (end[0] - start[0]) * t, start[1] + (end[1] - start[1]) * t, win)
            time.sleep(0.03)
        time.sleep(0.2)
        self.press(1, False)
        time.sleep(settle)

    def key(self, *names, settle=0.5):
        if xd('getactivewindow') not in self.windows():
            raise RuntimeError('keys would go to another application')
        for name in names:
            codes = [getattr(e, 'KEY_' + KEYS.get(s.upper(), s.upper())) for s in name.split('+')]
            for code in codes:
                self.kb.write(e.EV_KEY, code, 1)
                self.kb.syn()
            time.sleep(0.02)
            for code in reversed(codes):
                self.kb.write(e.EV_KEY, code, 0)
                self.kb.syn()
            time.sleep(0.12)
        time.sleep(settle)


def strip(png, top, bottom, gap=10):
    """Label clusters in a band of a capture: (centre x, centre y, width)."""
    image = Image.open(png).convert('RGB')
    band = image.crop((0, top, image.width, bottom))
    pixels = band.load()
    counts = {}
    for x in range(0, band.width, 2):
        for y in range(0, band.height, 2):
            counts[pixels[x, y]] = counts.get(pixels[x, y], 0) + 1
    background = max(counts, key=counts.get)

    def ink(x):
        return any(sum(abs(a - b) for a, b in zip(pixels[x, y], background)) > 120 for y in range(band.height))

    clusters, start, last = [], None, None
    for x in range(band.width):
        if ink(x):
            if start is None or x - last > gap:
                if start is not None:
                    clusters.append((start, last))
                start = x
            last = x
    if start is not None:
        clusters.append((start, last))
    return [((a + b) // 2, (top + bottom) // 2, b - a + 1) for a, b in clusters]


def check(condition, message):
    print(('PASS ' if condition else 'FAIL ') + message, flush=True)
    if not condition:
        raise SystemExit(1)


_kwin_runs = [0]


def kwin(body):
    """Runs `body` (JavaScript with `out(text)`) in KWin and returns its lines, X11 and Wayland alike."""
    _kwin_runs[0] += 1
    tag = f'C2K{os.getpid()}x{_kwin_runs[0]}'
    script = Path(tempfile.mkstemp(prefix='c2-kwin-', suffix='.js', dir=LANE)[1])
    script.write_text(f'function out(text) {{ print("{tag} " + text); }}\n{body}\n')
    since = time.strftime('%Y-%m-%d %H:%M:%S', time.localtime(time.time() - 1))
    try:
        sp.run(['qdbus6', 'org.kde.KWin', '/Scripting', 'org.kde.kwin.Scripting.loadScript', str(script), tag],
               capture_output=True, timeout=10)
        sp.run(['qdbus6', 'org.kde.KWin', '/Scripting', 'org.kde.kwin.Scripting.start'], capture_output=True, timeout=10)
        lines = []
        for _ in range(20):
            time.sleep(0.15)
            log = sp.run(['journalctl', '--user', '--since', since, '--no-pager', '-o', 'cat'],
                         capture_output=True, text=True, timeout=20).stdout
            lines = [line.split(tag + ' ', 1)[1] for line in log.splitlines() if tag + ' ' in line]
            if lines:
                break
        return lines
    finally:
        sp.run(['qdbus6', 'org.kde.KWin', '/Scripting', 'org.kde.kwin.Scripting.unloadScript', tag],
               capture_output=True, timeout=10)
        script.unlink(missing_ok=True)


def kwin_windows(pid):
    """This process's normal windows as KWin sees them: logical frame geometry and state."""
    lines = kwin(f'''for (const w of workspace.windowList()) {{
  if (w.pid === {pid} && w.normalWindow) {{
    const g = w.frameGeometry;
    out(JSON.stringify({{id: w.internalId.toString(), caption: w.caption, x: g.x, y: g.y, width: g.width, height: g.height,
      minimized: w.minimized, active: w.active, noBorder: w.noBorder}}));
  }}
}}
out("end");''')
    return [json.loads(line) for line in lines if line != 'end']
