import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { crc32 as zlibCrc32, inflateRawSync } from 'node:zlib';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import {
    crc32,
    createDocxFromTextChunks,
    encodeUtf8,
    resolveDocxParagraphDirection,
    DOCX_MAX_TEXT_RUN_CHARACTERS,
    DOCX_STREAM_CHUNK_BYTES,
    type TDocxTextPage,
} from '@app/utils/docxStreaming';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IDocumentTextCatalogWindow } from '@contracts/documentTextCatalog';
import {
    PDF_OCR_TEXT_VISIBILITY_FORMAT,
    PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
    type IPdfOcrLayerLine,
} from '@contracts/pdfOcrTextVisibility';
import { reviewLines, reviewedPage, createReviewLayout, ocrCorrection, joinTextLines } from '@app/utils/textReview';
import { requirePageNumber } from '@contracts/pageNumbers';
import { RTL_TWO_COLUMN_PAGE, RTL_TWO_COLUMN_PARAGRAPHS } from '@tests/helpers/rtlOcrLayerLines';

// Each platform's text catalog reads a page's EVB OCR layer lines from the
// page-ops engine, the WASM worker in the browser and the native inspection on
// desktop; these stand in for the engine and leave the catalog to the app.
const engine = vi.hoisted(() => ({
    lines: [] as IPdfOcrLayerLine[],
    resolveWindow: null as
        | null
        | ((
              path: string,
              revision: TDocumentRevisionToken,
              firstPage: number,
              lastPage: number,
              pageCount?: number,
          ) => Promise<IDocumentTextCatalogWindow>),
}));

function layerPage(pageNumber: number) {
    return {
        pageNumber,
        evbOcrLayer: true,
        paintedText: false,
        hiddenText: false,
        uncertain: null,
        unsupported: null,
        evbOcrLines: engine.lines,
        imageCoverage: 0,
        bitonalImageCoverage: 0,
        rotation: 0,
    };
}

vi.mock('@app/utils/getOcrCapability', () => ({
    getOcrCapability: () => ({ resolveDocumentTextCatalogWindow: engine.resolveWindow }),
}));
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: async (_type: string, payload: { pages: number[] }) => ({
        format: PDF_OCR_TEXT_VISIBILITY_FORMAT,
        schemaVersion: PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
        pages: payload.pages.map(layerPage),
    }),
}));
vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: async () => ({
        numPages: 1,
        getPage: async () => ({
            getTextContent: async () => ({ items: engine.lines.map((line) => ({ str: line.text, hasEOL: true })) }),
            cleanup: () => undefined,
        }),
        loadingTask: { destroy: async () => undefined },
    }),
}));
vi.mock('@app/platform/browserDocumentStore', () => ({
    browserDocumentStore: {
        assertDocumentRevisionCurrent: async () => undefined,
        readableRevision: async (_ref: string, { token }: { token: string }) => ({ blob: new Blob(), token, instance: 1, byteRevision: 1 }),
    },
}));
vi.mock('@electron/pdf/inspectPdfPageTextVisibility', () => ({
    openPdfPageTextVisibilitySession: () => ({
        inspectPages: async (pageNumbers: readonly number[]) => ({
            status: 'available',
            visibility: new Map(pageNumbers.map((pageNumber) => [pageNumber, layerPage(pageNumber)])),
        }),
        close: async () => undefined,
    }),
}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({ resolveNativePageOpsPath: () => null }));
vi.mock('@electron/utils/appTempDir', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    getAppTempDir: () => tmpdir(),
}));
vi.mock('@electron/file-access/documentStore', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    assertWorkingCopyRevisionCurrent: async () => undefined,
}));

const { prepareDocumentTextCatalogTextPages } = await import('@app/utils/ocr/loadOcrText');
const { readBrowserDocumentTextWindow } = await import('@app/platform/browser-api/browserOcrTextCatalog');
const { readDocumentTextWindow } = await import('@electron/features/ocr/main/documentText');

