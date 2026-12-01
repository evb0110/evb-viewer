import {crc32 as zlibCrc32, inflateRawSync} from 'node:zlib';
import {describe, expect, it} from 'vitest';
import {
    createDocxFromTextChunks,
    DOCUMENT_XML_PREFIX,
    DOCX_STREAM_CHUNK_BYTES,
    resolveDocxParagraphDirection,
    crc32,
    encodeUtf8,
    makeLocalHeader,
    makeCentralHeader,
    makeEndOfCentralDirectory,
} from '@app/utils/docxStreaming';
import {decodeDocumentTextCatalogWindow, type IDocumentTextPageLayout} from '@contracts/documentTextCatalog';
import {readOcrLayerLayout} from '@ocr-core/readOcrLayerLayout';
import {MIXED_COLUMN_PAGE, MIXED_COLUMN_PARAGRAPHS, RTL_TWO_COLUMN_PAGE, RTL_TWO_COLUMN_PARAGRAPHS} from '@tests/helpers/rtlOcrLayerLines';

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
    method: number;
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
            method: zip.readUInt16LE(central + 10),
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

/**
 * A page's layout as each platform hands it to the DOCX writer: the browser
 * reads it from the layer in the renderer, desktop reads it in the main
 * process and sends it through IPC, where the catalog decoder reads it back.
 */
const LAYOUT_PATHS: Record<string, (layout: IDocumentTextPageLayout) => IDocumentTextPageLayout> = {
    browser: (layout) => layout,
    'desktop IPC': (layout) => {
        const window = decodeDocumentTextCatalogWindow(
            JSON.parse(
                JSON.stringify({
                    documentRevision: 'drt1:docx-layout-test',
                    pageCount: 1,
                    firstPage: 1,
                    lastPage: 1,
                    pages: [{pageNumber: 1, text: 'page', source: 'evb-ocr', contentDigest: 'digest', layout}],
                    contentDigest: 'digest',
                }),
            ),
        );
        expect(window?.pages[0]?.layout).toEqual(layout);
        return window!.pages[0]!.layout!;
    },
};

