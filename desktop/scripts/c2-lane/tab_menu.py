"""W17 with real input: right-click an inactive tab, check nothing changed, then choose each command
by keys and check what it did. One app per command."""
import subprocess as sp, sys, time
from c2lane import App, strip, check, xd, OUT

DOCS = ['Alpha.pdf', 'Beta.pdf', 'Gamma.pdf']


def labels(app, name, expect=None, win=None):
    # Xwayland's copy of the window can lag the presented frame: capture until it settles.
    found = []
    for _ in range(12):
        found = [c for c in strip(app.snap(name, win), 0, 64) if c[2] > 30]
        if expect is None or len(found) == expect:
            break
        time.sleep(0.5)
    return found


def open_menu(app, index, name):
    tabs = labels(app, name)
    x, y, _ = tabs[index]
    before = app.name()
    seen = len([r for r in app.rows() if r.get('event') == 'tab-menu'])
    app.click(x, y, button=3)
    menus = [r for r in app.rows() if r.get('event') == 'tab-menu'][seen:]
    app.snap(name + '-menu')
    check(len(menus) == 1, f'{name}: the right-click opened the tab menu {menus[-1]["rows"] if menus else None}')
    check(app.name() == before, f'{name}: opening the menu kept {before!r} in front')
    return menus[-1]['rows']


def choose(app, rows, label):
    index = rows.index(label)
    app.key(*(['Down'] * index), 'Return', settle=1.5)


def clipboard():
    out = sp.run(['qdbus6', 'org.kde.klipper', '/klipper', 'org.kde.klipper.klipper.getClipboardContents'],
                 capture_output=True, text=True, timeout=10)
    return out.stdout.strip()


only = set(sys.argv[1:])


def case(name):
    return not only or name in only


if case('dismiss'):
    with App(DOCS, label='dismiss') as app:
        rows = open_menu(app, 1, 'dismiss')
        print('rows', rows, flush=True)
        app.key('Escape')
        check(app.name() == 'Gamma.pdf' and len(labels(app, 'dismiss-after', 3)) == 3, 'Escape changed nothing')

if case('new'):
    with App(DOCS, label='new') as app:
        rows = open_menu(app, 1, 'new')
        choose(app, rows, 'New Tab')
        tabs = labels(app, 'new-after', 4)
        check(len(tabs) == 4, f'New Tab added a fourth tab ({len(tabs)} labels)')
        check(app.name() == 'EVB Viewer Next', f'the new tab is in front: {app.name()!r}')

if case('close'):
    with App(DOCS, label='close') as app:
        rows = open_menu(app, 1, 'close')
        choose(app, rows, 'Close Tab')
        tabs = labels(app, 'close-after', 2)
        check(len(tabs) == 2, 'Close Tab closed Beta')
        check(app.name() == 'Gamma.pdf', f'its neighbour is in front: {app.name()!r}')

if case('others'):
    with App(DOCS, label='others') as app:
        rows = open_menu(app, 1, 'others')
        choose(app, rows, 'Close Others')
        check(len(labels(app, 'others-after', 1)) == 1 and app.name() == 'Beta.pdf', 'Close Others kept only Beta')

if case('right'):
    with App(DOCS, label='right') as app:
        rows = open_menu(app, 0, 'right')
        choose(app, rows, 'Close Tabs to the Right')
        check(len(labels(app, 'right-after', 1)) == 1 and app.name() == 'Alpha.pdf', 'Close Tabs to the Right kept only Alpha')

if case('split'):
    for label, kind in (('Split Right', 'right'), ('Split Down', 'down')):
        with App(DOCS, label='split-' + kind) as app:
            rows = open_menu(app, 0, 'split-' + kind)
            choose(app, rows, label)
            splits = [r for r in app.rows() if r.get('event') == 'split']
            check(bool(splits) and splits[-1].get('linked') is True, f'{label} opened a linked view of Alpha {splits[-1:]}')
            check(app.name() == 'Alpha.pdf', f'{label}: the new view of Alpha is in front')
            app.snap('split-' + kind + '-after')

if case('copy'):
    with App(DOCS, label='copy') as app:
        rows = open_menu(app, 1, 'copy')
        choose(app, rows, 'Copy Path')
        copied = clipboard()
        check(copied.endswith('/Beta.pdf'), f'Copy Path put Beta\'s path on the clipboard: {copied!r}')
        check(app.name() == 'Beta.pdf', 'Copy Path brought Beta to the front')

if case('reveal'):
    def dolphins():
        out = sp.run(['qdbus6'], capture_output=True, text=True, timeout=10).stdout.split()
        services = [x for x in out if x.startswith('org.kde.dolphin')]
        windows = []
        for service in services:
            paths = sp.run(['qdbus6', service], capture_output=True, text=True, timeout=10).stdout.split()
            windows += [(service, p) for p in paths if p.startswith('/dolphin/Dolphin_') and p.count('/') == 2]
        return set(windows)
    with App(DOCS, label='reveal') as app:
        before = dolphins()
        rows = open_menu(app, 1, 'reveal')
        choose(app, rows, 'Reveal in Folder')
        opened = set()
        for _ in range(30):
            opened = dolphins() - before
            if opened:
                break
            time.sleep(0.5)
        time.sleep(1.5)
        screen = OUT / 'reveal-screen.png'
        sp.run(['spectacle', '-b', '-n', '-f', '-o', str(screen)], timeout=30, capture_output=True)
        print('file manager windows', opened, flush=True)
        for service, path in opened:
            url = sp.run(['qdbus6', service, path, 'org.qtproject.Qt.QWidget.windowTitle'], capture_output=True, text=True).stdout.strip()
            print('window title', url, flush=True)
            sp.run(['qdbus6', service, path, 'org.qtproject.Qt.QWidget.close'], capture_output=True, timeout=10)
        check(bool(opened), 'Reveal in Folder opened a file manager window')

if case('move-new'):
    with App(DOCS, label='move-new') as app:
        rows = open_menu(app, 1, 'move-new')
        choose(app, rows, 'Move Tab to New Window')
        for _ in range(20):
            if len(app.windows()) == 2:
                break
            time.sleep(0.5)
        names = app.names()
        print('windows', names, flush=True)
        check(sorted(names.values()) == ['Beta.pdf', 'Gamma.pdf'], 'Beta moved to a new window xdotool finds')
        for w in names:
            app.snap('move-new-' + names[w].split('.')[0], w)

if case('move-to'):
    with App(DOCS, label='move-to') as app:
        rows = open_menu(app, 1, 'move-to-first')
        choose(app, rows, 'Move Tab to New Window')
        for _ in range(20):
            if len(app.windows()) == 2:
                break
            time.sleep(0.5)
        first = app.win
        app.activate(first)
        rows = open_menu(app, 0, 'move-to')
        target = [r for r in rows if r.startswith('Move Tab to Window')]
        print('targets', target, flush=True)
        check(target and 'Beta.pdf' in target[0], 'the menu names the other window by its document')
        choose(app, rows, target[0])
        time.sleep(1.5)
        names = app.names()
        print('windows', names, flush=True)
        other = [w for w in names if w != first][0]
        app.snap('move-to-other', other)
        check(names[first] == 'Gamma.pdf', 'the first window keeps Gamma')
        check(names[other] == 'Alpha.pdf', 'Alpha moved to the named window and is in front there')
