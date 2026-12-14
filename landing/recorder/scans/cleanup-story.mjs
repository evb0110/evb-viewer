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
    const target = (name, seconds, w, h, options = {}) => {
        const { file, focus } = source[name];
        const [x, y, bw, bh] = focus;
        const left = Math.round(Math.max(0, Math.min(width - w, x + (bw - w) / 2)));
        const top = Math.round(Math.max(0, Math.min(height - h, y + (bh - h) / 2)));
        assert(bw <= w && bh <= h && x + bw <= width && y + bh <= height);
        return { file, seconds, focus, detail: [left, top, w, h], ...options };
    };
    const steps = [];
    const step = (id, ...shots) => steps.push({ id, shots });
    step('more-tools', still('reader', 1.5), target('reader', 3, 250, 84), still('menu', 1));
    const motion = [];
    if (phone) {
        const passes = Object.keys(source).filter((k) => k.startsWith('menu-')).length;
        assert(passes === 2 || passes === 3, 'Check the menu swipe timing');
        // Keep the real drag over 4.25 s: 3×17×2 or 2×17×3 frames at 24 fps.
        for (let j = 0; j < passes; j++) {
            for (let i = 0; i <= 16; i++) {
                const { file, touch: pointer } = source['swipe-' + j + '-' + i];
                const from = i ? source['swipe-' + j + '-' + (i - 1)].touch : pointer;
                motion.push({ file, seconds: 6 / passes / 24, from, pointer, drag: true, click: false });
            }
            motion.push(still('menu-' + j, 1.5 / passes));
        }
    }
    step('scan-cleanup', ...motion, target('tool', 3, phone ? 300 : 280, 116));
    step('original', still('preview', 1.5), target('preview', 2.75, 250, 84), still('original', 1.25));
    step('cleaned', target('original', 2.75, 250, 84), still('edges', 1.5));
    step('page-count', target('edges', 3.75, phone ? 326 : 310, 78, { click: false }));
    step('clean-up', target('run', 3.25, phone ? 312 : 265, 85), still('processing', 1.75));
    step('save-copy', still('done', 1), target('done', 3.5, 300, 127), still('saved', 1.25));
    step(
        'check-copy',
        { file: 'result/first.png', seconds: 3.5, detail: phone ? [50, 0, 290, 82] : [0, 0, 260, 106] },
        { file: 'result/last.png', seconds: 3.5 },
    );
    await writeFile(dir + '/story.json', JSON.stringify({ slug: 'clean-scans', view, lang, width, height, steps }, null, 2));
    console.log(
        dir,
        steps.flatMap((s) => s.shots).reduce((n, s) => n + s.seconds, 0),
    );
}