async function collectDocxBytes(pages: Parameters<typeof createDocxFromTextChunks>[0]) {
    const chunks: Uint8Array[] = [];
    for await (const chunk of createDocxFromTextChunks(pages)) {
        chunks.push(chunk);
    }
    return Buffer.concat(chunks.map((chunk) => Buffer.from(chunk)));
}

interface IZipEntry {
    localFlags: number;
    centralFlags: number;
    crc: number;
    compressedSize: number;
    size: number;
    /** The entry's stored bytes, and the offset just past them. */
    compressed: Buffer;
    dataEnd: number;
}

/**
 * Walks the central directory. For each entry, reads the central record and the
 * local header it points at, then the stored bytes that follow the local header.
 */
function readZipEntries(zip: Buffer) {
    const entries = new Map<string, IZipEntry>();
    const endOfCentralDirectory = zip.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
    const locator = endOfCentralDirectory - 20;
    const zip64End = zip.readUInt32LE(locator) === 0x07064b50 ? Number(zip.readBigUInt64LE(locator + 8)) : null;
    if (zip64End !== null) {
        expect(zip.readUInt32LE(zip64End)).toBe(0x06064b50);
        const recordSize = Number(zip.readBigUInt64LE(zip64End + 4));
        expect(zip64End + 12 + recordSize).toBe(locator);
    }
    const entryCount = zip64End === null ? zip.readUInt16LE(endOfCentralDirectory + 10) : Number(zip.readBigUInt64LE(zip64End + 32));
    let central = zip64End === null ? zip.readUInt32LE(endOfCentralDirectory + 16) : Number(zip.readBigUInt64LE(zip64End + 48));
    for (let index = 0; index < entryCount; index += 1) {
        expect(zip.readUInt32LE(central)).toBe(0x02014b50);
        const nameLength = zip.readUInt16LE(central + 28);
        const extraLength = zip.readUInt16LE(central + 30);
        const commentLength = zip.readUInt16LE(central + 32);
        const name = zip.toString('utf8', central + 46, central + 46 + nameLength);
        const local = zip.readUInt32LE(central + 42);
        expect(zip.readUInt32LE(local)).toBe(0x04034b50);
        const compressedSize = zip.readUInt32LE(central + 20);
        const dataStart = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
        const dataEnd = dataStart + compressedSize;
        entries.set(name, {
            localFlags: zip.readUInt16LE(local + 6),
            centralFlags: zip.readUInt16LE(central + 8),
            crc: zip.readUInt32LE(central + 16),
            compressedSize,
            size: zip.readUInt32LE(central + 24),
            compressed: zip.subarray(dataStart, dataEnd),
            dataEnd,
        });
        central += 46 + nameLength + extraLength + commentLength;
    }
    return entries;
}

function documentEntry(zip: Buffer) {
    const entry = readZipEntries(zip).get('word/document.xml');
    if (!entry) {
        throw new Error('word/document.xml is missing from the central directory');
    }
    return entry;
}

async function collectDocumentXml(pages: Parameters<typeof createDocxFromTextChunks>[0]) {
    return inflateRawSync(documentEntry(await collectDocxBytes(pages)).compressed).toString('utf8');
}

/** Each table cell's paragraphs, in document order, as the text of their runs. */
function tableCells(xml: string) {
    return [...xml.matchAll(/<w:tc>(.*?)<\/w:tc>/gsu)].map(([, cell]) =>
        [...cell!.matchAll(/<w:p>(.*?)<\/w:p>/gsu)].map(([, paragraph]) =>
            [...paragraph!.matchAll(/<w:t xml:space="preserve">([^<]*)<\/w:t>/gu)].map(([, text]) => text).join(''),
        ),
    );
}

/** The text of each run in document order, and whether it is marked right to left. */
function textRuns(xml: string) {
    return [...xml.matchAll(/<w:r>(<w:rPr><w:rtl\/><\/w:rPr>)?<w:t xml:space="preserve">([^<]*)<\/w:t><\/w:r>/gu)].map(([, rtl, text]) => [
        text,
        rtl === undefined ? 'ltr' : 'rtl',
    ]);
}

