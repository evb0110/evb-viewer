"""C2 window chrome with real input, on X11 (Xwayland) and KDE Wayland alike: KWin reports where the
window is, a uinput absolute pointer and keyboard drive it, spectacle captures what the compositor
shows. FRAME=drawn|system picks the systemTitleBar setting. MODE names the run."""
import json, os, shutil, subprocess as sp, tempfile, time
from pathlib import Path
from evdev import AbsInfo, UInput, ecodes as e
from PIL import Image
from c2lane import LANE, FIXTURE, OUT, EXE, kwin, kwin_windows, check, KEYS

FRAME = os.environ.get('FRAME', 'drawn')
MODE = os.environ.get('MODE', 'x11')
LOGICAL = (1920, 1080)
ABS = (3840, 2160)


class Next:
    def __init__(self, label):
        self.label = f'{MODE}-{FRAME}-{label}'
        self.work = Path(tempfile.mkdtemp(prefix='c2-', dir=LANE))
        self.files = []
        for name in ('Alpha.pdf', 'Beta.pdf', 'Gamma.pdf'):
            shutil.copy(FIXTURE, self.work / name)
            self.files.append(self.work / name)
        profile = self.work / 'config' / 'EVB Viewer Next'
        profile.mkdir(parents=True)
        (profile / 'settings.json').write_text(json.dumps({'version': 2, 'systemTitleBar': FRAME == 'system'}))
        self.log = OUT / f'{self.label}.jsonl'

    def __enter__(self):
        env = {**os.environ, 'XDG_CONFIG_HOME': str(self.work / 'config'), 'XDG_DATA_HOME': str(self.work / 'data'),
               'XDG_CACHE_HOME': str(self.work / 'cache'), 'EVB_NEXT_STORE_DIR': str(self.work / 'store'),
               'EVB_NEXT_WORKSPACE_LOG': str(self.log), 'LC_ALL': 'C.UTF-8', 'LANG': 'en_US.UTF-8'}
        self.err = open(OUT / f'{self.label}.err', 'w')
        self.proc = sp.Popen([str(EXE), *map(str, self.files)], env=env, stdout=self.err, stderr=sp.STDOUT,
                             start_new_session=True)
        self.kb = UInput({e.EV_KEY: list(range(1, 128))}, name='C2 chrome keyboard')
        self.mouse = UInput({e.EV_KEY: [e.BTN_LEFT, e.BTN_RIGHT],
                             e.EV_ABS: [(e.ABS_X, AbsInfo(0, 0, ABS[0] - 1, 0, 0, 0)),
                                        (e.ABS_Y, AbsInfo(0, 0, ABS[1] - 1, 0, 0, 0))]}, name='C2 chrome tablet')
        for _ in range(80):
            if self.window():
                break
            time.sleep(0.25)
        time.sleep(4)
        # A known place inside the screen, away from the panel.
        self.place(200, 80, 1000, 800)
        return self

    def __exit__(self, *exc):
        if exc[0]:
            self.snap('failed')
        self.mouse.close()
        self.kb.close()
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(5)
            except sp.TimeoutExpired:
                self.proc.kill()
        self.err.close()
        shutil.rmtree(self.work, ignore_errors=True)

    def window(self):
        windows = kwin_windows(self.proc.pid)
        return windows[0] if windows else None

    def place(self, x, y, width, height):
        kwin(f'''for (const w of workspace.windowList()) {{
  if (w.pid === {self.proc.pid} && w.normalWindow) {{
    w.minimized = false;
    w.setMaximize(false, false);
    w.frameGeometry = {{x: {x}, y: {y}, width: {width}, height: {height}}};
    workspace.activeWindow = w;
  }}
}}''')
        time.sleep(0.8)

    def to(self, x, y):
        self.mouse.write(e.EV_ABS, e.ABS_X, round(x * ABS[0] / LOGICAL[0]))
        self.mouse.write(e.EV_ABS, e.ABS_Y, round(y * ABS[1] / LOGICAL[1]))
        self.mouse.syn()
        time.sleep(0.05)

    def press(self, button, down):
        self.mouse.write(e.EV_KEY, e.BTN_LEFT if button == 1 else e.BTN_RIGHT, int(down))
        self.mouse.syn()

    def click(self, x, y, button=1, count=1, settle=1.0):
        self.to(x, y)
        for _ in range(count):
            self.press(button, True)
            time.sleep(0.03)
            self.press(button, False)
            time.sleep(0.08)
        time.sleep(settle)

    def drag(self, start, delta, settle=1.0):
        self.to(*start)
        self.press(1, True)
        time.sleep(0.15)
        for i in range(1, 21):
            self.to(start[0] + delta[0] * i / 20, start[1] + delta[1] * i / 20)
            time.sleep(0.03)
        time.sleep(0.2)
        self.press(1, False)
        time.sleep(settle)

    def key(self, *names, settle=0.6):
        for name in names:
            codes = [getattr(e, 'KEY_' + KEYS.get(s.upper(), s.upper())) for s in name.split('+')]
            for code in codes:
                self.kb.write(e.EV_KEY, code, 1)
                self.kb.syn()
            time.sleep(0.02)
            for code in reversed(codes):
                self.kb.write(e.EV_KEY, code, 0)
                self.kb.syn()
            time.sleep(0.1)
        time.sleep(settle)

    def snap(self, name, margin=40):
        """The compositor's picture of the window and `margin` logical px around it."""
        path = OUT / f'{self.label}-{name}.png'
        screen = OUT / 'screen.png'
        sp.run(['spectacle', '-b', '-n', '-f', '-o', str(screen)], timeout=30, capture_output=True)
        image = Image.open(screen)
        w = self.window() or {'x': 0, 'y': 0, 'width': LOGICAL[0], 'height': LOGICAL[1]}
        k = image.width / LOGICAL[0]
        box = (max(0, round((w['x'] - margin) * k)), max(0, round((w['y'] - margin) * k)),
               min(image.width, round((w['x'] + w['width'] + margin) * k)),
               min(image.height, round((w['y'] + w['height'] + margin) * k)))
        image.crop(box).save(path)
        screen.unlink()
        return path

    def rows(self):
        if not self.log.exists():
            return []
        return [json.loads(x) for x in self.log.read_text().splitlines() if x.endswith('}')]


