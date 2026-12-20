// Records `readOcrLayerLayout` (packages/ocr-core) on synthetic EVB OCR layers for the desktop
// port's parity test: node desktop/scripts/export-ocr-layout.mjs > desktop/tests/fixtures/ocr-layout.json
// Run from a checkout with node_modules installed (the contracts import valibot).
import { registerHooks } from 'node:module';

const packages = new URL('../../packages/', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(contracts|ocr-core)\/([a-zA-Z0-9/]+)$/.exec(specifier);
        if (match) {
            return nextResolve(new URL(`${match[1]}/${match[2]}.ts`, packages).href, context);
        }
        return nextResolve(specifier, context);
    },
});

const { readOcrLayerLayout } = await import('../../packages/ocr-core/readOcrLayerLayout.ts');

// One line: block, text, left/right origins, baseline, size, and optional structure.
const line = (block, text, left, right, baseline, size = 10, extra = {}) => ({ block, text, left, right, baseline, size, ...extra });

// A column of prose lines from `top` down, 14 units apart.
function column(block, texts, left, right, top, extra = {}) {
    return texts.map((text, index) => line(block, text, left, right, top - index * 14, 10, extra));
}

const body = (n) => `Body line ${n} of the running text with enough letters`;

const cases = [
    {
        name: 'one column with an indented paragraph and a hyphenated word',
        lines: [
            ...column(
                0,
                ['The first paragraph begins here and', 'goes on across the line with a hyphen-', 'ated word joined.'],
                50,
                500,
                700,
            ),
            line(0, 'A second paragraph starts indented on this line.', 70, 500, 658),
            line(0, 'It continues on the next line of the column.', 50, 500, 644),
        ],
    },
    {
        name: 'two columns read left then right',
        lines: [
            ...column(0, [body(1), body(2), body(3), body(4)], 50, 280, 700),
            ...column(1, [body(5), body(6), body(7), body(8)], 320, 550, 700),
        ],
    },
    {
        name: 'two right-to-left columns read right then left',
        lines: [
            ...column(0, ['שלום עולם זה טקסט בעברית ארוך', 'שורה שנייה של העמודה הימנית', 'ועוד שורה שלישית בעמודה'], 550, 320, 700),
            ...column(1, ['עמודה שמאלית בעברית ארוכה מאוד', 'שורה שנייה בעמודה השמאלית', 'שורה שלישית בעמודה השמאלית'], 280, 50, 700),
        ],
    },
    {
        name: 'a tagged heading over a column',
        lines: [
            line(0, 'Chapter One', 200, 400, 740, 18, { role: 'heading', headingLevel: 1 }),
            ...column(1, [body(1), body(2), body(3)], 50, 550, 700, { role: 'body' }),
        ],
    },
    {
        name: 'an untagged large line reads as a heading',
        lines: [line(0, 'Introduction', 200, 400, 740, 16), ...column(1, [body(1), body(2), body(3)], 50, 550, 700)],
    },
    {
        name: 'a table of two cells in one row after a heading',
        lines: [
            line(0, 'Chapter', 70, 200, 600, 14, { role: 'heading', headingLevel: 1 }),
            line(1, 'Alpha', 70, 150, 520, 10, { role: 'table', tableCell: { tableId: 0, row: 0, col: 0 } }),
            line(2, 'Bravo', 300, 380, 520, 10, { role: 'table', tableCell: { tableId: 0, row: 0, col: 1 } }),
        ],
    },
    {
        name: 'a table with a spanning cell and two rows',
        lines: [
            line(0, 'Name', 70, 150, 520, 10, { role: 'table', tableCell: { tableId: 3, row: 0, col: 0, colSpan: 2 } }),
            line(1, 'Left', 70, 150, 500, 10, { role: 'table', tableCell: { tableId: 3, row: 1, col: 0 } }),
            line(2, 'Right', 300, 380, 500, 10, { role: 'table', tableCell: { tableId: 3, row: 1, col: 1 } }),
        ],
    },
    {
        name: 'notes and a caption keep their kind and consecutive notes merge',
        lines: [
            ...column(0, [body(1), body(2), body(3)], 50, 550, 700),
            line(1, 'Figure 1. A caption under a plate.', 100, 450, 600, 9, { role: 'caption' }),
            line(2, '1 A first note at the foot of the page.', 50, 550, 120, 8, { role: 'note' }),
            line(3, '2 A second note follows it here.', 50, 550, 108, 8, { role: 'note' }),
        ],
    },
    {
        name: 'a running title split into the header and the first body line',
        lines: [
            line(0, 'RUNNING', 50, 150, 760, 10, { role: 'header' }),
            line(1, 'TITLE', 450, 550, 760, 10, { role: 'body' }),
            line(1, 'Then the body starts well below the running title.', 50, 550, 730, 10, { role: 'body' }),
            line(1, 'And continues on its next line here.', 50, 550, 716, 10, { role: 'body' }),
        ],
    },
    {
        name: 'a narrow margin note becomes an aside region',
        lines: [...column(0, [body(1), body(2), body(3), body(4)], 100, 500, 700), line(1, 'marg', 10, 40, 680, 8)],
    },
    {
        name: 'explicit paragraph breaks start paragraphs',
        lines: [
            line(0, 'First paragraph line one', 50, 500, 700, 10, { paragraphBreak: true }),
            line(0, 'continues here', 50, 500, 686),
            line(0, 'Second paragraph by an explicit break', 50, 500, 672, 10, { paragraphBreak: true }),
        ],
    },
    {
        name: 'a full-width title between two column stretches',
        lines: [
            ...column(0, [body(1), body(2), body(3)], 50, 280, 700),
            ...column(1, [body(4), body(5), body(6)], 320, 550, 700),
            line(2, 'A centered line that spans the whole width of the page', 50, 550, 600),
            ...column(3, [body(7), body(8), body(9)], 50, 280, 560),
            ...column(4, [body(10), body(11), body(12)], 320, 550, 560),
        ],
    },
    { name: 'an empty layer', lines: [] },
    {
        name: 'one-word lines take the direction of their letters',
        lines: [line(0, 'שלום', 300, 300, 700), line(1, 'hello', 300, 300, 680), line(2, '123', 300, 300, 660)],
    },
];

const out = cases.map(({ name, lines }) => ({ name, lines, layout: readOcrLayerLayout(lines) }));
process.stdout.write(JSON.stringify(out, null, 1) + '\n');