let desktopScanDir = '';
let desktopScanPath = '';

beforeAll(async () => {
    desktopScanDir = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'docx-catalog-'));
    desktopScanPath = join(desktopScanDir, 'scan.pdf');
    // Text extraction checks the source file stays unchanged while it reads.
    await writeFile(desktopScanPath, '%PDF-1.7\n');
});

afterAll(async () => {
    await rm(desktopScanDir, { recursive: true, force: true });
});

/** The pages DOCX export reads from a platform's text catalog. */
async function readCatalogPages(resolveWindow: NonNullable<typeof engine.resolveWindow>): Promise<AsyncIterable<TDocxTextPage>> {
    engine.resolveWindow = resolveWindow;
    const pages = await prepareDocumentTextCatalogTextPages(requireDocumentRef('/documents/scan.pdf'), 'revision-token', 1);
    expect(pages).not.toBeNull();
    return pages!;
}

/**
 * A one-page OCR layer as DOCX export reads it on each platform: the browser
 * catalog reads the layer in the renderer; desktop reads it in the main
 * process and sends the window through IPC, which clones it.
 */
const LAYOUT_PATHS: Record<string, (lines: IPdfOcrLayerLine[]) => Promise<AsyncIterable<TDocxTextPage>>> = {
    browser: (lines) => {
        engine.lines = lines;
        return readCatalogPages((path, revision, firstPage, lastPage, pageCount = lastPage) =>
            readBrowserDocumentTextWindow(requireDocumentRef(path), revision, { firstPage, lastPage, pageCount }),
        );
    },
    desktop: (lines) => {
        engine.lines = lines;
        return readCatalogPages(async (path, revision, firstPage, lastPage, pageCount) =>
            structuredClone(await readDocumentTextWindow(path, desktopScanPath, revision, { firstPage, lastPage, pageCount })),
        );
    },
};

