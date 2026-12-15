// Build the two tutorials directly from full, uncropped product captures.
import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';

for (const route of process.argv.slice(2)) {
    const dir = '.devkit/scans-v2/clean-scans/' + route;
    const read = async (name) => JSON.parse(await readFile(dir + '/' + name + '.json', 'utf8'));
    const {
        viewport: { width, height },
        mode: view,
        locale: lang,
    } = await read('proof');
    const source = await read('shots');
    const phone = view === 'phone';
    const still = (name, seconds) => ({ file: source[name].file, seconds });
    const framed = (name, seconds, detail) => ({ ...still(name, seconds), focus: source[name].focus, detail });
    const target = (name, seconds, w, h, options = {}) => {
        const { focus } = source[name];
        const [x, y, bw, bh] = focus;
        const left = Math.round(Math.max(0, Math.min(width - w, x + (bw - w) / 2)));
        const top = Math.round(Math.max(0, Math.min(height - h, y + (bh - h) / 2)));
        assert(bw <= w && bh <= h && x + bw <= width && y + bh <= height);
        return { ...framed(name, seconds, [left, top, w, h]), ...options };
    };
    const steps = [];
    const step = (id, ...shots) => steps.push({ id, shots });
    step('more-tools', still('reader', 1.5), target('reader', 3, phone ? 104 : 250, phone ? 48 : 62), still('menu', 1));
    if (phone) {
        assert(!Object.keys(source).some((key) => key.startsWith('swipe-')), 'Recheck Scan cleanup position in More tools');
        step('scan-cleanup', framed('tool', 3, [0, source.tool.focus[1] - 56, width, 168]));
    } else {
        step('scan-cleanup', target('tool', 3, 280, 116));
    }
    // Keep the comparison stationary as the selected side changes.
    const detail = phone ? [0, source.preview.focus[1] - 4, width, 60] : [335, 95, 315, 63];
    step('original', still('preview', 1.5), framed('preview', 2.75, detail), still('original', 1.25));
    step('cleaned', framed('original', 2.75, detail), still('edges', 1.5));
    if (phone) {
        step(
            'page-count',
            target('edges', 2.75, width, 64),
            still('count', 1.2),
            { ...framed('count', 3.5, [0, source.count.focus[1] - 57, width, 81]), click: false },
            target('back', 2.6, 248, 53),
            still('run', 1),
        );
    } else {
        step('page-count', target('edges', 3.75, 310, 68, { click: false }));
    }
    step('clean-up', target('run', 3.25, phone ? width : 265, phone ? 64 : 85), still('processing', 1.75));
    step(
        'save-copy',
        still('done', 1),
        framed('done', 3.5, phone ? [8, source.done.focus[1] - 95, 344, 162] : [648, 630, 321, 124]),
        still('saved', 1.25),
    );
    step(
        'check-copy',
        { file: 'result/first.png', seconds: 3.5, detail: phone ? [111, 566, 138, 74] : [0, 733, 280, 29] },
        { file: 'result/last.png', seconds: 3.5, detail: phone ? [111, 566, 138, 74] : undefined },
    );
    await writeFile(dir + '/story.json', JSON.stringify({ slug: 'clean-scans', view, lang, width, height, steps }, null, 2));
    console.log(
        dir,
        steps.flatMap((s) => s.shots).reduce((n, s) => n + s.seconds, 0),
    );
}
