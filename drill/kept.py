"""kept.py OLD_PROFILE PROFILE: every setting of 0.1.637 has its value, every recent file is still listed, in the same order"""
import json, sys
a, b = sys.argv[1:3]; load = lambda d, f: json.load(open(f'{d}/{f}', encoding='utf8'))
old, new = load(a, 'settings.json'), load(b, 'settings.json')
lost = {k: (v, new.get(k)) for k, v in old.items() if new.get(k) != v}
print(f'ok settings kept: {len(old)}' if old and not lost else f'FAIL settings differ: {lost or "nothing to compare"}')
def recents(x):
    if isinstance(x, dict): return ([x['originalPath']] if isinstance(x.get('originalPath'), str) else []) + [p for v in x.values() for p in recents(v)]
    return [p for v in x for p in recents(v)] if isinstance(x, list) else []
old, new = recents(load(a, 'recentFiles.json')), recents(load(b, 'recentFiles.json'))
print(f'ok recent files kept: {len(old)}' if old and [p for p in new if p in old] == old else f'FAIL recent files differ: before {old}, now {new}')
