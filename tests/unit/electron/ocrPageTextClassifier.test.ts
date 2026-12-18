import { readFileSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { decodePdfOcrTextVisibilityReport, type IPdfOcrLayerLine, type IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import { readOcrLayerLayout, strongTextDirection } from '@ocr-core/readOcrLayerLayout';
import {
    MIXED_COLUMN_PAGE,
    MIXED_COLUMN_PARAGRAPHS,
    RTL_TWO_COLUMN_PAGE,
    RTL_TWO_COLUMN_PARAGRAPHS,
} from '@tests/helpers/rtlOcrLayerLines';

function visibility(overrides: Partial<IPdfOcrPageTextVisibility> = {}): IPdfOcrPageTextVisibility {
    return {
        pageNumber: 1,
        evbOcrLayer: false,
        paintedText: false,
        hiddenText: false,
        uncertain: null,
        unsupported: null,
        evbOcrLines: null,
        imageCoverage: 0,
        bitonalImageCoverage: 0,
        rotation: 0,
        ...overrides,
    };
}

describe('OCR text visibility report contract', () => {
    it('decodes the native text-visibility report both languages read', async () => {
        const fixture: unknown = JSON.parse(
            await readFile(resolve(process.cwd(), 'native/protocol-fixtures/pdf-page-ops-ocr-text-visibility.json'), 'utf8'),
        );
        expect(decodePdfOcrTextVisibilityReport(fixture).pages.map((page) => page.pageNumber)).toEqual([1, 3]);
        expect(() =>
            decodePdfOcrTextVisibilityReport({
                ...(fixture as object),
                schemaVersion: 1,
            }),
        ).toThrow();
        expect(() =>
            decodePdfOcrTextVisibilityReport({
                ...(fixture as object),
                pages: [
                    {
                        ...visibility(),
                        extra: true,
                    },
                ],
            }),
        ).toThrow();
    });
});

// The lines evb-pdf-page-ops reads from page 1 of the 1677 breviary a user
// reported, as an OCR layer EVB wrote: a title across the page over two columns.
const lines: IPdfOcrLayerLine[] = JSON.parse(
    readFileSync(join(process.cwd(), 'tests/fixtures/electron/early-print/breviary-1677-page-1.layer-lines.json'), 'utf8'),
);

describe('OCR layer layout', () => {
    it('sets a two-column page as its title over two columns of paragraphs', () => {
        const { regions } = readOcrLayerLayout(lines);
        expect(regions.map((region) => region.columns.length)).toEqual([1, 2, 1]);
        expect(regions[0]!.columns[0]).toEqual(['RUBRICZE GENERALES BREVIARIL']);
        const [left, right] = regions[1]!.columns as [string[], string[]];
        // The left column ends where the right begins; neither takes the other's text.
        expect(left.join(' ')).not.toContain('De Dominicis');
        expect(right.join(' ')).not.toContain('Semiduplicifit');
        // Paragraphs join their lines, and a line-end hyphen joins its word.
        expect(left).toContainEqual(
            expect.stringMatching(
                /^3\. Habet primas .* de Concurrentia Officii; & totum Officium fit de Duplici\. incipiendo à primis .* ponitur,$/u,
            ),
        );
        // Lines beside a drop cap stay in their paragraph.
        expect(right).toContainEqual(expect.stringMatching(/^Fficium fit Simplex in diebus Ferialibus , quando occurrit fieri de Feria/u));
        expect(right.at(-1)).toBe('à. De');
        // The edge of the facing page is not a third column.
        expect(regions[2]!.columns[0]!.join(' ').length).toBeLessThan(40);
    });

    it('reads a right-to-left page right column first, with paragraphs set from the right edge', () => {
        // Right-to-left lines start right of where they end; their extent is not negative.
        expect(RTL_TWO_COLUMN_PAGE.filter((line) => line.left < line.right)).toEqual([]);
        expect(readOcrLayerLayout(RTL_TWO_COLUMN_PAGE).regions).toEqual([
            { columns: [[RTL_TWO_COLUMN_PARAGRAPHS.title]], direction: 'rtl' },
            { columns: [RTL_TWO_COLUMN_PARAGRAPHS.right, RTL_TWO_COLUMN_PARAGRAPHS.left], direction: 'rtl' },
        ]);
    });

    it('keeps a bilingual page in its majority direction and each column in its own', () => {
        expect(readOcrLayerLayout(MIXED_COLUMN_PAGE).regions).toEqual([
            { columns: [MIXED_COLUMN_PARAGRAPHS.english, MIXED_COLUMN_PARAGRAPHS.hebrew], direction: 'ltr' },
        ]);
        // With the Hebrew column the longer one, the page reads from the right.
        const hebrewMajority = MIXED_COLUMN_PAGE.map((line) =>
            line.left > line.right ? { ...line, text: `${line.text} ${line.text} ${line.text}` } : line,
        );
        const [region] = readOcrLayerLayout(hebrewMajority).regions;
        expect(region?.direction).toBe('rtl');
        expect(region?.columns[0]?.[0]).toMatch(/^הטקסט העברי/u);
        expect(region?.columns[1]).toEqual(MIXED_COLUMN_PARAGRAPHS.english);
    });

    it('keeps a centered one-word heading above its paragraph and a margin note after it', () => {
        const body = (block: number) =>
            ['פסקה ראשונה של הגוף נמשכת', 'לאורך כל רוחב העמוד', 'ומסתיימת בשורה השלישית'].map((text, index) => ({
                block,
                text,
                left: 900,
                right: 100,
                baseline: 900 - 40 * index,
                size: 30,
            }));
        // One word: its first and last glyph origins coincide.
        const heading = { block: 0, text: 'מבוא', left: 540, right: 540, baseline: 980, size: 40 };
        const page = [heading, ...body(1)];
        expect(readOcrLayerLayout(page).regions).toEqual([
            { columns: [['מבוא', 'פסקה ראשונה של הגוף נמשכת לאורך כל רוחב העמוד ומסתיימת בשורה השלישית']], direction: 'rtl' },
        ]);
        const note = { block: 2, text: 'הערה', left: 990, right: 990, baseline: 860, size: 20 };
        expect(readOcrLayerLayout([...page, note]).regions[0]?.columns[0]?.at(-1)).toBe('הערה');
    });

    it('preserves short single-column lines in reading order instead of demoting them as asides', () => {
        // Matches saved-rtl-ocr.pdf page 1: an 11-letter Arabic greeting above a 17-letter line.
        const arabicPage: IPdfOcrLayerLine[] = [
            { block: 0, text: 'السلام عليكم', left: 1707, right: 1432, baseline: 549, size: 96 },
            { block: 1, text: 'اللغة العربية جميلة', left: 1707, right: 1313, baseline: 383, size: 108 },
        ];
        expect(readOcrLayerLayout(arabicPage).regions).toEqual([{ columns: [['السلام عليكم', 'اللغة العربية جميلة']], direction: 'rtl' }]);
    });

    it('reads Georgian as left to right, beside Arabic too', () => {
        expect(strongTextDirection('მშვიდი არქივი')).toBe('ltr');
        expect(strongTextDirection('მშვიდი არქივი يسجل الأرشيف')).toBe('ltr');
        expect(strongTextDirection('يسجل الأرشيف მშვიდი')).toBe('rtl');
    });

    it('reads the direction of one-word lines from their letters', () => {
        const words = (texts: string[]) =>
            texts.map((text, index) => ({ block: 0, text, left: 500, right: 500, baseline: 900 - 40 * index, size: 30 }));
        expect(readOcrLayerLayout(words(['שלום', 'עולם', 'ומלואו'])).regions.map((region) => region.direction)).toEqual(['rtl']);
        expect(readOcrLayerLayout(words(['Hello', 'world', 'again'])).regions.map((region) => region.direction)).toEqual(['ltr']);
    });

    it('joins a split word across an OCR paragraph boundary only when the next line returns to the margin', () => {
        const lines: IPdfOcrLayerLine[] = [
            { block: 0, text: 'Tunc patriarcha ele-', left: 216, right: 376, baseline: 533, size: 9, role: 'body' },
            { block: 0, text: 'git sex episcopos', left: 216, right: 370, baseline: 519, size: 9, role: 'body', paragraphBreak: true },
            { block: 0, text: 'alia verba-', left: 216, right: 372, baseline: 505, size: 9, role: 'body' },
            { block: 0, text: 'nova pars', left: 232, right: 366, baseline: 491, size: 9, role: 'body', paragraphBreak: true },
        ];
        expect(readOcrLayerLayout(lines).regions[0]?.columns).toEqual([['Tunc patriarcha elegit sex episcopos alia verba-', 'nova pars']]);
    });

    it('reunites running title fragments above both columns in an existing OCR layer', () => {
        const lines: IPdfOcrLayerLine[] = [
            { block: 0, text: '3', left: 25, right: 25, baseline: 590, size: 9, role: 'header' },
            { block: 1, text: 'PATRIARCHÆ ANTIOCHENI', left: 119, right: 183, baseline: 589, size: 6, role: 'header' },
            { block: 2, text: 'ܡܪܝ ܐܬܐܢܢܣܝܘܣ', left: 203, right: 26, baseline: 561, size: 12, role: 'body' },
            { block: 2, text: 'ܐܠܐ ܚܕ', left: 203, right: 26, baseline: 544, size: 12, role: 'body' },
            { block: 3, text: ': SÆC. VIII. 302', left: 244, right: 375, baseline: 588, size: 8, role: 'body' },
            { block: 3, text: 'scilicet qui accidit corporis', left: 216, right: 363, baseline: 561, size: 9, role: 'body' },
            { block: 3, text: 'post animæ', left: 216, right: 363, baseline: 550, size: 9, role: 'body' },
        ];
        expect(readOcrLayerLayout(lines).regions).toEqual([
            { kind: 'header', columns: [['3 PATRIARCHÆ ANTIOCHENI : SÆC. VIII. 302']], direction: 'ltr' },
            { columns: [['ܡܪܝ ܐܬܐܢܢܣܝܘܣ ܐܠܐ ܚܕ'], ['scilicet qui accidit corporis post animæ']], direction: 'ltr' },
        ]);
    });

    it('preserves explicit semantic block roles, paragraph breaks, and table cell grids', () => {
        const structured: IPdfOcrLayerLine[] = [
            { block: 0, text: 'CHAPTER I', left: 100, right: 400, baseline: 960, size: 42, role: 'heading', headingLevel: 1 },
            { block: 1, text: 'First paragraph line one', left: 100, right: 800, baseline: 880, size: 24, role: 'body' },
            {
                block: 1,
                text: 'Second paragraph via ocr_par',
                left: 100,
                right: 800,
                baseline: 840,
                size: 24,
                role: 'body',
                paragraphBreak: true,
            },
            {
                block: 2,
                text: 'Singular',
                left: 100,
                right: 300,
                baseline: 760,
                size: 22,
                role: 'table',
                tableCell: { tableId: 0, row: 0, col: 0 },
            },
            {
                block: 3,
                text: 'Plural',
                left: 350,
                right: 550,
                baseline: 760,
                size: 22,
                role: 'table',
                tableCell: { tableId: 0, row: 0, col: 1 },
            },
            {
                block: 4,
                text: '1. Footnote apparatus.',
                left: 100,
                right: 700,
                baseline: 120,
                size: 18,
                role: 'note',
            },
        ];
        const { regions } = readOcrLayerLayout(structured);
        expect(regions).toEqual([
            { columns: [['CHAPTER I']], direction: 'ltr', kind: 'heading', headingLevel: 1 },
            { columns: [['First paragraph line one', 'Second paragraph via ocr_par']], direction: 'ltr' },
            {
                columns: [['Singular\tPlural']],
                direction: 'ltr',
                kind: 'table',
                table: {
                    rows: 1,
                    cols: 2,
                    cells: [
                        { row: 0, col: 0, paragraphs: ['Singular'], direction: 'ltr' },
                        { row: 0, col: 1, paragraphs: ['Plural'], direction: 'ltr' },
                    ],
                },
            },
            { columns: [['1. Footnote apparatus.']], direction: 'ltr', kind: 'note' },
        ]);
    });
});
