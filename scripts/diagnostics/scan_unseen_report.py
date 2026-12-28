"""Only aggregate results cross the private directory boundary."""
import hashlib
import json
from pathlib import Path
import sys


def summarize(root, limit):
    rows = (root/'manifest').read_bytes().splitlines(keepends=True)[:limit]
    print('Sealed SHA256', hashlib.sha256(b''.join(
        row for row in rows if json.loads(row)['group'] == 'sealed')).hexdigest())
    kinds = ['any', 'print', 'dirt', 'placement', 'leaves', 'size', 'picture', 'order', 'unknown']
    print('group engine choice pages books timed_pages ms/page', *kinds)
    for group in ['open', 'sealed']:
        folders = [root/group/str(json.loads(row)['slot']) for row in rows
                   if json.loads(row)['group'] == group]
        for engine in ['stable', 'main']:
            for choice in ['default', 'remembered']:
                name = engine+'-'+choice
                books = []
                times = []
                timed_pages = 0
                for folder in folders:
                    count = len(json.loads((folder/'pages.json').read_text()))
                    report = folder/(name+'.json')
                    if report.exists():
                        faults = json.loads(report.read_text())
                        if len(faults) != count:
                            raise ValueError('Incomplete judge coverage')
                        books.append(faults)
                        timed_pages += count
                        times.append(float((folder/(name+'.pdf.ms')).read_text()))
                    elif (folder/(name+'.pdf.error')).exists():
                        books.append([['unknown'] for _ in range(count)])
                    else:
                        raise ValueError('Unfinished conversion or audit')
                total = sum(map(len, books))
                timing = round(sum(times)/timed_pages) if timed_pages else 'n/a'
                counts = []
                for kind in kinds:
                    per_book = [sum(bool(page) if kind == 'any' else kind in page
                                    for page in book) for book in books]
                    counts.append(f'{sum(per_book)}/{sum(map(bool, per_book))}')
                print(group, engine, choice, total, len(books), timed_pages, timing, *counts)


if __name__ == '__main__':
    summarize(Path(sys.argv[1]), int(sys.argv[2]))
