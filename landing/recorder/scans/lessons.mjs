// Measured geometry always refers to CSS pixels in uncropped, full-window shots.
import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';

async function build(slug, view, assemble) {
    const dir = '.devkit/scans-v2/' + slug + '/' + view + '-en';
    const json = async (name) => JSON.parse(await readFile(dir + '/' + name + '.json', 'utf8'));
    const {
        viewport: { width, height },
    } = await json('proof');
    const sources = {};
    const load = async (prefix) => {
        const shots = await json(prefix + 'shots');
        for (const [name, entry] of Object.entries(shots)) {
            sources[prefix + name] = { ...entry, file: prefix + entry.file };
        }
    };
    await load('');
    const still = (name, seconds, detail) => ({ file: sources[name].file, seconds, detail });
    const target = (name, seconds, detail, focus = sources[name].focus, click = true) => {
        assert(focus && detail);
        return { ...still(name, seconds, detail), focus, click };
    };
    const motion = (prefix, count = 17, seconds = 0.125) => {
        let last;
        return Array.from({ length: count }, (_, i) => {
            const { file, touch, pointer } = sources[prefix + i];
            const pos = touch || pointer;
            const from = last || pos;
            last = pos;
            return { file, seconds, pointer: pos, from, drag: true, click: false };
        });
    };
    const steps = [];
    const step = (id, ...shots) => steps.push({ id, shots });
    await assemble({ step, still, target, motion, load, sources, phone: view === 'phone' });
    await writeFile(dir + '/story.json', JSON.stringify({ slug, view, lang: 'en', width, height, steps }, null, 2));
    console.log(
        dir,
        steps.flatMap((s) => s.shots).reduce((n, s) => n + s.seconds, 0),
    );
}

async function crop({ step, still, target, motion, load, phone, sources }) {
    await load('result/');
    const top = phone ? [256, 0, 104, 48] : [808, 0, 248, 62];
    const menu = [781, 87, 270, 109];
    const start = [still('reader', 1.5), target('reader', 2.75, top)];
    if (phone) {
        step('more-tools', ...start, still('menu', 1));
        const passes = Object.keys(sources).filter((k) => k.startsWith('menu-')).length;
        assert.equal(passes, 1, 'Recheck Crop Pages position in More tools');
        const y = sources.tool.focus[1];
        step('crop-pages', ...motion('swipe-0-'), still('menu-0', 1), target('tool', 3, [0, y - 56, 360, 168]));
    } else {
        step('fit-height', ...start, target('fit', 3, [781, 518, 270, 113]), still('fitted', 1));
        step('crop-pages', target('fitted', 2.5, top), target('tool', 3, menu));
    }
    const startPoint = sources['drag-0'].pointer;
    step(
        'draw',
        still('outline', 1),
        { ...still('outline', 1.25), pointer: startPoint, click: false },
        ...motion('drag-', 25, 0.125),
        still('drag-24', 1.5),
    );
    const [x, y] = sources.current.focus;
    step(
        'current-page',
        ...(phone ? [still('scope', 1), ...motion('scope-', 17, 2 / 24)] : [still('current', 1)]),
        phone
            ? target('current', 3.25, [0, y - 56, 360, 160], [x - 24, y, 328, 48])
            : target('current', 3.25, [x - 41, y - 49, 250, 101], [x - 25, y, 162, 20]),
    );
    step('apply', target('apply', 2.75, phone ? [0, 576, 360, 64] : [481, 604, 280, 105]), still('cropped', 2));
    step(
        'save-copy',
        target('cropped', 2.75, phone ? top : [0, 0, 245, 65]),
        target('save', 3, phone ? [0, sources.save.focus[1] - 56, 360, 119] : [173, 43, 245, 117]),
    );
    step(
        'check-pages',
        // Include the complete top margin and printed folio on each scan.
        still('result/first', 2.5, phone ? [0, 60, 360, 34] : [0, 0, 254, 113]),
        ...(phone ? motion('result/scroll-') : [target('result/first', 2.1, [361, 0, 250, 72], [528, 10, 36, 36])]),
        still('result/next', 3.25, phone ? [0, 195, 360, 54] : [314, 126, 279, 119]),
    );
}

async function searchable({ step, still, target, load }) {
    await load('reopened/');
    step('open-ocr', still('reader', 1.5), target('reader', 2.75, [808, 0, 248, 80]), target('command', 3, [780, 155, 275, 117]));
    step('all-pages', still('pages', 1.25), target('pages', 2.75, [66, 143, 306, 90]));
    step('language', target('search', 2.5, [546, 143, 285, 81], [567, 184, 228, 32]), target('German', 3, [550, 175, 286, 122]));
    step(
        'remove-english',
        target('filter', 2.75, [546, 143, 285, 81], [567, 184, 134, 32]),
        target('English', 3, [556, 221, 293, 61]),
        still('start', 1.75, [556, 221, 293, 61]),
    );
    step('start-ocr', target('start', 3.5, [689, 674, 320, 68]), still('running', 2.75, [658, 673, 257, 49]));
    step('save', still('save', 2.25, [657, 689, 326, 60]), target('save', 3, [0, 0, 244, 100]));
    step(
        'find',
        still('reopened/pdf', 1.75, [0, 0, 277, 106]),
        target('reopened/find', 2.5, [0, 94, 282, 120]),
        still('reopened/result', 2.5, [0, 133, 274, 113]),
    );
    step('check-word', target('reopened/result', 2.75, [0, 254, 273, 141]), {
        ...target('reopened/highlight', 3.5, [369, 254, 255, 127], [465, 311, 53, 14], false),
        pointer: [530, 330],
    });
}

async function review({ step, still, target, load, sources }) {
    await load('preview/');
    step(
        'open-review',
        still('reader', 1.5),
        target('reader', 2.75, [808, 0, 248, 80]),
        target('command', 3, [780, 190, 275, 112]),
        still('open', 1.5),
    );
    const y = sources.draft.focus[1];
    step(
        'compare',
        ...Array.from({ length: 8 }, (_, i) => ({ ...still('scroll-' + i, 0.18), pointer: [805, 519], click: false })),
        still('draft', 2.5, [224, 401, 263, 112]),
        target('draft', 2.7, [739, y, 288, 83], [952, y + 32, 19, 24]),
    );
    const newY = sources.fixed.focus[1];
    step('correct', still('selected', 1.5, [739, y, 288, 83]), still('selected', 1.75, [541, y + 30, 259, 80]), {
        ...target('fixed', 3.5, [541, newY + 30, 259, 80], [562, newY + 60, 89, 22], false),
        pointer: [662, newY + 85],
    });
    step('export', still('fixed', 2.75), target('export', 3, [806, 96, 250, 69]));
    step(
        'current-page',
        target('page', 3.25, [294, 291, 272, 102], [310, 342, 164, 20]),
        target('confirm', 3, [500, 479, 267, 77]),
        still('saved', 1.25),
    );
    step('check-docx', still('preview/docx', 1.5), {
        ...target('preview/docx', 4, [594, 181, 258, 53], undefined, false),
        pointer: [790, 216],
    });
}

const lessons = { 'crop-pages': crop, 'searchable-pdf': searchable, 'review-to-docx': review };
for (const slug of process.argv.slice(2)) {
    if (process.env.GUIDE_VIEW !== 'phone') {
        await build(slug, 'computer', lessons[slug]);
    }
    if (slug === 'crop-pages') {
        await build(slug, 'phone', lessons[slug]);
    }
}