describe('createDocxFromTextChunks', () => {
    it('gives every central directory entry the general-purpose flags of its local header', async () => {
        const entries = readZipEntries(await collectDocxBytes(['preface', 'appendix']));

        expect([...entries.keys()]).toEqual(['[Content_Types].xml', '_rels/.rels', 'word/document.xml', 'word/_rels/document.xml.rels']);
        // The streamed document entry sets the data-descriptor bit locally.
        expect(entries.get('word/document.xml')?.localFlags).toBe(0x0008);
        for (const [name, entry] of entries) {
            expect(entry.centralFlags, name).toBe(entry.localFlags);
        }
    });

    it('DEFLATEs the streamed document entry, which inflates to the exact XML', async () => {
        const zip = await collectDocxBytes(['preface', 'appendix']);
        const entry = documentEntry(zip);
        const xml = inflateRawSync(entry.compressed).toString('utf8');

        expect(entry.method).toBe(8);
        expect(xml).toBe(
            DOCUMENT_XML_PREFIX +
                '<w:p><w:r><w:t xml:space="preserve">preface</w:t></w:r></w:p>' +
                '<w:p><w:r><w:br w:type="page"/></w:r></w:p>' +
                '<w:p><w:r><w:t xml:space="preserve">appendix</w:t></w:r></w:p>' +
                '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/>' +
                '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>' +
                '</w:sectPr></w:body></w:document>',
        );
        expect(entry.size).toBe(Buffer.byteLength(xml));
        expect(entry.crc).toBe(zlibCrc32(Buffer.from(xml)));
        // The data descriptor follows the compressed bytes and repeats the CRC and sizes.
        const descriptor = zip.subarray(entry.dataEnd, entry.dataEnd + 16);
        expect(descriptor.readUInt32LE(0)).toBe(0x08074b50);
        expect(descriptor.readUInt32LE(4)).toBe(entry.crc);
        expect(descriptor.readUInt32LE(8)).toBe(entry.compressedSize);
        expect(descriptor.readUInt32LE(12)).toBe(entry.size);
    });

    it('records sizes and CRC of a document that streams in several compressed chunks', async () => {
        const lines = Array.from({length: 6000}, (_, index) => `Recognized line ${index} of the scanned page`);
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

    it('preserves a page break between streamed text pages', async () => {
        const xml = await collectDocumentXml(['cover page', 'inner title page']);

        expect(xml.match(/<w:br w:type="page"\/>/g)).toHaveLength(1);
        expect(xml.indexOf('cover page')).toBeLessThan(xml.indexOf('<w:br w:type="page"/>'));
        expect(xml.indexOf('<w:br w:type="page"/>')).toBeLessThan(xml.indexOf('inner title page'));
    });

    it('sets a page an OCR layer reads in two columns side by side, a cell per column', async () => {
        const xml = await collectDocumentXml([
            'preface',
            {
                text: 'Title\nleft one\nright one',
                layout: {
                    regions: [
                        {columns: [['Title']], direction: 'ltr'},
                        {columns: [['left one', 'left two'], ['right one']], direction: 'ltr'},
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
                layout: {regions: [{columns: [['ימין'], ['שמאל']], direction: 'rtl'}]},
            },
        ]);
        expect(xml).toContain('<w:tblPr><w:bidiVisual/>');
        expect(tableCells(xml)).toEqual([['ימין'], ['שמאל']]);
    });

    it('sets a left-to-right region of right-to-left paragraphs without a bidi table', async () => {
        const xml = await collectDocumentXml([
            {
                text: 'ראשון\nשני',
                layout: {regions: [{columns: [['ראשון'], ['שני']], direction: 'ltr'}]},
            },
        ]);
        expect(xml).not.toContain('<w:bidiVisual/>');
        expect(tableCells(xml)).toEqual([['ראשון'], ['שני']]);
        expect(xml).toContain('<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">ראשון</w:t>');
    });

    it.each(Object.entries(LAYOUT_PATHS))(
        'sets a two-column Hebrew OCR page read on the %s path once, right column first',
        async (_, deliver) => {
            const layout = deliver(readOcrLayerLayout(RTL_TWO_COLUMN_PAGE));
            const xml = await collectDocumentXml([{text: RTL_TWO_COLUMN_PAGE.map((line) => line.text).join('\n'), layout}]);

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

    it.each(Object.entries(LAYOUT_PATHS))('sets an English and Hebrew page read on the %s path left to right', async (_, deliver) => {
        const layout = deliver(readOcrLayerLayout(MIXED_COLUMN_PAGE));
        const xml = await collectDocumentXml([{text: MIXED_COLUMN_PAGE.map((line) => line.text).join('\n'), layout}]);

        expect(xml).not.toContain('<w:bidiVisual/>');
        expect(tableCells(xml)).toEqual([MIXED_COLUMN_PARAGRAPHS.english, MIXED_COLUMN_PARAGRAPHS.hebrew]);
        // Each paragraph keeps its own direction.
        expect(xml).toContain(`<w:p><w:r><w:t xml:space="preserve">${MIXED_COLUMN_PARAGRAPHS.english[0]}</w:t>`);
        expect(xml).toContain(
            `<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">${MIXED_COLUMN_PARAGRAPHS.hebrew[0]}</w:t>`,
        );
    });

    it('splits runs where text changes strong direction, in either paragraph direction', async () => {
        const xml = await collectDocumentXml(['מספר (ABC-123) ושם John Smith 2024 סוף\nSee ספר בראשית 3 here']);
        const runs = [...xml.matchAll(/<w:r>(<w:rPr><w:rtl\/><\/w:rPr>)?<w:t xml:space="preserve">([^<]*)<\/w:t><\/w:r>/gu)].map(
            ([, rtl, text]) => [text, rtl === undefined ? 'ltr' : 'rtl'],
        );
        expect(runs).toEqual([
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
        const runs = [...xml.matchAll(/<w:r>(<w:rPr><w:rtl\/><\/w:rPr>)?<w:t xml:space="preserve">([^<]*)<\/w:t><\/w:r>/gu)].map(
            ([, rtl, text]) => [text, rtl === undefined ? 'ltr' : 'rtl'],
        );
        expect(runs).toEqual([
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

    it('uses an RTL language hint only when text has no detected strong direction', () => {
        expect(resolveDocxParagraphDirection('123', true)).toBe(false);
        expect(resolveDocxParagraphDirection('漢字', true)).toBe(true);
        expect(resolveDocxParagraphDirection('Latin', true)).toBe(false);
    });

    it('coalesces generated bytes into bounded transport chunks', async () => {
        // Pseudo-random letters that DEFLATE cannot shrink much, so the compressed output fills whole chunks.
        let state = 0x9e3779b9;
        const letters = Array.from({length: DOCX_STREAM_CHUNK_BYTES * 2}, () => {
            state ^= state << 13;
            state ^= state >>> 17;
            state ^= state << 5;
            return String.fromCharCode(97 + ((state >>> 0) % 26));
        });
        const chunks: Uint8Array[] = [];
        for await (const chunk of createDocxFromTextChunks([letters.join('')])) {
            chunks.push(chunk);
        }

        expect(chunks.length).toBeLessThan(20);
        expect(chunks.every((chunk) => chunk.byteLength <= DOCX_STREAM_CHUNK_BYTES)).toBe(true);
        expect(chunks.some((chunk) => chunk.byteLength === DOCX_STREAM_CHUNK_BYTES)).toBe(true);
    });

    it('rejects before producing output when its signal is already canceled', async () => {
        const controller = new AbortController();
        controller.abort(new DOMException('DOCX export was canceled.', 'AbortError'));

        const stream = createDocxFromTextChunks(['text'], false, controller.signal);

        await expect(stream.next()).rejects.toMatchObject({name: 'AbortError'});
    });

    it('stops between bounded output chunks when its signal is canceled', async () => {
        const controller = new AbortController();
        const stream = createDocxFromTextChunks(['text'], false, controller.signal);

        await expect(stream.next()).resolves.toMatchObject({done: false});
        controller.abort(new DOMException('DOCX export was canceled.', 'AbortError'));

        await expect(stream.next()).rejects.toMatchObject({name: 'AbortError'});
    });
});

describe('stored image ZIP', () => {
    it('reads every entry and its bytes when the entry count needs ZIP64', () => {
        const count = 65_536;
        const locals: Uint8Array[] = [];
        const centralHeaders: Uint8Array[] = [];
        let offset = 0;
        for (let index = 0; index < count; index += 1) {
            const name = encodeUtf8(`page-${index}.txt`);
            const data = encodeUtf8(`page ${index}\n`);
            const crc = crc32(data);
            const local = makeLocalHeader(name, crc, data.byteLength);
            locals.push(local, data);
            centralHeaders.push(makeCentralHeader(name, crc, data.byteLength, offset));
            offset += local.byteLength + data.byteLength;
        }
        const centralSize = centralHeaders.reduce((size, header) => size + header.byteLength, 0);
        const zip = Buffer.concat([...locals, ...centralHeaders, makeEndOfCentralDirectory(count, centralSize, offset)]);
        const entries = readZipEntries(zip);

        expect(entries.size).toBe(count);
        for (let index = 0; index < count; index += 1) {
            const entry = entries.get(`page-${index}.txt`);
            expect(entry?.method).toBe(0);
            expect(entry?.compressed.toString('utf8')).toBe(`page ${index}\n`);
            expect(entry?.size).toBe(entry?.compressed.byteLength);
            expect(entry?.crc).toBe(zlibCrc32(entry!.compressed));
        }
    });
});
