import { readFile, writeFile, access } from 'node:fs/promises';

const slug = process.argv[2];
const root = '.devkit/films/' + slug + '/';
const targets = JSON.parse(await readFile(root + 'targets.json', 'utf8'));
const side = [0, 0, 263, 104];
const tabs = [0, 86, 274, 100];
const firstThumb = [0, 140, 274, 154];
const selectedBar = [0, 603, 275, 71];

function still(name, seconds, detail) {
    return { file: name + '.png', seconds, detail };
}
function action(name, seconds, detail, options = {}) {
    if (!targets[name]) {
        throw new Error('Missing target: ' + name);
    }
    return { ...still(name, seconds, detail), focus: targets[name], ...options };
}
function step(id, ...shots) {
    return { id, shots };
}
function sidebar() {
    return [still('open', 1.4), action('sidebar', 2.8, side), still('thumbs', 1.65, tabs)];
}
function center(name) {
    const [x, y, w, h] = targets[name];
    return [x + w / 2, y + h / 2];
}
function motion(name, detail) {
    return Array.from({ length: 8 }, (_, i) => {
        const frame = name + (i + 1);
        return { ...still(frame, i === 7 ? 0.44 : 0.15, detail), drag: true, pointer: center(frame) };
    });
}
function grab(name, detail, seconds = 1.9) {
    return action(name, seconds, detail, { click: false, pointer: center(name) });
}
function save(detail) {
    return step(
        'save-copy',
        action('save', 2.4, [0, 0, 274, 56], { pointer: center('save') }),
        action('save-as', 2.8, [152, 48, 246, 103], { pointer: [295, 123] }),
        still('saved', 1.2),
        still('reopened', 2.6, detail),
    );
}
function annotations() {
    return step('annotations', still('open', 1.4), action('sidebar', 2.6, side), action('annotations', 2.6, tabs));
}
const word = [367, 118, 262, 106];
const label = [536, 165, 260, 127];
const second = [0, 300, 274, 154];
const tools = [0, 132, 274, 123];
const build = {
    'organize-pages': () => [
        step('pages', ...sidebar()),
        step(
            'move',
            grab('from', second, 2.6),
            ...motion('reorder'),
            still('reorder8', 1.25, [0, 460, 274, 174]),
            still('ordered', 2.5, second),
        ),
        step(
            'rotate',
            action('check', 2.6, second),
            still('checked', 1.65, second),
            action('rotate', 3.1, selectedBar),
            still('rotated', 2.25, second),
        ),
        save(second),
    ],
    'combine-pdfs': () => [
        step(
            'choose-files',
            still('open', 1.4),
            action('start', 2.8, [20, 134, 281, 133]),
            action('choose', 3.3, [502, 300, 315, 133], { pointer: [724, 403] }),
        ),
        step(
            'order',
            still('move', 2.1, [322, 271, 286, 133]),
            action('move', 2.9, [738, 256, 284, 135]),
            still('order', 2.5, [322, 271, 286, 133]),
        ),
        step('combine', action('merge', 3.4, [815, 620, 240, 89], { pointer: [997, 670] }), still('merged', 2.4, [0, 0, 273, 100])),
        save(firstThumb),
    ],
    'insert-pages': () => [
        step('pages', ...sidebar()),
        step(
            'position',
            action('before', 3.5, [0, 295, 297, 168], { pointer: center('before') }),
            action('context', 3.4, [126, 542, 258, 119]),
        ),
        step('insert', still('inserted', 3.4, second), still('inserted', 2.6)),
        save(second),
    ],
    'number-pages': () => [
        step('numbering', ...sidebar(), action('numbers', 2.7, [0, 672, 273, 63])),
        step(
            'prefix',
            still('form', 1.9, [0, 344, 271, 122]),
            action('prefix', 2.4, [0, 551, 271, 130]),
            still('filled', 2.2, [0, 551, 271, 130]),
        ),
        step('apply', action('apply', 2.85, [0, 611, 273, 131]), still('applied', 3.7, firstThumb)),
        save(firstThumb),
    ],
    'annotate-pdf': () => [
        annotations(),
        step(
            'highlight',
            action('highlight', 2.6, tools),
            { ...still('word', 1.9, word), pointer: center('word') },
            ...motion('highlight-word', word),
            still('marked', 1.9, word),
        ),
        step(
            'note',
            action('note', 2.6, tools),
            action('place', 2.0, word, { pointer: center('place') }),
            still('comment', 2.25, [290, 177, 275, 84]),
            action('written', 2.9, [435, 88, 270, 106], { pointer: [672, 140] }),
            still('final-note', 1.4, word),
        ),
        save(word),
    ],
    'add-text-arrow': () => [
        annotations(),
        step(
            'text',
            action('text', 2.8, tools),
            action('place-text', 2.3, label, { pointer: center('place-text') }),
            still('entered', 2.2, label),
        ),
        step(
            'arrow',
            action('arrow', 2.7, [0, 172, 274, 96]),
            { ...still('tail', 1.9, label), pointer: center('tail') },
            ...motion('arrow-line', label),
            still('marked', 2.3, label),
        ),
        save(label),
    ],
    'insert-image': () => [
        step('choose-spot', still('thumbs', 1.9), action('location', 2.7, undefined, { pointer: center('location') })),
        step('choose-image', action('insert', 3.1, [554, 321, 272, 112], { pointer: [772, 384] }), still('position', 1.85)),
        step(
            'position',
            grab('position', [461, 184, 269, 188]),
            ...motion('resize', [461, 184, 269, 188]),
            grab('smaller', [454, 184, 262, 139]),
            ...motion('move'),
            action('place-image', 2.65, [518, 242, 276, 145]),
            still('applied-image', 1.8, [467, 223, 276, 135]),
        ),
        save([467, 223, 276, 135]),
    ],
    'print-pages': () => [
        step('print', still('thumbs', 1.8), action('print', 3.9, [76, 0, 267, 94])),
        step('range', action('range', 2.8, [268, 224, 268, 108]), still('typed', 2.6, [268, 224, 268, 108])),
        step('facing', action('facing', 2.8, [269, 345, 347, 130], { pointer: [462, 414] }), still('spread', 3.4, [269, 386, 347, 126])),
        step('preview', action('proceed', 3.7, [535, 570, 270, 115], { pointer: [773, 652] }), still('paper', 4.1)),
    ],

    'export-pages': () => [
        step('select-page', ...sidebar(), action('check', 2.7, firstThumb), still('selected', 1.7, firstThumb)),
        step('export-pages', still('selected', 1.7, selectedBar), action('export', 3.9, selectedBar)),
        step(
            'export-images',
            still('dialog', 2.8, [285, 297, 285, 112]),
            action('export-modal', 3, [480, 485, 289, 91], { pointer: [742, 550] }),
        ),
        step('download', still('format', 3.1, [649, 650, 287, 109]), still('picture', 3.2)),
    ],
};
const story = { slug, view: 'computer', lang: 'en', width: 1056, height: 762, steps: build[slug]() };
for (const { shots } of story.steps) {
    for (const shot of shots) {
        await access(root + shot.file);
        for (const box of [shot.focus, shot.detail].filter(Boolean)) {
            const [x, y, w, h] = box;
            if (!(x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= story.width && y + h <= story.height)) {
                throw new Error('Outside viewport: ' + shot.file + ' ' + box);
            }
        }
    }
}
await writeFile(root + 'story.json', JSON.stringify(story, null, 2) + '\n');
console.log(
    slug,
    story.steps.map((s) => [s.id, s.shots.reduce((a, b) => a + b.seconds, 0).toFixed(1)]),
);
