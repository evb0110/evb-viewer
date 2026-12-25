"""Checks the native app on Linux with real pointer and keyboard input. Usage: native.py OUT DOCS STEP...
STEP: tour (open every tab, screenshot, tree) | save NAME (Ctrl+S in that tab) | key COMBO | click ROLE NAME"""
import sys, os, subprocess, time, json, hashlib, gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi
import warnings; warnings.filterwarnings('ignore')
out, docs, steps = sys.argv[1], sys.argv[2], sys.argv[3:]
os.makedirs(out, exist_ok=True)
Atspi.init(); Atspi.set_timeout(3000, 5000)
def app():
    desk = Atspi.get_desktop(0)
    for i in range(desk.get_child_count()):
        a = desk.get_child_at_index(i)
        if a and 'evb' in a.get_name().lower(): return a
    raise SystemExit('FAIL the app is not on the accessibility bus')
def nodes(n, depth=0):
    if n is None or depth > 25: return
    try:
        c = n.get_component_iface(); r = n.get_extents(Atspi.CoordType.SCREEN) if c else None; b = (r.x, r.y, r.width, r.height) if r else (0, 0, 0, 0); s = n.get_state_set()
        text = ''
        t = n.get_text_iface()
        if t: text = Atspi.Text.get_text(t, 0, min(600, Atspi.Text.get_character_count(t)))
        yield dict(depth=depth, role=n.get_role_name(), name=n.get_name(), text=text, box=b,
                   selected=s.contains(Atspi.StateType.SELECTED), checked=s.contains(Atspi.StateType.CHECKED))
        kids = [n.get_child_at_index(i) for i in range(n.get_child_count())]
    except Exception: return
    for k in kids: yield from nodes(k, depth + 1)
def tree(): return list(nodes(app()))
def origin():
    wid = subprocess.run(['xdotool', 'search', '--onlyvisible', '--class', 'evb'], capture_output=True, text=True).stdout.split()[-1]
    info = subprocess.run(['xwininfo', '-id', wid], capture_output=True, text=True).stdout
    return [int(l.split()[-1]) for l in info.splitlines() if 'Absolute upper-left' in l]
def click(n, count=1):
    x, y, w, h = n['box']; ox, oy = origin(); x += ox; y += oy
    subprocess.run(['xdotool', 'mousemove', str(max(1, x + min(w // 2, 30) if n['role'] == 'page tab' else x + w // 2)), str(y + h // 2), 'click', '--repeat', str(count), '1'], check=True)
shots = 0
def shot(name):
    global shots; shots += 1
    base = f"{out}/{shots:02d}-{name.replace('/', '_').replace(' ', '-')}"
    subprocess.run(['import', '-window', 'root', base + '.png'], check=True)
    t = tree(); open(base + '.txt', 'w').write('\n'.join('  ' * n['depth'] + f"{n['role']} {n['name']!r} {n['text']!r} {'S' if n['selected'] else ''}{'C' if n['checked'] else ''} {n['box']}" for n in t))
    return t
def tabs(t=None): return [n for n in (t or tree()) if n['role'] == 'page tab' and n['box'][1] < 60]
def find(role, name):
    m = [n for n in tree() if n['role'] in (role, 'push button' if role == 'toggle button' else role) and name in n['name']]
    if not m: raise SystemExit(f'FAIL no {role} "{name}"')
    return m[0]
i = 0
while i < len(steps):
    s = steps[i]; i += 1
    if s == 'tour':
        seen = []
        for label in [n['name'] for n in tabs()]:
            click(next(n for n in tabs() if n['name'] == label)); time.sleep(1.2)
            t = shot(label.split(',')[0])
            page = [n for n in t if n['role'] != 'page tab' and 30 < n['box'][1] < 85 and any(c.isdigit() for c in n['name'] + n['text'])]
            body = [f"{n['role']}:{n['name']}|{n['text'][:160]}" for n in t if n['role'] in ('comment', 'document frame', 'annotation', 'image', 'drawing area') or 'note' in n['name'].lower()]
            seen.append(dict(tab=label, bar=[(n['name'], n['text']) for n in page], body=body)); print(json.dumps(seen[-1], ensure_ascii=False), flush=True)
        json.dump(seen, open(out + '/tour.json', 'w'), indent=1, ensure_ascii=False)
    elif s == 'tab': click(next(n for n in tabs() if steps[i] in n['name'])); i += 1; time.sleep(1)
    elif s == 'key': subprocess.run(['xdotool', 'key', steps[i]], check=True); i += 1; time.sleep(1)
    elif s == 'type': subprocess.run(['xdotool', 'type', steps[i]], check=True); i += 1; time.sleep(.5)
    elif s == 'click': click(find(steps[i], steps[i + 1])); i += 2; time.sleep(1)
    elif s == 'drag':
        x1, y1, x2, y2 = map(int, steps[i:i + 4]); i += 4
        ox, oy = origin(); x1 += ox; x2 += ox; y1 += oy - 18; y2 += oy - 18  # measured with the window at 0, 18
        subprocess.run(['xdotool', 'mousemove', str(x1), str(y1), 'sleep', '0.3', 'mousedown', '1'], check=True)
        for k in range(1, 11): subprocess.run(['xdotool', 'mousemove', str(x1 + (x2 - x1) * k // 10), str(y1 + (y2 - y1) * k // 10), 'sleep', '0.03'], check=True)
        subprocess.run(['xdotool', 'mouseup', '1'], check=True); time.sleep(1)
    elif s == 'shot': shot(steps[i]); i += 1
    elif s == 'tabs': print(json.dumps([n['name'] + (' *' if n['selected'] else '') for n in tabs()], ensure_ascii=False))
    elif s == 'hashes':
        for f in sorted(os.listdir(docs)): print(hashlib.sha256(open(f'{docs}/{f}', 'rb').read()).hexdigest()[:16], f)
    else: raise SystemExit('unknown step ' + s)
