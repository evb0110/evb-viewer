"""Prints the accessibility tree of the running app: depth, role, name, value, states, screen box."""
import sys, gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi
Atspi.init()
limit = int(sys.argv[2]) if len(sys.argv) > 2 else 4000
count = 0
def walk(node, depth):
    global count
    if node is None or count > limit: return
    count += 1
    try:
        states = node.get_state_set()
        flags = ''.join(c for c, s in (('F', 'FOCUSED'), ('S', 'SELECTED'), ('C', 'CHECKED'), ('V', 'SHOWING')) if states.contains(getattr(Atspi.StateType, s)))
        box = node.get_extents(Atspi.CoordType.SCREEN) if node.get_component_iface() else None
        text = ''
        t = node.get_text_iface()
        if t: text = Atspi.Text.get_text(t, 0, min(200, Atspi.Text.get_character_count(t)))
        print('  ' * depth + f"{node.get_role_name()} {node.get_name()!r} {text!r} [{flags}] {(box.x, box.y, box.width, box.height) if box else ''}")
        for i in range(node.get_child_count()): walk(node.get_child_at_index(i), depth + 1)
    except Exception as e: print('  ' * depth + f'! {e}')
desk = Atspi.get_desktop(0)
for i in range(desk.get_child_count()):
    app = desk.get_child_at_index(i)
    if app and (len(sys.argv) < 2 or sys.argv[1] in app.get_name().lower()): walk(app, 0)
