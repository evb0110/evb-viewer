"""Bookmarks as a tree, page labels, opening page and markup of a PDF, read by qpdf. Usage: structure.py PDF"""
import json, subprocess, sys
q = json.loads(subprocess.run(['qpdf', '--json', '--json-key=qpdf', '--json-key=pages', sys.argv[1]], capture_output=True, check=True).stdout)
objs = q['qpdf'][1]; pages = [p['object'] for p in q['pages']]
def get(v):
    while isinstance(v, str) and v.endswith(' R') and 'obj:' + v in objs: v = objs['obj:' + v].get('value', objs['obj:' + v])
    return v
def page(d):
    d = get(d)
    if isinstance(d, dict): d = get(d.get('/D'))
    return pages.index(d[0]) + 1 if isinstance(d, list) and d[0] in pages else d
def outline(ref):
    items = []
    while ref:
        n = get(ref); items.append([n['/Title'][2:], page(n.get('/Dest', n.get('/A'))), outline(n.get('/First'))]); ref = n.get('/Next')
    return items
root = get(objs['trailer']['value']['/Root'])
def plain(v):
    v = get(v)
    return {k: plain(x) for k, x in v.items() if k != '/Type'} if isinstance(v, dict) else [plain(x) for x in v] if isinstance(v, list) else v
print(json.dumps(dict(bookmarks=outline((get(root.get('/Outlines')) or {}).get('/First')), labels=plain((get(root.get('/PageLabels')) or {}).get('/Nums')),
  opens=page(root.get('/OpenAction')), marks=[a['/Subtype'] for p in pages for a in map(get, get(get(p).get('/Annots')) or [])]), ensure_ascii=False))
