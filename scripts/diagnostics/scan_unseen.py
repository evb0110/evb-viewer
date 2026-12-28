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


def compare(source, output, neighbors):
    faults = set()
    metrics = features(output)
    if metrics is None or not neighbors:
        faults.add('unknown')
    else:
        height, width, center = metrics
        typical = np.median(neighbors, axis=0)
        if abs(center) > .18 or abs(width-typical[1]) > .22:
            faults.add('placement')
        if abs(height/typical[0]-1) > .28:
            faults.add('size')
    rim = np.concatenate([output[:24].ravel(), output[-24:].ravel(),
                          output[:, :24].ravel(), output[:, -24:].ravel()])
    if np.mean(rim < 120) > .012:
        faults.add('dirt')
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
    if np.max(abs(mapped / np.array(output.shape[::-1]) - .5)) > .1:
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
    if lost.sum() >= max(3, .025*glyph.sum()):
        faults.add('print')
    for row in range(0, source.shape[0]-79, 80):
        for col in range(0, source.shape[1]-79, 80):
            patch = np.s_[row:row+80, col:col+80]
            before, after = source[patch], aligned[patch]
            if np.mean((before > 50) & (before < 200)) > .35 and before.std() > 25:
                if after.std() < .5*before.std() or np.mean((after > 50) & (after < 200)) < .05:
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
    metrics = [features(image) if image is not None else None for image in outputs]
    keys = np.stack(list(map(fingerprint, inputs)))
    results = []
    for i, (source, output) in enumerate(zip(inputs, outputs)):
        if i in uncertain:
            results.append({'leaves', 'unknown'})
            continue
        adjacent = [m for j, m in enumerate(metrics) if m and 0 < abs(i-j) <= 3]
        faults = compare(source, output, adjacent)
        distances = np.mean(abs(keys-fingerprint(output)), axis=(1, 2))
        if distances.min() < .55*distances[i]:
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
