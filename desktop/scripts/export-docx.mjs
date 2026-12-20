// Records the TypeScript DOCX writer (app/utils/docxStreaming.ts) for the desktop port's parity test:
// node desktop/scripts/export-docx.mjs
// writes desktop/tests/fixtures/docx-document.json (each case's pages and word/document.xml) and
// desktop/src/ocr/docx-styles.xml (word/styles.xml). Run from a checkout with node_modules installed.
import { registerHooks } from 'node:module';
import { writeFileSync } from 'node:fs';
import { inflateRawSync } from 'node:zlib';

const root = new URL('../../', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(contracts|ocr-core|app)\/([a-zA-Z0-9/]+)$/.exec(specifier);
        if (match) {
            const base = match[1] === 'app' ? 'app/' : `packages/${match[1]}/`;
            return nextResolve(new URL(`${base}${match[2]}.ts`, root).href, context);
        }
        return nextResolve(specifier, context);
    },
});

const { createDocxFromTextChunks } = await import('../../app/utils/docxStreaming.ts');

/** The named entries of a ZIP, read through its central directory. */
function unzip(bytes) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    let end = bytes.byteLength - 22;
    while (view.getUint32(end, true) !== 0x06054b50) {
        end -= 1;
    }
    const count = view.getUint16(end + 10, true);
    let at = view.getUint32(end + 16, true);
    const entries = {};
    for (let i = 0; i < count; i += 1) {
        const method = view.getUint16(at + 10, true);
        const compressed = view.getUint32(at + 20, true);
        const nameLength = view.getUint16(at + 28, true);
        const extra = view.getUint16(at + 30, true);
        const comment = view.getUint16(at + 32, true);
        const offset = view.getUint32(at + 42, true);
        const name = new TextDecoder().decode(bytes.subarray(at + 46, at + 46 + nameLength));
        const local = offset + 30 + view.getUint16(offset + 26, true) + view.getUint16(offset + 28, true);
        const data = bytes.subarray(local, local + compressed);
        entries[name] = new TextDecoder().decode(method === 8 ? inflateRawSync(data) : data);
        at += 46 + nameLength + extra + comment;
    }
    return entries;
}

const region = (columns, extra = {}) => ({ columns, direction: 'ltr', ...extra });
const layoutPage = (pageNumber, regions, text = regions.flatMap((r) => r.columns.flat()).join('\n')) => ({
    pageNumber,
    text,
    layout: { regions },
});

// Directions are recorded as [region, column or cell, paragraph, rtl] and rebuilt here against the
// very arrays the writer looks up, as `reviewedPage` builds them.
function withDirections(page, entries) {
    const directions = new Map();
    for (const [r, c, p, rtl] of entries) {
        const region = page.layout.regions[r];
        const key = region.table ? region.table.cells[c].paragraphs : region.columns[c];
        if (!directions.has(key)) {
            directions.set(key, new Map());
        }
        directions.get(key).set(p, rtl);
    }
    return { ...page, directions };
}

const cases = [
    { name: 'plain text pages with page breaks', pages: ['First line\nSecond line', 'Next page'] },
    {
        name: 'mixed right-to-left runs and brackets',
        pages: ['שלום (ABC-123) עולם', 'English with עברית inside 42', 'ܫܠܡܐ ܥܠܝܟܘܢ 12 (Ms) ܐܚܝ', 'a < b & "c" \u0007 d'],
    },
    {
        name: 'two columns and a right-to-left region',
        pages: [
            layoutPage(1, [
                region([['Left column paragraph one.'], ['Right column paragraph one.']]),
                region([['עמודה ימנית.'], ['עמודה שמאלית.']], { direction: 'rtl' }),
            ]),
        ],
    },
    {
        name: 'headings notes captions and a structured table',
        pages: [
            layoutPage(1, [
                region([['Chapter']], { kind: 'heading', headingLevel: 1 }),
                region([['Alpha\tBravo']], {
                    kind: 'table',
                    table: {
                        rows: 2,
                        cols: 2,
                        cells: [
                            { row: 0, col: 0, paragraphs: ['Alpha'], direction: 'ltr' },
                            { row: 0, col: 1, paragraphs: ['Bravo'], direction: 'ltr' },
                            { row: 1, col: 0, colSpan: 2, paragraphs: ['Spanning'], direction: 'ltr' },
                        ],
                    },
                }),
                region([['A note at the foot.']], { kind: 'note' }),
                region([['Figure 1.']], { kind: 'caption' }),
                region([['Section']], { kind: 'heading', headingLevel: 3 }),
            ]),
        ],
    },
    {
        name: 'a paragraph broken across a page turn joins and running headers repeat once',
        pages: [
            layoutPage(1, [
                region([['RUNNING TITLE 1']], { kind: 'header' }),
                region([['The first page ends in the middle of a long sentence that runs']]),
            ]),
            layoutPage(2, [
                region([['RUNNING TITLE 2']], { kind: 'header' }),
                region([['on to the next page, where it ends.', 'A new paragraph.']]),
                region([['12']], { kind: 'footer' }),
            ]),
            layoutPage(4, [region([['After a gap the page starts afresh and keeps an open tail']])]),
        ],
    },
    {
        name: 'a hyphenated word across pages',
        pages: [layoutPage(1, [region([['A word split at the line end exam-']])]), layoutPage(2, [region([['ple joins here.']])])],
    },
    {
        name: 'reviewer directions override the automatic one',
        pages: [
            withDirections(layoutPage(1, [region([['Plain English', 'Another']])]), [
                [0, 0, 0, true],
                [0, 0, 1, false],
            ]),
        ],
    },
    { name: 'an empty document', pages: [] },
];

const out = [];
let styles = null;
for (const { name, pages } of cases) {
    const chunks = [];
    for await (const chunk of createDocxFromTextChunks(pages, false)) {
        chunks.push(chunk);
    }
    const entries = unzip(Buffer.concat(chunks));
    styles ??= entries['word/styles.xml'];
    const recorded = pages.map((page) =>
        typeof page === 'string'
            ? { text: page }
            : {
                  text: page.text,
                  pageNumber: page.pageNumber,
                  layout: page.layout,
                  directions: page.directions
                      ? [...page.directions].flatMap(([key, map]) => {
                            const r = page.layout.regions.findIndex(
                                (region) => region.columns.includes(key) || region.table?.cells.some((cell) => cell.paragraphs === key),
                            );
                            const region = page.layout.regions[r];
                            const c = region.table
                                ? region.table.cells.findIndex((cell) => cell.paragraphs === key)
                                : region.columns.indexOf(key);
                            return [...map].map(([p, rtl]) => [r, c, p, rtl]);
                        })
                      : [],
              },
    );
    out.push({ name, pages: recorded, documentXml: entries['word/document.xml'], entries: Object.keys(entries) });
}
writeFileSync(new URL('desktop/tests/fixtures/docx-document.json', root), JSON.stringify(out, null, 1) + '\n');
writeFileSync(new URL('desktop/src/ocr/docx-styles.xml', root), styles);
console.log(`${out.length} cases`);
// The writer yields through a MessageChannel, which keeps the event loop open.
process.exit(0);