def near(a, b, tolerance=3):
    return abs(a - b) <= tolerance


def drawn_checks(app):
    w = app.window()
    print('placed', w, flush=True)
    app.snap('title-row')
    # The client area starts at the frame's top; the title row is its first 36 px.
    row_y = w['y'] + 18
    free_x = w['x'] + w['width'] * 0.62
    # Move: a press on the free strip space and a drag move the window.
    app.drag((free_x, row_y), (120, 70))
    moved = app.window()
    print('moved', moved, flush=True)
    check(near(moved['x'], w['x'] + 120, 6) and near(moved['y'], w['y'] + 70, 6), 'dragging the title row moved the window')
    # A press on a tab does not move the window.
    app.drag((moved['x'] + 120, moved['y'] + 18), (0, 60), settle=1.0)
    still = app.window()
    check(near(still['x'], moved['x']) and near(still['y'], moved['y']), 'dragging a tab leaves the window in place')
    app.place(200, 80, 1000, 800)
    w = app.window()
    # Resize: the bottom-right corner of the frame.
    app.drag((w['x'] + w['width'] - 2, w['y'] + w['height'] - 2), (110, 60))
    resized = app.window()
    print('resized', resized, flush=True)
    check(resized['width'] >= w['width'] + 80 and resized['height'] >= w['height'] + 40, 'dragging the corner resized the window')
    app.place(200, 80, 1000, 800)
    w = app.window()
    # Maximize by double click, and back.
    app.click(w['x'] + w['width'] * 0.62, w['y'] + 18, count=2, settle=1.5)
    big = app.window()
    print('double click', big, flush=True)
    check(big['width'] >= LOGICAL[0] - 4 and big['x'] <= 2, 'double-clicking the title row maximized the window')
    app.snap('maximized')
    app.click(big['x'] + big['width'] * 0.62, big['y'] + 18, count=2, settle=1.5)
    back = app.window()
    check(near(back['width'], 1000, 6), f'a second double click restored it {back}')
    # The caption buttons: Maximize, then Restore, then Minimize.
    w = app.window()
    right = w['x'] + w['width']
    app.click(right - 46 * 1.5, w['y'] + 18, settle=1.5)
    big = app.window()
    check(big['width'] >= LOGICAL[0] - 4, f'the Maximize button maximized the window {big}')
    app.snap('maximize-button')
    app.click(big['x'] + big['width'] - 46 * 1.5, big['y'] + 18, settle=1.5)
    back = app.window()
    check(near(back['width'], 1000, 6), f'the Restore button restored it {back}')
    app.click(back['x'] + back['width'] - 46 * 2.5, back['y'] + 18, settle=1.5)
    check(app.window()['minimized'], 'the Minimize button minimized the window')
    app.place(200, 80, 1000, 800)
    w = app.window()
    # The window menu: a right click on the free title row space.
    app.click(w['x'] + w['width'] * 0.62, w['y'] + 18, button=3, settle=1.2)
    app.snap('window-menu', margin=200)
    app.key('Escape')
    # The application menu button at the row's start.
    app.click(w['x'] + 18, w['y'] + 18, settle=1.2)
    app.snap('app-menu')
    app.key('Escape')
    # Close: the caption Close button closes the window and, as the last one, the app.
    app.click(w['x'] + w['width'] - 23, w['y'] + 18, settle=2.5)
    check(app.proc.poll() is not None or not app.window(), 'the Close button closed the window')


