"""Independent PDF raster checks. No job records, detection or output maps."""
import json
import subprocess
from pathlib import Path
import sys
import cv2 as cv
import numpy as np

cv.setNumThreads(1)


def render(path):
    info = subprocess.check_output(['pdfinfo', path]).decode()
    count = int(next(line.split()[1] for line in info.splitlines() if line.startswith('Pages:')))
    for number in range(1, count + 1):
        raw = subprocess.check_output(['pdftoppm', '-scale-to', '1100', '-gray', '-singlefile',
                                       '-f', str(number), '-l', str(number), path])
        yield cv.imdecode(np.frombuffer(raw, np.uint8), cv.IMREAD_GRAYSCALE)


def features(image):
    mask = cv.threshold(image, 0, 255, cv.THRESH_OTSU | cv.THRESH_BINARY_INV)[1]
    _, _, stats, _ = cv.connectedComponentsWithStats(mask)
    glyphs = np.array([(x, y, w, h) for x, y, w, h, area in stats[1:]
                       if 3 <= h <= 40 and w <= 55 and area >= 6])
    if len(glyphs) < 25:
        return None
    x, y, w, h = glyphs.T
    left, right = np.percentile(x, [2, 98])
    return np.median(h), (right-left)/image.shape[1], (left+right)/image.shape[1]-1


def margin_debris(image):
    # Ignore a continuous dark cover. Scanner fragments can sit well inside
    # a newly added white border, so find isolated marks outside dense rows.
    dark = image < 135
    if dark.mean() > .45:
        return False
    h, w = image.shape
    _, _, stats, _ = cv.connectedComponentsWithStats(dark.astype(np.uint8))
    x, y, widths, heights, areas = stats[1:].T
    edge = (y < h*.1) | (y+heights > h*.90) | (x < w*.04) | (x+widths > w*.96)
    line = (widths > .25*w) & (heights < .04*h) & ((y < .04*h) | (y > .96*h))
    if np.any(line) or np.any(edge & (areas > .008*h*w) & (areas < .16*h*w)):
        return True
    dense = np.flatnonzero(dark.sum(axis=1) > .08*w)
    if len(dense) > 20:
        outer = (y+heights < dense[0]-h*.025) | (y > dense[-1]+h*.025)
    else:
        outer = edge
    isolated = outer & (areas >= 6)
    return bool(np.any(isolated & (areas > 70)) or isolated.sum() >= 4)


