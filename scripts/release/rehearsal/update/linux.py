"""Real pointer and keyboard input on the disposable X server only."""
import os
import subprocess as sp
import sys
import time
from pathlib import Path

import gi

gi.require_version('Atspi', '2.0')
from gi.repository import Atspi


def output(*args):
    return sp.check_output(args, text=True).strip()


def locate(executable):
    search = sp.run(['xdotool', 'search', '--onlyvisible', '--class', 'evb'],
                    capture_output=True, text=True, check=False)
    windows = []
    for window in search.stdout.split():
        # A window can close between the search and this lookup.
        owner = sp.run(['xdotool', 'getwindowpid', window], capture_output=True, text=True, check=False)
        if 'BadWindow' in owner.stderr:
            continue
        owner.check_returncode()
        pid = int(owner.stdout)
        if Path(f'/proc/{pid}/exe').resolve() == executable:
            windows.append((window, pid))
    if not windows:
        return None
    (window,) = windows
    return window


def nodes(element, depth=0):
    if element is None or depth > 30:
        return
    yield element
    for i in range(element.get_child_count()):
        yield from nodes(element.get_child_at_index(i), depth + 1)


def action(window, pid, verb, label):
    Atspi.init()
    Atspi.set_timeout(3000, 5000)
    desktop = Atspi.get_desktop(0)
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if not app or app.get_process_id() != pid:
            continue
        for element in nodes(app):
            name = element.get_name() or ''
            role = element.get_role_name()
            if verb == 'see' and label in name:
                return pid
            tab = verb == 'tab' and role == 'page tab' and name.split(',')[0] == label
            button = verb == 'press' and role == 'push button' and name == label
            if not (tab or button):
                continue
            # Opening the second PDF takes focus even if the first tab was already clicked.
            if tab and element.get_parent().get_child_count() < 2:
                return 0
            rect = element.get_extents(Atspi.CoordType.SCREEN)
            # The GPUI AT-SPI provider returns client coordinates on X11.
            x = rect.x + (min(rect.width // 2, 30) if tab else rect.width // 2)
            y = rect.y + rect.height // 2
            if rect.width <= 0 or rect.height <= 0 or output('xdotool', 'getwindowpid', window) != str(pid):
                raise RuntimeError('Reader control disappeared')
            output('xdotool', 'mousemove', '--window', window, str(x), str(y), 'click', '1')
            time.sleep(.3)
            if tab and not element.get_state_set().contains(Atspi.StateType.SELECTED):
                raise RuntimeError('Reader did not select ' + label)
            return pid
    return 0


def run(executable, *keys):
    if os.environ.get('EVB_INSTALLED_UPDATE_CHECK') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise RuntimeError('Requires a disposable Actions desktop')
    found = locate(Path(executable).resolve())
    if not found:
        return 0
    window, pid = found
    if not keys:
        return pid
    output('xdotool', 'windowfocus', '--sync', window)
    if len(keys) == 1 and ':' in keys[0]:
        return action(window, pid, *keys[0].split(':', 1))
    for key in keys:
        if output('xdotool', 'getwindowpid', window) != str(pid):
            raise RuntimeError('Reader window changed')
        if key == 'pointer':
            geometry = dict(row.split('=', 1) for row in output('xdotool', 'getwindowgeometry', '--shell', window).splitlines())
            x, y = int(geometry['WIDTH']) // 2, int(geometry['HEIGHT']) * 3 // 5
            output('xdotool', 'mousemove', '--window', window, str(x), str(y), 'click', '1')
            time.sleep(.3)
        else:
            output('xdotool', 'key', key)
            time.sleep(.15)
    return pid


print(run(*sys.argv[1:]))