def system_checks(app):
    w = app.window()
    print('placed', w, flush=True)
    app.snap('title-row')
    check(w is not None, 'the system title bar window opened')
    # Move by dragging the system title bar.
    bar_x, bar_y = w['x'] + w['width'] * 0.5, w['y'] + 14
    app.drag((bar_x, bar_y), (120, 70))
    moved = app.window()
    print('moved', moved, flush=True)
    check(near(moved['x'], w['x'] + 120, 6) and near(moved['y'], w['y'] + 70, 6), 'dragging the system title bar moved the window')
    app.place(200, 80, 1000, 800)
    w = app.window()
    # Resize from the bottom-right corner (Breeze SSD places its resize grip just outside the frame edge).
    app.drag((w['x'] + w['width'] + 2, w['y'] + w['height'] + 2), (110, 60))
    resized = app.window()
    print('resized', resized, flush=True)
    check(resized['width'] >= w['width'] + 80 and resized['height'] >= w['height'] + 40, 'dragging the corner resized the system window')
    app.place(200, 80, 1000, 800)
    w = app.window()
    # Double-click the system title bar to maximize and restore.
    app.click(w['x'] + w['width'] * 0.5, w['y'] + 14, count=2, settle=1.5)
    big = app.window()
    print('double click', big, flush=True)
    check(big['width'] >= LOGICAL[0] - 4 and big['x'] <= 2, 'double-clicking the system title bar maximized the window')
    app.click(big['x'] + big['width'] * 0.5, big['y'] + 14, count=2, settle=1.5)
    back = app.window()
    check(near(back['width'], 1000, 6), f'a second double click restored the system window {back}')
    # Right-click the system title bar for the window menu.
    app.click(back['x'] + back['width'] * 0.5, back['y'] + 14, button=3, settle=1.2)
    app.snap('window-menu', margin=200)
    app.key('Escape')


with Next('chrome') as app:
    if FRAME == 'drawn':
        drawn_checks(app)
    else:
        system_checks(app)
