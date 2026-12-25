"""The unsaved work as both apps record it, compared by content. drafts.py BEFORE_STORE NOW_STORE [EXTRA]
drafts.py left STORE NAME...: only these documents may still be unsaved.
Run it after the app has ended. Ignores counters, times and process facts, nothing else. EXTRA: a document with one more edit made in the drill."""
import glob, hashlib, json, os, sys
SKIP = {'revision', 'persistedRevision', 'createdAt', 'modifiedAt', 'dirty'}
def clean(v):
    if isinstance(v, dict): return {k: c for k, x in sorted(v.items()) if k not in SKIP and (c := clean(x)) not in (None, [], {}, False)}
    if isinstance(v, list): return [clean(x) for x in v]
    return round(float(v), 4) if isinstance(v, (int, float)) and not isinstance(v, bool) else v
PLAIN = {'ranges': [{'prefix': '', 'startNumber': 1.0, 'startPage': 1.0, 'style': 'D'}]}  # numbering 1, 2, 3: the same as no labels
def records(store):
    out, plain = {}, []
    for m in glob.glob(f'{glob.escape(store)}/*/document-store/documents/*/manifest.json'):
        j = json.load(open(m, encoding='utf8')); d = os.path.dirname(m)
        if not j.get('drafts'): continue
        p = json.load(open(f"{d}/{j['drafts']}", encoding='utf8'))['annotationRecovery']['payload']
        work = {'marks': sorted((clean(e) for e in p['entities']), key=lambda e: e['identity']['id']), 'half-written': clean(p['drafts']), 'document': clean(p.get('metadata') or {})}
        if work['document'].get('pageLabels') == PLAIN: del work['document']['pageLabels']; plain.append(os.path.basename(j.get('destination') or '(new document)'))
        # Without an own copy of the pages the record stands on the PDF itself (docs_same proves that one unchanged).
        pages = f"{d}/{j['current']['file']}" if j.get('current') else j.get('destination')
        work['pages'] = hashlib.sha256(open(pages, 'rb').read()).hexdigest() if pages and os.path.exists(pages) else f'missing {pages}'
        if work['marks'] or work['half-written'] or work['document'] or not j.get('destination'): out[os.path.basename(j.get('destination') or '(new document)')] = work
    if plain: print(f'note: {store} records plain numbering 1, 2, 3 as unsaved page labels of {sorted(plain)}')
    return out
if sys.argv[1] == 'left':
    left, want = set(records(sys.argv[2])), set(sys.argv[3:])
    print(f'still unsaved, as expected: {sorted(left)}' if left == want else f'FAIL still unsaved: {sorted(left)}, expected {sorted(want)}'); sys.exit(left != want)
before, now = records(sys.argv[1]), records(sys.argv[2]); extra = sys.argv[3] if len(sys.argv) > 3 else None; bad = 0
if not before: print('FAIL no unsaved work in the copy from before'); sys.exit(1)
for name, was in sorted(before.items()):
    got = now.get(name)
    if got == was or name == extra and got and all(m in got['marks'] for m in was['marks']): continue
    bad += 1; print(f'FAIL unsaved work of {name}: ' + ('is gone' if got is None else ' ; '.join(f'{k} was {json.dumps(was.get(k), ensure_ascii=False)[:300]} now {json.dumps(got.get(k), ensure_ascii=False)[:300]}' for k in {**was, **got} if was.get(k) != got.get(k))))
if extra and extra not in now: bad += 1; print(f'FAIL the new edit in {extra} is gone')
print(f"unsaved work equal by content: {len(before) - bad if bad <= len(before) else 0} of {len(before)}" + (f', plus the new edit in {extra}' if extra in now else '') + (f"; others now: {sorted(set(now) - set(before) - {extra})}" if set(now) - set(before) - {extra} else ''))
sys.exit(1 if bad else 0)