describe('createDocxFromTextChunks', () => {
    it('computes the standard IEEE 802.3 CRC-32 check value', () => {
        expect(crc32(encodeUtf8('123456789'))).toBe(0xcbf43926);
    });

    it('gives every central directory entry the general-purpose flags of its local header', async () => {
        const entries = readZipEntries(await collectDocxBytes(['preface', 'appendix']));

        expect([...entries.keys()]).toEqual([
            '[Content_Types].xml',
            '_rels/.rels',
            'word/document.xml',
            'word/_rels/document.xml.rels',
            'word/styles.xml',
        ]);
        // The streamed document entry sets the data-descriptor bit locally.
        expect(entries.get('word/document.xml')?.localFlags).toBe(0x0008);
        for (const [name, entry] of entries) {
            expect(entry.centralFlags, name).toBe(entry.localFlags);
        }
    });

    it('records sizes and CRC of a document that streams in several compressed chunks', async () => {
        const lines = Array.from({ length: 6000 }, (_, index) => `Recognized line ${index} of the scanned page`);
        const zip = await collectDocxBytes([lines.join('\n')]);
        const entry = documentEntry(zip);
        const xml = inflateRawSync(entry.compressed);

        expect(entry.size).toBeGreaterThan(DOCX_STREAM_CHUNK_BYTES);
        expect(entry.compressedSize).toBeLessThan(entry.size);
        expect(xml.byteLength).toBe(entry.size);
        expect(zlibCrc32(xml)).toBe(entry.crc);
        expect(xml.toString('utf8')).toContain('Recognized line 5999 of the scanned page</w:t>');
        const descriptor = zip.subarray(entry.dataEnd, entry.dataEnd + 16);
        expect(descriptor.readUInt32LE(8)).toBe(entry.compressedSize);
        expect(descriptor.readUInt32LE(12)).toBe(entry.size);
    });

    it('keeps paragraph direction local to mixed text and leaves numeric paragraphs neutral', async () => {
        const xml = await collectDocumentXml(['אבג 123\nLatin 456\n123']);
        expect(xml).toContain('<w:p><w:pPr><w:bidi/></w:pPr>');
        expect(xml).toContain('<w:p><w:r><w:t xml:space="preserve">Latin 456');
        expect(xml).toContain('<w:p><w:r><w:t xml:space="preserve">123');
    });

    it('leaves out characters XML cannot carry, which OCR text and PDF fonts can produce', async () => {
        const xml = await collectDocumentXml(['form\u000Cfeed bell\u0007 lone\uD800 \uFFFE\uFFFF & <kept> \u{1F600}']);

        expect(xml).toContain('<w:t xml:space="preserve">formfeed bell lone  &amp; &lt;kept&gt; \u{1F600}</w:t>');
        expect(
            [...xml].filter((character) => {
                const code = character.codePointAt(0)!;
                return (code < 0x20 && ![0x9, 0xa, 0xd].includes(code)) || code === 0xfffe || code === 0xffff;
            }),
        ).toEqual([]);
    });

    it('sets a page an OCR layer reads in two columns side by side, a cell per column', async () => {
        const xml = await collectDocumentXml([
            'preface',
            {
                text: 'Title\nleft one\nright one',
                layout: {
                    regions: [
                        { columns: [['Title']], direction: 'ltr' },
                        { columns: [['left one', 'left two'], ['right one']], direction: 'ltr' },
                    ],
                },
            },
            'appendix',
        ]);
        // The body in order: paragraph text, page breaks, and table cells.
        const body = [...xml.matchAll(/<w:t xml:space="preserve">([^<]*)<\/w:t>|<w:br w:type="page"\/>|<w:tc>|<\/w:tbl>/gu)].map(
            ([match, text]) =>
                text ??
                {
                    '<w:br w:type="page"/>': 'page break',
                    '<w:tc>': 'cell',
                    '</w:tbl>': 'end of columns',
                }[match],
        );
        expect(body).toEqual([
            'preface',
            'page break',
            'Title',
            'cell',
            'left one',
            'left two',
            'cell',
            'right one',
            'end of columns',
            'page break',
            'appendix',
        ]);
        // The columns have no borders.
        expect(xml).toContain('<w:tblBorders><w:top w:val="nil"/>');
    });

    it("keeps a right-to-left region's reading order and shows its first column on the right", async () => {
        const xml = await collectDocumentXml([
            {
                text: 'ימין\nשמאל',
                layout: { regions: [{ columns: [['ימין'], ['שמאל']], direction: 'rtl' }] },
            },
        ]);
        expect(xml).toContain('<w:tblPr><w:bidiVisual/>');
        expect(tableCells(xml)).toEqual([['ימין'], ['שמאל']]);
    });

    it.each(Object.entries(LAYOUT_PATHS))(
        'sets a two-column Hebrew OCR page read on the %s path once, right column first',
        async (_, deliver) => {
            const xml = await collectDocumentXml(await deliver(RTL_TWO_COLUMN_PAGE));

            // The title is a right-to-left paragraph before the columns.
            expect(
                xml.indexOf(
                    `<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">${RTL_TWO_COLUMN_PARAGRAPHS.title}</w:t>`,
                ),
            ).toBeGreaterThan(-1);
            expect(xml.indexOf(RTL_TWO_COLUMN_PARAGRAPHS.title)).toBeLessThan(xml.indexOf('<w:tbl>'));
            // One bidi table whose first cell, shown on the right, is the right column.
            expect(xml.match(/<w:tbl>/gu)).toHaveLength(1);
            expect(xml).toContain('<w:tblPr><w:bidiVisual/>');
            expect(tableCells(xml)).toEqual([RTL_TWO_COLUMN_PARAGRAPHS.right, RTL_TWO_COLUMN_PARAGRAPHS.left]);
            // The Latin code in a right-to-left paragraph is its own left-to-right run.
            expect(xml).toContain(
                '<w:p><w:pPr><w:bidi/></w:pPr>' +
                    '<w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">שורה ראשונה של הפסקה הפסקה ממשיכה (</w:t></w:r>' +
                    '<w:r><w:t xml:space="preserve">ABC-123</w:t></w:r>' +
                    '<w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">) כאן וגומרת</w:t></w:r></w:p>',
            );
            expect(xml).not.toMatch(/<w:rtl\/><\/w:rPr><w:t xml:space="preserve">[^<]*ABC/u);
        },
    );

    it('reads Syriac prose past a short Latin OCR artefact while leaving a Latin citation LTR', () => {
        expect(resolveDocxParagraphDirection('Zi ܩܬܘܠܝܘܐ ܐܝܘܐܠܠܢܝܣ. ܘܐܬܟܠܫܘ')).toBe(true);
        expect(resolveDocxParagraphDirection('In ܩܬܘܠܝܘܐ the Latin reference follows')).toBe(false);
    });

    it('keeps the review grid and the exported text in the same RTL reading order, including spanned cells', async () => {
        const page = {
            pageNumber: requirePageNumber(1),
            source: 'evb-ocr',
            text: 'Title\nימין\nשמאל\nJoined\nA\nB',
            contentDigest: 'grid',
            layout: {
                regions: [
                    { kind: 'heading', direction: 'ltr', columns: [['Title']] },
                    { direction: 'rtl', columns: [['ימין'], ['שמאל']] },
                    {
                        kind: 'table',
                        direction: 'ltr',
                        columns: [['fallback']],
                        table: {
                            rows: 2,
                            cols: 2,
                            cells: [
                                { row: 0, col: 0, colSpan: 2, paragraphs: ['Joined'] },
                                { row: 1, col: 0, paragraphs: ['A'] },
                                { row: 1, col: 1, paragraphs: ['B'] },
                            ],
                        },
                    },
                ],
            },
        } as const;
        const { regions, paragraphs } = createReviewLayout(page);
        expect(regions.map((region) => [region.direction, region.groups.map((group) => group.paragraphs.map((p) => p.id))])).toEqual([
            ['ltr', [[0]]],
            ['rtl', [[1], [2]]],
            ['ltr', [[3], [4], [5]]],
        ]);
        expect(regions[2]!.groups[0]!.cell?.colSpan).toBe(2);
        regions[1]!.groups[1]!.paragraphs[0]!.text = 'מתוקן';
        regions[2]!.groups[2]!.paragraphs[0]!.text = 'C';
        expect(reviewLines(page, paragraphs)).toBe('Title\nימין\nמתוקן\nJoined\nA\nC');
        const xml = await collectDocumentXml([reviewedPage(page, paragraphs)]);
        expect(tableCells(xml)).toEqual([['ימין'], ['מתוקן'], ['Joined'], ['A'], ['C']]);
        expect(xml).toContain('<w:gridSpan w:val="2"');
        expect(xml).not.toContain('fallback');
    });

    it('uses a single reading column for a page without layout metadata', () => {
        const page = { pageNumber: requirePageNumber(1), source: 'pdf-native', text: 'First\n\nSecond', contentDigest: 'plain' } as const;
        const { regions } = createReviewLayout(page);
        expect(regions).toHaveLength(1);
        expect(regions[0]!.groups).toHaveLength(1);
        expect(regions[0]!.groups[0]!.paragraphs.map((p) => p.text)).toEqual(['First', 'Second']);
    });

    it('keeps edits in place and respects a direction override without joining disjoint pages', async () => {
        const source = {
            pageNumber: requirePageNumber(1),
            source: 'pdf-native' as const,
            text: 'A misred word',
            contentDigest: 'one',
            layout: { regions: [{ direction: 'ltr' as const, columns: [['A misred word']] }] },
        };
        const { paragraphs } = createReviewLayout(source);
        paragraphs[0]!.text = 'A corrected word';
        paragraphs[0]!.direction = 'rtl';
        const xml = await collectDocumentXml([reviewedPage(source, paragraphs)]);
        expect(xml).toContain('<w:bidi/>');
        expect(xml).toContain('A corrected word');
        expect(ocrCorrection(source, paragraphs)).toEqual({ pageIndex: 0, words: [{ index: 1, before: 'misred', after: 'corrected' }] });
        expect(reviewLines({ ...source, text: 'A misred\nword' }, paragraphs)).toBe('A corrected\nword');
        paragraphs[0]!.text = 'A  corrected word';
        expect(ocrCorrection(source, paragraphs)).toBeUndefined();
        paragraphs[0]!.text = 'A new corrected word';
        expect(ocrCorrection(source, paragraphs)).toBeUndefined();
        const separate = await collectDocumentXml([
            source,
            { pageNumber: 3, text: 'continues', layout: { regions: [{ direction: 'ltr', columns: [['continues']] }] } },
        ]);
        expect(separate).toContain('<w:br w:type="page"/>');
        expect(joinTextLines('First hy-\nphenated line\nwraps.\n\nSection II')).toBe('First hyphenated line wraps.\n\nSection II');
    });

    it('keeps original line order and breaks when copying structurally edited OCR lines', () => {
        const arabic = {
            pageNumber: requirePageNumber(1),
            source: 'evb-ocr' as const,
            text: 'السلام عليكم\nاللغة العربية جميلة',
            contentDigest: 'rtl-lines',
            layout: {
                regions: [{ direction: 'rtl' as const, columns: [['السلام عليكم', 'اللغة العربية جميلة']] }],
            },
        };
        const { paragraphs } = createReviewLayout(arabic);
        paragraphs[0]!.text = 'السلام عليكم اختبار';
        expect(ocrCorrection(arabic, paragraphs)).toBeUndefined();
        expect(reviewLines(arabic, paragraphs)).toBe('السلام عليكم اختبار\nاللغة العربية جميلة');

        // Even when page.layout orders blocks differently from page.text, editing one paragraph
        // patches only that span in page.text without swapping lines or inserting blank lines.
        const reorderedLayout = {
            ...arabic,
            layout: {
                regions: [{ direction: 'rtl' as const, columns: [['اللغة العربية جميلة', 'السلام عليكم']] }],
            },
        };
        const reordered = createReviewLayout(reorderedLayout);
        reordered.paragraphs[1]!.text = 'السلام عليكم اختبار';
        expect(reviewLines(reorderedLayout, reordered.paragraphs)).toBe('السلام عليكم اختبار\nاللغة العربية جميلة');

        // Inserting a word at a line-break boundary preserves the single line break.
        const wrapped = {
            pageNumber: requirePageNumber(1),
            source: 'evb-ocr' as const,
            text: 'A misred\nword\nNext line',
            contentDigest: 'wrapped',
            layout: {
                regions: [{ direction: 'ltr' as const, columns: [['A misred word', 'Next line']] }],
            },
        };
        const wrappedDraft = createReviewLayout(wrapped);
        wrappedDraft.paragraphs[0]!.text = 'A misred extra word';
        expect(reviewLines(wrapped, wrappedDraft.paragraphs)).toBe('A misred extra\nword\nNext line');

        // Whitespace-only edits (indentation or removed line breaks) are preserved directly.
        const indentedDraft = createReviewLayout({
            ...wrapped,
            text: 'A B',
            layout: { regions: [{ direction: 'ltr' as const, columns: [['A B']] }] },
        });
        indentedDraft.paragraphs[0]!.text = ' A B';
        expect(reviewLines({ ...wrapped, text: 'A B' }, indentedDraft.paragraphs)).toBe(' A B');

        const joinedDraft = createReviewLayout({
            ...wrapped,
            text: 'A\nB',
            layout: { regions: [{ direction: 'ltr' as const, columns: [['A\nB']] }] },
        });
        joinedDraft.paragraphs[0]!.text = 'A B';
        expect(reviewLines({ ...wrapped, text: 'A\nB' }, joinedDraft.paragraphs)).toBe('A B');
    });

    it('keeps Latin witness labels on the right of Syriac prose and English headings LTR', async () => {
        const body = ['L', 'P', 'V', 'NV'].map((label) => label + ' ܟܕ ܕܝܢ ܟܬܒܐ ܣܓܝ̈ܐܐ ܐܟܬܒ ܗܘܐ.');
        const xml = await collectDocumentXml([
            {
                text: body.join('\n'),
                layout: {
                    regions: [
                        { direction: 'ltr', columns: [['MEETING OF EPHREM AND BASIL 51']] },
                        { direction: 'rtl', columns: [body] },
                    ],
                },
            },
        ]);
        expect(xml.match(/<w:bidi\/>/gu)).toHaveLength(4);
        for (const label of ['L', 'P', 'V', 'NV']) {
            expect(xml).toContain(`<w:pPr><w:bidi/></w:pPr><w:r><w:t xml:space="preserve">${label}</w:t></w:r>`);
        }
    });

    it('splits runs where text changes strong direction, in either paragraph direction', async () => {
        const xml = await collectDocumentXml(['מספר (ABC-123) ושם John Smith 2024 סוף\nSee ספר בראשית 3 here']);
        expect(textRuns(xml)).toEqual([
            ['מספר (', 'rtl'],
            ['ABC-123', 'ltr'],
            [') ושם ', 'rtl'],
            ['John Smith 2024', 'ltr'],
            [' סוף', 'rtl'],
            ['See ', 'ltr'],
            ['ספר בראשית 3', 'rtl'],
            [' here', 'ltr'],
        ]);
    });

    it('keeps combining marks with their letter and a bracket pair with the span inside it', async () => {
        const xml = await collectDocumentXml(['מספר ABC (123) כאן\nSee שָׁמַרְתָּ here\nSee שָׁמַרְתָּ (עוד) here']);
        expect(textRuns(xml)).toEqual([
            ['מספר ', 'rtl'],
            ['ABC (123)', 'ltr'],
            [' כאן', 'rtl'],
            ['See ', 'ltr'],
            ['שָׁמַרְתָּ', 'rtl'],
            [' here', 'ltr'],
            ['See ', 'ltr'],
            ['שָׁמַרְתָּ (עוד)', 'rtl'],
            [' here', 'ltr'],
        ]);
    });

    it('sets a bracket pair around an opposite-direction span in the paragraph direction, as Unicode bidi rule N0 resolves it', async () => {
        // A pair whose only strong text opposes the paragraph takes the
        // paragraph direction when the strong text before it does (N0 c.2),
        // so both brackets stay in the paragraph's runs; a pair the span
        // itself opens takes the span's direction (N0 c.1). An unpaired
        // bracket between the directions takes the paragraph's (N1, N2).
        const xml = await collectDocumentXml(['foo (שלום) bar\nשלום (foo) עולם\nfoo (שלום\nfoo [שלום (עוד)] bar']);
        expect(textRuns(xml)).toEqual([
            ['foo (', 'ltr'],
            ['שלום', 'rtl'],
            [') bar', 'ltr'],
            ['שלום (', 'rtl'],
            ['foo', 'ltr'],
            [') עולם', 'rtl'],
            ['foo (', 'ltr'],
            ['שלום', 'rtl'],
            ['foo [', 'ltr'],
            ['שלום (עוד)', 'rtl'],
            ['] bar', 'ltr'],
        ]);
    });

    it.each([
        ['a combining accent', 'a', 'e\u0301', 1],
        ['a surrogate pair', 'a', '\u{1D400}', 1],
    ])('starts the next bounded run with the whole letter when %s straddles the run limit', async (_, filler, letter, unitsBeforeLimit) => {
        // The letter's first units fit in the first run; its marks or low surrogate fall past the limit.
        const prefix = filler.repeat(DOCX_MAX_TEXT_RUN_CHARACTERS - unitsBeforeLimit);
        const suffix = filler.repeat(3);
        const line = `${prefix}${letter}${suffix}`;
        const runs = textRuns(await collectDocumentXml([line]));

        expect(runs.map(([text]) => text)).toEqual([prefix, `${letter}${suffix}`]);
        expect(runs.every(([text]) => text!.length <= DOCX_MAX_TEXT_RUN_CHARACTERS)).toBe(true);
    });

    it('stops between bounded output chunks when its signal is canceled', async () => {
        const controller = new AbortController();
        const stream = createDocxFromTextChunks(['text'], false, controller.signal);

        await expect(stream.next()).resolves.toMatchObject({ done: false });
        controller.abort(new DOMException('DOCX export was canceled.', 'AbortError'));

        await expect(stream.next()).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('emits word/styles.xml, styled headings/notes/captions, real bordered tables with spans, running-header suppression, and cross-page paragraph joining', async () => {
        const zip = await collectDocxBytes([
            {
                text: 'Running Head 1\nChapter One\nThis paragraph begins on the first page and splits a hyphen-',
                layout: {
                    regions: [
                        { kind: 'header', columns: [['Running Head 1']], direction: 'ltr' },
                        { kind: 'heading', headingLevel: 1, columns: [['Chapter One']], direction: 'ltr' },
                        { kind: 'prose', columns: [['This paragraph begins on the first page and splits a hyphen-']], direction: 'ltr' },
                    ],
                },
            },
            {
                text: 'Running Head 2\nated word across the page turn.\n1. Apparatus note.\nTable',
                layout: {
                    regions: [
                        { kind: 'header', columns: [['Running Head 2']], direction: 'ltr' },
                        { kind: 'footer', columns: [['2']], direction: 'ltr' },
                        { kind: 'prose', columns: [['ated word across the page turn.']], direction: 'ltr' },
                        {
                            kind: 'table',
                            direction: 'rtl',
                            columns: [['فعل\tمعنى', 'كتب\twrite']],
                            table: {
                                rows: 2,
                                cols: 3,
                                cells: [
                                    { row: 0, col: 0, colSpan: 2, paragraphs: ['فعل'] },
                                    { row: 0, col: 2, rowSpan: 2, paragraphs: ['معنى'] },
                                    { row: 1, col: 0, paragraphs: ['كتب'] },
                                    { row: 1, col: 1, paragraphs: ['يكتب'] },
                                ],
                            },
                        },
                        { kind: 'note', columns: [['1. Apparatus note.']], direction: 'ltr' },
                        { kind: 'caption', columns: [['Fig. 1. Manuscript plate']], direction: 'ltr' },
                    ],
                },
            },
        ]);
        const entries = readZipEntries(zip);
        expect(entries.has('word/styles.xml')).toBe(true);
        const xml = inflateRawSync(entries.get('word/document.xml')!.compressed).toString('utf8');

        // Heading1, NoteText, and Caption styles applied.
        expect(xml).toContain('<w:pStyle w:val="Heading1"/>');
        expect(xml).toContain('<w:pStyle w:val="NoteText"/>');
        expect(xml).toContain('<w:pStyle w:val="Caption"/>');
        // Running header suppressed on page 2 and standalone folio suppressed.
        expect(xml).not.toContain('Running Head 2');
        expect(xml).not.toContain('<w:t xml:space="preserve">2</w:t>');
        // Cross-page hyphenated paragraph joined seamlessly without a mid-sentence page break.
        expect(xml).toContain('This paragraph begins on the first page and splits a hyphenated word across the page turn.');
        expect(xml).not.toContain('<w:br w:type="page"/>');
        // Real bordered RTL table with gridSpan and vMerge.
        expect(xml).toContain('<w:tblBorders><w:top w:val="single"');
        expect(xml).toContain('<w:bidiVisual/>');
        expect(xml).toContain('<w:gridSpan w:val="2"/>');
        expect(xml).toContain('<w:vMerge w:val="restart"/>');
        expect(xml).toContain('<w:vMerge/>');
    });
});