def compare(source, output, neighbors):
    faults = set()
    if margin_debris(output):
        faults.add('dirt')
    if np.mean(output < 180) < .0001 and np.mean(source < 120) > .01:
        faults.add('blank')
    if np.median(source) < 60 and np.median(output) > 165 and 'blank' not in faults:
        faults.add('picture')
    metrics = features(output)
    original = features(source)
    if metrics is None or original is None or not neighbors:
        faults.add('unknown')
    else:
        height, width, center = metrics
        # Compare the change, not the absolute type size of a title or note.
        gain = height/original[0]
        if abs(center) > .18 and width > .35:
            faults.add('placement')
        if abs(gain/np.median(neighbors)-1) > .28:
            faults.add('size')
    detector = cv.ORB_create(2500)
    a, da = detector.detectAndCompute(source, None)
    b, db = detector.detectAndCompute(output, None)
    if da is None or db is None or len(db) < 2:
        return faults | {'unknown'}
    matches = [m for m, n in cv.BFMatcher(cv.NORM_HAMMING).knnMatch(da, db, k=2)
               if m.distance < .74*n.distance]
    if len(matches) < 12:
        return faults | {'unknown'}
    matrix, inliers = cv.estimateAffinePartial2D(
        np.float32([a[m.queryIdx].pt for m in matches]),
        np.float32([b[m.trainIdx].pt for m in matches]))
    if matrix is None or inliers.sum() < 10:
        return faults | {'unknown'}
    mapped = matrix @ np.array([source.shape[1]/2, source.shape[0]/2, 1])
    if metrics and abs(metrics[2]) > .1 and np.max(abs(mapped / np.array(output.shape[::-1]) - .5)) > .1:
        faults.add('placement')
    if matrix[0, 0] <= abs(matrix[0, 1]):
        faults.add('order')
    aligned = cv.warpAffine(output, matrix, source.shape[::-1],
                            flags=cv.WARP_INVERSE_MAP | cv.INTER_LINEAR, borderValue=255)
    ink = cv.adaptiveThreshold(source, 255, cv.ADAPTIVE_THRESH_GAUSSIAN_C,
                               cv.THRESH_BINARY_INV, 31, 22)
    support = cv.erode(aligned, np.ones((5, 5), np.uint8)) < 195
    _, labels, stats, _ = cv.connectedComponentsWithStats(ink)
    covered = np.bincount(labels.ravel(), weights=support.ravel(), minlength=len(stats))
    x, y, w, h, area = stats.T
    glyph = (h >= 4) & (h <= 40) & (w <= 55) & (area >= 10)
    lost = glyph & (covered < .3*area)
    # Require a local cluster of missing strong marks. Faint paper grain
    # and bleed-through scattered across the sheet are not missing words.
    strong = np.bincount(labels.ravel(), weights=(source < 130).ravel(), minlength=len(stats))
    missing = lost & (strong > .5*area)
    cells = (y//80)*100 + x//80
    losses = np.bincount(cells[missing], minlength=cells.max()+1)
    totals = np.bincount(cells[glyph], minlength=cells.max()+1)
    if np.any((losses >= 3) & (losses > .45*totals)):
        faults.add('print')
    # A mixed-mode block seam is a new step in background tone across a
    # long straight line. Compare locally smoothed paper, excluding text.
    for view in [aligned, aligned.T]:
        paper = cv.morphologyEx(view, cv.MORPH_CLOSE, np.ones((7, 7), np.uint8))
        mid = (paper >= 105) & (paper < 215)
        step = mid[:-4] & (paper[4:] > 248) | mid[4:] & (paper[:-4] > 248)
        if np.max(step.sum(axis=1)) > .2*view.shape[1] and mid.mean() < .45:
            if np.mean((aligned > 245) & (source < 215)) > .18:
                faults.add('picture')
    for row in range(0, source.shape[0]-79, 80):
        for col in range(0, source.shape[1]-79, 80):
            patch = np.s_[row:row+80, col:col+80]
            before, after = source[patch], aligned[patch]
            if np.mean((before > 50) & (before < 200)) > .65 and before.std() > 30:
                if after.std() < .35*before.std():
                    faults.add('picture')
    return faults


def fingerprint(image):
    return cv.resize(image, (32, 32), interpolation=cv.INTER_AREA).astype(float)


def pair_pages(inputs, outputs):
    # Align a count mismatch using ordered raster fingerprints. An insertion
    # could belong to either adjacent source, so flag both as uncertain.
    if len(inputs) == len(outputs):
        return outputs, set()
    n, m = len(inputs), len(outputs)
    costs = np.full((n+1, m+1), np.inf)
    costs[0, :] = np.arange(m+1)
    costs[:, 0] = np.arange(n+1)
    moves = np.zeros_like(costs, dtype=int)
    moves[0, :] = 2
    moves[:, 0] = 1
    keys = list(map(fingerprint, outputs))
    for i, source in enumerate(inputs, 1):
        key = fingerprint(source)
        for j, target in enumerate(keys, 1):
            distance = min(1.5, np.mean(abs(key-target))/32)
            options = (costs[i-1, j-1]+distance, costs[i-1, j]+1, costs[i, j-1]+1)
            moves[i, j] = np.argmin(options)
            costs[i, j] = min(options)
    paired = [None]*n
    uncertain = set()
    i, j = n, m
    while i or j:
        move = moves[i, j]
        if move == 2:
            uncertain.update(k for k in (i-1, i) if 0 <= k < n)
            j -= 1
        elif move == 1:
            i -= 1
            uncertain.add(i)
        else:
            i -= 1
            j -= 1
            paired[i] = outputs[j]
    return paired, uncertain


def judge(inputs, outputs):
    outputs, uncertain = pair_pages(inputs, outputs)
    metrics = []
    for src, dst in zip(inputs, outputs):
        before = features(src)
        after = features(dst) if dst is not None else None
        metrics.append(after[0]/before[0] if before and after else None)
    keys = np.stack(list(map(fingerprint, inputs)))
    results = []
    for i, (source, output) in enumerate(zip(inputs, outputs)):
        if i in uncertain:
            results.append({'leaves', 'unknown'})
            continue
        adjacent = [m for j, m in enumerate(metrics) if m and 0 < abs(i-j) <= 3]
        faults = compare(source, output, adjacent)
        distances = np.mean(abs(keys-fingerprint(output)), axis=(1, 2))
        # A blank sheet is often nearest after thresholding. Require a
        # distinctive matching source before asserting a reordering.
        best = np.argmin(distances)
        if (distances[best] < .55*distances[i] and keys[best].std() > 10 and
                np.corrcoef(keys[best].ravel(), fingerprint(output).ravel())[0, 1] > .9):
            faults.add('order')
        results.append(faults)
    return results


def judge_sheets(inputs, outputs, folds):
    # Split at the source annotation, never at the engine's proposed cutter.
    expected = []
    owners = []
    for index, image in enumerate(inputs):
        x = folds.get(str(index+1))
        if x is None:
            expected.append(image)
        else:
            cut = round(image.shape[1]*x)
            expected.extend([image[:, :cut], image[:, cut:]])
        owners.extend([index]*(len(expected)-len(owners)))
    findings = [set() for _ in inputs]
    paired, _ = pair_pages(expected, outputs)
    pictures = [[] for _ in inputs]
    for owner, faults, target, source in zip(owners, judge(expected, outputs), paired, expected):
        findings[owner].update(faults)
        pictures[owner].append(target if target is not None else np.full_like(source, 255))
        if str(owner+1) in folds and 'print' in faults:
            rim = source[:, -30:] if len(pictures[owner]) == 1 else source[:, :30]
            if np.mean(rim < 120) > .02:
                findings[owner].add('leaves')
    return findings, pictures


def run(folder):
    inputs = list(render(folder/'sample.pdf'))
    choice = json.loads((folder/'choice.json').read_text())
    annotation = folder/'folds.json'
    folds = json.loads(annotation.read_text()) if annotation.exists() else {}
    for path in sorted(folder.glob('*-*.pdf')):
        outputs = list(render(path))
        expected = inputs.copy()
        if 'remembered' in path.name:
            for page, override in choice.items():
                if override['rotationDegrees'] == 90:
                    expected[int(page)-1] = cv.rotate(expected[int(page)-1], cv.ROTATE_90_CLOCKWISE)
        findings, pictures = judge_sheets(expected, outputs, folds)
        (folder/(path.stem+'.json')).write_text(json.dumps([sorted(f) for f in findings]))
        if folder.parent.name == 'open':
            for i, faults in enumerate(findings):
                pair = [expected[i], *pictures[i]]
                small = np.hstack([cv.resize(img, (round(400*img.shape[1]/img.shape[0]), 400),
                                             interpolation=cv.INTER_AREA) for img in pair])
                for kind in faults or ['pass']:
                    dest = folder.parent/kind
                    dest.mkdir(exist_ok=True)
                    cv.imwrite(str(dest/f'{folder.name}-{path.stem}-{i+1}.jpg'), small)


if __name__ == '__main__':
    for arg in sys.argv[1:]:
        run(Path(arg))
