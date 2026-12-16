import type { IDocumentTextPageLayout, IDocumentTextRegion, IDocumentTextTable } from '@contracts/documentTextCatalog';
import { LTR_STRONG_CHARACTER_RE, RTL_STRONG_CHARACTER_RE, strongTextDirection } from '@ocr-core/readOcrLayerLayout';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';

function throwIfAborted(signal?: AbortSignal) {
    signal?.throwIfAborted();
}

/** A page of text: its lines, or how its OCR layout sets them in regions and columns. */
export type TDocxTextPage =
    | string
    | {
          readonly text: string;
          readonly layout?: IDocumentTextPageLayout;
          readonly pageNumber?: number;
          readonly directions?: ReadonlyMap<readonly string[], ReadonlyMap<number, boolean>>;
      };

/** Text pages are kept separate so callers do not need to merge a catalog first. */
export type TDocxTextPageSource = Iterable<TDocxTextPage> | AsyncIterable<TDocxTextPage>;

/** Keep renderer-to-main writes small enough for a predictable memory ceiling. */
export const DOCX_STREAM_CHUNK_BYTES = 64 * 1024;

/** A single XML text run is bounded even when one OCR line is unexpectedly huge. */
export const DOCX_MAX_TEXT_RUN_CHARACTERS = 64 * 1024;

export type TDocxParagraphDirection = boolean | ((text: string) => boolean);

/** Resolve each paragraph independently so one RTL paragraph does not relabel a mixed document. */
export function resolveDocxParagraphDirection(text: string, fallbackRtl = false) {
    // Short Latin sigla at the start of a Semitic paragraph are inline labels.
    // Count letters, not marks or digits. Keep ordinary prose and citations
    // in their initial direction when the evidence is mixed.
    const direction = strongTextDirection(text);
    if (direction === 'ltr' && /^\s*\p{Script=Latin}{1,3}\s+\p{Script=Syriac}/u.test(text)) {
        const syriac = text.match(/(?=\p{L})\p{Script=Syriac}/gu)?.length ?? 0;
        if (syriac >= 12 && syriac > 3 * (text.match(/\p{Script=Latin}/gu)?.length ?? 0)) {
            return true;
        }
    }
    if (direction === 'ltr' && RTL_STRONG_CHARACTER_RE.test(text) && /^\s*\p{Lu}{1,4}[.)\]:]?\s+/u.test(text)) {
        let balance = 0;
        for (const letter of text) {
            if (RTL_STRONG_CHARACTER_RE.test(letter)) {
                balance++;
            } else if (LTR_STRONG_CHARACTER_RE.test(letter)) {
                balance--;
            }
        }
        return balance > 0;
    }
    return direction === null ? fallbackRtl && /\p{L}/u.test(text) : direction === 'rtl';
}

const ZIP32_MAX_VALUE = 0xffffffff;
// A count or offset at or past these is written as ZIP64, which desktop's
// folder export never needs and ordinary archives never reach.
const ZIP_MAX_ENTRY_COUNT = 0xffff;
const ZIP_MAX_FILE_NAME_BYTES = 0xffff;

const CRC_TABLE = (() => {
    const table = new Uint32Array(256);
    for (let index = 0; index < table.length; index += 1) {
        let value = index;
        for (let bit = 0; bit < 8; bit += 1) {
            value = (value & 1) === 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
        }
        table[index] = value >>> 0;
    }
    return table;
})();

export function encodeUtf8(value: string) {
    return new TextEncoder().encode(value);
}

function updateCrc32(crc: number, data: Uint8Array) {
    let next = crc;
    for (let index = 0; index < data.byteLength; index += 1) {
        next = (CRC_TABLE[(next ^ (data[index] ?? 0)) & 0xff] ?? 0) ^ (next >>> 8);
    }
    return next;
}

export function crc32(data: Uint8Array) {
    return (updateCrc32(0xffffffff, data) ^ 0xffffffff) >>> 0;
}

function assertZip32Value(value: number, label: string) {
    if (!Number.isSafeInteger(value) || value < 0 || value > ZIP32_MAX_VALUE) {
        throw new RangeError(`DOCX ZIP ${label} exceeds the ZIP32 safety limit`);
    }
}

const ZIP_METHOD_STORED = 0;
/** Raw DEFLATE (RFC 1951), the output of CompressionStream('deflate-raw'). */
const ZIP_METHOD_DEFLATE = 8;

/** General-purpose flag bit 3: CRC and sizes follow the entry data in a data descriptor. */
const ZIP_DATA_DESCRIPTOR_FLAG = 0x08;

/**
 * How an entry is stored. Its sizes default to the uncompressed size, which is
 * right for STORED entries; a DEFLATE entry passes its compressed size too.
 */
interface IZipEntryLayout {
    readonly method?: number;
    readonly compressedSize?: number;
    readonly usesDataDescriptor?: boolean;
}

export function makeLocalHeader(fileName: Uint8Array, crc: number, size: number, layout: IZipEntryLayout = {}) {
    if (fileName.byteLength > ZIP_MAX_FILE_NAME_BYTES) {
        throw new RangeError('DOCX ZIP file name exceeds the ZIP safety limit');
    }
    const compressedSize = layout.compressedSize ?? size;
    assertZip32Value(crc, 'CRC');
    assertZip32Value(compressedSize, 'entry size');
    assertZip32Value(size, 'entry size');
    const header = new Uint8Array(30 + fileName.byteLength);
    const view = new DataView(header.buffer);
    view.setUint32(0, 0x04034b50, true);
    view.setUint16(4, 20, true);
    view.setUint16(6, layout.usesDataDescriptor ? ZIP_DATA_DESCRIPTOR_FLAG : 0, true);
    view.setUint16(8, layout.method ?? ZIP_METHOD_STORED, true);
    view.setUint16(10, 0, true);
    view.setUint16(12, 0, true);
    view.setUint32(14, crc, true);
    view.setUint32(18, compressedSize, true);
    view.setUint32(22, size, true);
    view.setUint16(26, fileName.byteLength, true);
    view.setUint16(28, 0, true);
    header.set(fileName, 30);
    return header;
}

function makeDataDescriptor(crc: number, compressedSize: number, size: number) {
    assertZip32Value(crc, 'CRC');
    assertZip32Value(compressedSize, 'entry size');
    assertZip32Value(size, 'entry size');
    const descriptor = new Uint8Array(16);
    const view = new DataView(descriptor.buffer);
    view.setUint32(0, 0x08074b50, true);
    view.setUint32(4, crc, true);
    view.setUint32(8, compressedSize, true);
    view.setUint32(12, size, true);
    return descriptor;
}

/** The central record carries the method and general-purpose flags of the entry's local header. */
export function makeCentralHeader(fileName: Uint8Array, crc: number, size: number, offset: number, layout: IZipEntryLayout = {}) {
    if (fileName.byteLength > ZIP_MAX_FILE_NAME_BYTES) {
        throw new RangeError('DOCX ZIP file name exceeds the ZIP safety limit');
    }
    const compressedSize = layout.compressedSize ?? size;
    assertZip32Value(crc, 'CRC');
    assertZip32Value(compressedSize, 'entry size');
    assertZip32Value(size, 'entry size');
    if (!Number.isSafeInteger(offset) || offset < 0) {
        throw new RangeError('DOCX ZIP entry offset is invalid');
    }
    const zip64 = offset >= ZIP32_MAX_VALUE;
    const extraLength = zip64 ? 12 : 0;
    const header = new Uint8Array(46 + fileName.byteLength + extraLength);
    const view = new DataView(header.buffer);
    view.setUint32(0, 0x02014b50, true);
    view.setUint16(4, zip64 ? 45 : 20, true);
    view.setUint16(6, zip64 ? 45 : 20, true);
    view.setUint16(8, layout.usesDataDescriptor ? ZIP_DATA_DESCRIPTOR_FLAG : 0, true);
    view.setUint16(10, layout.method ?? ZIP_METHOD_STORED, true);
    view.setUint16(12, 0, true);
    view.setUint16(14, 0, true);
    view.setUint32(16, crc, true);
    view.setUint32(20, compressedSize, true);
    view.setUint32(24, size, true);
    view.setUint16(28, fileName.byteLength, true);
    view.setUint16(30, extraLength, true);
    view.setUint16(32, 0, true);
    view.setUint16(34, 0, true);
    view.setUint16(36, 0, true);
    view.setUint32(38, 0, true);
    view.setUint32(42, Math.min(offset, ZIP32_MAX_VALUE), true);
    header.set(fileName, 46);
    if (zip64) {
        // The ZIP64 extended information field carries the offset.
        const extra = 46 + fileName.byteLength;
        view.setUint16(extra, 0x0001, true);
        view.setUint16(extra + 2, 8, true);
        view.setBigUint64(extra + 4, BigInt(offset), true);
    }
    return header;
}

export function makeEndOfCentralDirectory(entryCount: number, centralSize: number, centralOffset: number) {
    if (![entryCount, centralSize, centralOffset].every((value) => Number.isSafeInteger(value) && value >= 0)) {
        throw new RangeError('DOCX ZIP central directory is invalid');
    }
    const zip64 = entryCount >= ZIP_MAX_ENTRY_COUNT || centralSize >= ZIP32_MAX_VALUE || centralOffset >= ZIP32_MAX_VALUE;
    const footer = new Uint8Array(zip64 ? 98 : 22);
    const view = new DataView(footer.buffer);
    let end = 0;
    if (zip64) {
        // The ZIP64 end of central directory record, then its locator.
        view.setUint32(0, 0x06064b50, true);
        view.setBigUint64(4, 44n, true);
        view.setUint16(12, 45, true);
        view.setUint16(14, 45, true);
        view.setBigUint64(24, BigInt(entryCount), true);
        view.setBigUint64(32, BigInt(entryCount), true);
        view.setBigUint64(40, BigInt(centralSize), true);
        view.setBigUint64(48, BigInt(centralOffset), true);
        view.setUint32(56, 0x07064b50, true);
        view.setBigUint64(64, BigInt(centralOffset + centralSize), true);
        view.setUint32(72, 1, true);
        end = 76;
    }
    view.setUint32(end, 0x06054b50, true);
    view.setUint16(end + 8, Math.min(entryCount, ZIP_MAX_ENTRY_COUNT), true);
    view.setUint16(end + 10, Math.min(entryCount, ZIP_MAX_ENTRY_COUNT), true);
    view.setUint32(end + 12, Math.min(centralSize, ZIP32_MAX_VALUE), true);
    view.setUint32(end + 16, Math.min(centralOffset, ZIP32_MAX_VALUE), true);
    return footer;
}

// Characters XML 1.0 cannot carry at all, escaped or not: control
// characters, unpaired surrogates and U+FFFE/U+FFFF. Word refuses the file.
const XML_FORBIDDEN_CHARACTERS = /[^\t\n\r\u0020-\uD7FF\uE000-\uFFFD\u{10000}-\u{10FFFF}]/gu;

export function escapeXml(text: string) {
    return text
        .replace(XML_FORBIDDEN_CHARACTERS, '')
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&apos;');
}

function* iterateLines(text: string): Generator<string> {
    let start = 0;
    for (let index = 0; index < text.length; index += 1) {
        if (text.charCodeAt(index) !== 0x0a) {
            continue;
        }
        const end = text.charCodeAt(index - 1) === 0x0d ? index - 1 : index;
        yield text.slice(start, end);
        start = index + 1;
    }
    yield text.slice(start);
}

const RTL_STRONG_GLOBAL_RE = new RegExp(RTL_STRONG_CHARACTER_RE.source, 'gu');
const LTR_STRONG_GLOBAL_RE = new RegExp(LTR_STRONG_CHARACTER_RE.source, 'gu');
// A span set against its paragraph's direction runs through these: its own
// letters and the digits after them (Unicode bidi rules W7 and N1), each with
// the combining marks on it (W1).
const RTL_SPAN_CHARACTER_GLOBAL_RE = new RegExp(`(?:${RTL_STRONG_CHARACTER_RE.source}|\\p{Nd})\\p{M}*`, 'gu');
const LTR_SPAN_CHARACTER_GLOBAL_RE = new RegExp(`(?:${LTR_STRONG_CHARACTER_RE.source}|\\p{Nd})\\p{M}*`, 'gu');
const OPENING_BRACKETS = '([{';
const CLOSING_BRACKETS = ')]}';

function indexIn(pattern: RegExp, text: string) {
    pattern.lastIndex = 0;
    return pattern.exec(text)?.index ?? text.length;
}

/**
 * Where a span of `text` that ends at `length` ends once the brackets it opens
 * close, if they close before `limit`: a bracket pair takes the direction of
 * the span inside it (Unicode bidi rule N0), so both brackets go in one run.
 */
function closeOpenedBrackets(text: string, length: number, limit: number) {
    const expected: string[] = [];
    // How many brackets the span leaves open, once the scan passes its end.
    let open = 0;
    let end = length;
    for (let index = 0; index < limit; index += 1) {
        if (index === length) {
            open = expected.length;
        }
        if (index >= length && open === 0) {
            break;
        }
        const character = text[index]!;
        const opening = OPENING_BRACKETS.indexOf(character);
        if (opening !== -1) {
            expected.push(CLOSING_BRACKETS[opening]!);
        } else if (character === expected.at(-1)) {
            expected.pop();
            if (expected.length < open) {
                open = expected.length;
                end = index + 1;
            }
        }
    }
    return end;
}

const COMBINING_MARK_RE = /^\p{M}/u;

function isLowSurrogate(code: number) {
    return code >= 0xdc00 && code <= 0xdfff;
}

function isHighSurrogate(code: number) {
    return code >= 0xd800 && code <= 0xdbff;
}

/**
 * The last place at or before `end`, and after `start`, where a run can end
 * without splitting a surrogate pair or parting combining marks from their
 * letter (Unicode bidi rule W1 gives a mark its letter's direction), or `end`
 * itself when one letter's marks fill the whole run.
 */
function characterBoundaryBefore(text: string, start: number, end: number) {
    let boundary = end;
    for (;;) {
        if (isLowSurrogate(text.charCodeAt(boundary)) && isHighSurrogate(text.charCodeAt(boundary - 1))) {
            boundary -= 1;
        } else if (!COMBINING_MARK_RE.test(text.slice(boundary, boundary + 2))) {
            break;
        } else {
            boundary -= 1;
        }
        if (boundary <= start) {
            return end;
        }
    }
    return boundary;
}

/**
 * Where the run of `text` from `start` ends, and whether it reads right to
 * left. Runs split where the text changes strong direction, so a Latin code
 * such as `(ABC-123)` in a right-to-left paragraph is not marked right to
 * left; the neutral characters at the edges of such a span stay with the
 * paragraph unless a bracket the span opens closes after it. Direction is
 * read within the longest run, so a huge line is scanned once.
 */
function takeTextRun(text: string, start: number, paragraphRtl: boolean) {
    const window = text.slice(start, start + DOCX_MAX_TEXT_RUN_CHARACTERS);
    let length = indexIn(paragraphRtl ? LTR_STRONG_GLOBAL_RE : RTL_STRONG_GLOBAL_RE, window);
    const opposed = length === 0 && window.length > 0;
    if (opposed) {
        // The span ends with its last letter or digit before the paragraph's own direction resumes.
        const resumes = indexIn(paragraphRtl ? RTL_STRONG_GLOBAL_RE : LTR_STRONG_GLOBAL_RE, window);
        const span = paragraphRtl ? LTR_SPAN_CHARACTER_GLOBAL_RE : RTL_SPAN_CHARACTER_GLOBAL_RE;
        span.lastIndex = 0;
        for (let match = span.exec(window); match !== null && match.index < resumes; match = span.exec(window)) {
            length = span.lastIndex;
        }
        length = closeOpenedBrackets(window, length, resumes);
    }
    let end = start + length;
    if (end < text.length && length === window.length) {
        end = characterBoundaryBefore(text, start, end);
    }
    return {
        end: end > start ? end : Math.min(start + 1, text.length),
        rtl: opposed !== paragraphRtl,
    };
}

export type TDocxParagraphStyle = 'Heading1' | 'Heading2' | 'Heading3' | 'NoteText' | 'Caption' | 'AsideText';

function paragraphPrefix(isRtl: boolean, style?: TDocxParagraphStyle) {
    if (!style && !isRtl) {
        return '<w:p>';
    }
    const styleXml = style ? `<w:pStyle w:val="${style}"/>` : '';
    const bidiXml = isRtl ? '<w:bidi/>' : '';
    return `<w:p><w:pPr>${styleXml}${bidiXml}</w:pPr>`;
}

function runPrefix(isRtl: boolean) {
    return isRtl ? '<w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">' : '<w:r><w:t xml:space="preserve">';
}

function paragraphSuffix() {
    return '</w:r></w:p>';
}

export const DOCUMENT_XML_PREFIX =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' +
    '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>';
const DOCUMENT_PAGE_BREAK = '<w:p><w:r><w:br w:type="page"/></w:r></w:p>';
const DOCUMENT_SECTION_PROPERTIES =
    '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/>' +
    '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>' +
    '</w:sectPr>';
// Columns sit in a borderless table that spans the text width, a gutter of
// a quarter inch (360 twips) after each but the last.
const COLUMN_GUTTER_TWIPS = 360;
// Letter width less one-inch margins.
const TEXT_WIDTH_TWIPS = 9360;
const FULL_WIDTH_PERCENT_FIFTIETHS = 5000;
const MAX_RUNNING_HEADER_MEMORY = 64;
const FOLIO_RE = /^\s*(?:[-–—]\s*)?(?:\d{1,5}|[ivxlcdmIVXLCDM]{1,8})(?:\s*[-–—])?\s*$/u;
const SENTENCE_END_RE = /[.!?؟。:»”"')\]…]\s*$/u;

function columnsTableStart(columns: number, rtl: boolean) {
    const borders = ['top', 'left', 'bottom', 'right', 'insideH', 'insideV'].map((edge) => `<w:${edge} w:val="nil"/>`).join('');
    return (
        '<w:tbl><w:tblPr>' +
        (rtl ? '<w:bidiVisual/>' : '') +
        `<w:tblW w:w="${FULL_WIDTH_PERCENT_FIFTIETHS}" w:type="pct"/><w:tblLayout w:type="fixed"/>` +
        `<w:tblBorders>${borders}</w:tblBorders>` +
        `<w:tblCellMar><w:left w:w="0" w:type="dxa"/><w:right w:w="${COLUMN_GUTTER_TWIPS}" w:type="dxa"/></w:tblCellMar>` +
        '</w:tblPr><w:tblGrid>' +
        `<w:gridCol w:w="${Math.floor(TEXT_WIDTH_TWIPS / columns)}"/>`.repeat(columns) +
        '</w:tblGrid><w:tr>'
    );
}

function structuredTableStart(columns: number, rtl: boolean) {
    const borders = ['top', 'left', 'bottom', 'right', 'insideH', 'insideV']
        .map((edge) => `<w:${edge} w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>`)
        .join('');
    return (
        '<w:tbl><w:tblPr>' +
        (rtl ? '<w:bidiVisual/>' : '') +
        `<w:tblW w:w="${FULL_WIDTH_PERCENT_FIFTIETHS}" w:type="pct"/><w:tblLayout w:type="fixed"/>` +
        `<w:tblBorders>${borders}</w:tblBorders>` +
        '<w:tblCellMar><w:top w:w="60" w:type="dxa"/><w:bottom w:w="60" w:type="dxa"/>' +
        '<w:left w:w="100" w:type="dxa"/><w:right w:w="100" w:type="dxa"/></w:tblCellMar>' +
        '</w:tblPr><w:tblGrid>' +
        `<w:gridCol w:w="${Math.floor(TEXT_WIDTH_TWIPS / columns)}"/>`.repeat(columns) +
        '</w:tblGrid>'
    );
}

function normalizeRunningHeaderKey(text: string) {
    return text.replace(/\d+/gu, '').replace(/\s+/gu, ' ').trim().toLowerCase();
}

function headingStyleFor(level?: 1 | 2 | 3): TDocxParagraphStyle {
    if (level === 1) {
        return 'Heading1';
    }
    if (level === 3) {
        return 'Heading3';
    }
    return 'Heading2';
}

function styleForRegion(region: IDocumentTextRegion): TDocxParagraphStyle | undefined {
    switch (region.kind) {
        case 'heading':
            return headingStyleFor(region.headingLevel);
        case 'note':
            return 'NoteText';
        case 'caption':
            return 'Caption';
        case 'aside':
        case 'header':
        case 'footer':
            return 'AsideText';
        default:
            return undefined;
    }
}

function isPlainProseRegion(region: IDocumentTextRegion) {
    return (region.kind === undefined || region.kind === 'prose') && region.columns.length === 1;
}

function looksOpenParagraph(text: string) {
    const trimmed = text.trim();
    if (trimmed.length === 0) {
        return false;
    }
    if (/\p{L}-$/u.test(trimmed)) {
        return true;
    }
    return trimmed.length >= 20 && !SENTENCE_END_RE.test(trimmed);
}

function joinCrossPageParagraphs(previous: string, next: string) {
    const left = previous.trimEnd();
    const right = next.trimStart();
    if (/\p{L}-$/u.test(left) && /^\p{Ll}/u.test(right)) {
        return left.slice(0, -1) + right;
    }
    return `${left} ${right}`;
}

/** What the document body holds, in order: markup, or a paragraph of text. */
export type TDocxBodyPart =
    | {
          readonly kind: 'markup';
          readonly xml: string;
      }
    | {
          readonly kind: 'paragraph';
          readonly text: string;
          readonly rtl: boolean;
          readonly style?: TDocxParagraphStyle;
      };

/**
 * Lays pages out as the document body. Plain text pages stay separated by page
 * breaks; OCR-layout pages style headings, notes, captions and structured
 * `<w:tbl>` tables, deduplicate repeated running headers/folios, set multi-column
 * runs side by side, and join paragraphs broken mid-sentence across page turns.
 */
export class DocxBodyWriter {
    private hasContent = false;
    private previousPage: number | undefined;
    private directions: ReadonlyMap<readonly string[], ReadonlyMap<number, boolean>> | undefined;

    private endsWithTable = false;

    private pendingTail: { text: string; rtl: boolean } | null = null;

    private readonly seenRunningHeaders = new Set<string>();

    private readonly direction: TDocxParagraphDirection;

    constructor(direction: TDocxParagraphDirection) {
        this.direction = direction;
    }

    private isRtl(text: string) {
        return typeof this.direction === 'function' ? this.direction(text) : resolveDocxParagraphDirection(text, this.direction);
    }

    private *paragraphs(
        texts: Iterable<string>,
        style?: TDocxParagraphStyle,
        overrides?: ReadonlyMap<number, boolean>,
    ): Generator<TDocxBodyPart> {
        let index = 0;
        for (const text of texts) {
            yield {
                kind: 'paragraph',
                text,
                rtl: overrides?.get(index++) ?? this.isRtl(text),
                ...(style === undefined ? {} : { style }),
            };
            this.endsWithTable = false;
        }
    }

    private shouldSuppressRunningRegion(region: IDocumentTextRegion): boolean {
        if (region.kind !== 'header' && region.kind !== 'footer') {
            return false;
        }
        const texts = region.columns
            .flat()
            .map((text) => text.trim())
            .filter(Boolean);
        if (texts.length === 0) {
            return true;
        }
        if (texts.every((text) => FOLIO_RE.test(text))) {
            return true;
        }
        const key = normalizeRunningHeaderKey(texts.join(' '));
        if (key.length === 0) {
            return true;
        }
        if (this.seenRunningHeaders.has(key)) {
            return true;
        }
        if (this.seenRunningHeaders.size < MAX_RUNNING_HEADER_MEMORY) {
            this.seenRunningHeaders.add(key);
        }
        return false;
    }

    private *emitStructuredTable(table: IDocumentTextTable, rtl: boolean): Generator<TDocxBodyPart> {
        const { rows, cols, cells } = table;
        type TSlot =
            | { kind: 'start'; cell: IDocumentTextTable['cells'][number]; colSpan: number; rowSpan: number }
            | { kind: 'vcont'; colSpan: number }
            | { kind: 'covered' };
        const grid: Array<Array<TSlot | null>> = Array.from({ length: rows }, () => Array.from({ length: cols }, () => null));
        const sortedCells = [...cells].sort((a, b) => a.row - b.row || a.col - b.col);
        for (const cell of sortedCells) {
            if (cell.row < 0 || cell.row >= rows || cell.col < 0 || cell.col >= cols) {
                continue;
            }
            if (grid[cell.row]![cell.col] !== null) {
                continue;
            }
            const maxColSpan = Math.min(cell.colSpan ?? 1, cols - cell.col);
            const maxRowSpan = Math.min(cell.rowSpan ?? 1, rows - cell.row);
            let colSpan = 1;
            while (colSpan < maxColSpan && grid[cell.row]![cell.col + colSpan] === null) {
                colSpan += 1;
            }
            let rowSpan = 1;
            while (rowSpan < maxRowSpan) {
                let clear = true;
                for (let dc = 0; dc < colSpan; dc += 1) {
                    if (grid[cell.row + rowSpan]![cell.col + dc] !== null) {
                        clear = false;
                        break;
                    }
                }
                if (!clear) {
                    break;
                }
                rowSpan += 1;
            }
            grid[cell.row]![cell.col] = { kind: 'start', cell, colSpan, rowSpan };
            for (let dc = 1; dc < colSpan; dc += 1) {
                grid[cell.row]![cell.col + dc] = { kind: 'covered' };
            }
            for (let dr = 1; dr < rowSpan; dr += 1) {
                grid[cell.row + dr]![cell.col] = { kind: 'vcont', colSpan };
                for (let dc = 1; dc < colSpan; dc += 1) {
                    grid[cell.row + dr]![cell.col + dc] = { kind: 'covered' };
                }
            }
        }

        const unitWidth = Math.floor(FULL_WIDTH_PERCENT_FIFTIETHS / cols);
        yield { kind: 'markup', xml: structuredTableStart(cols, rtl) };
        for (let r = 0; r < rows; r += 1) {
            yield { kind: 'markup', xml: '<w:tr>' };
            for (let c = 0; c < cols; c += 1) {
                const slot = grid[r]![c];
                if (slot?.kind === 'covered') {
                    continue;
                }
                if (slot?.kind === 'start') {
                    const width = unitWidth * slot.colSpan;
                    const gridSpanXml = slot.colSpan > 1 ? `<w:gridSpan w:val="${slot.colSpan}"/>` : '';
                    const vMergeXml = slot.rowSpan > 1 ? '<w:vMerge w:val="restart"/>' : '';
                    yield {
                        kind: 'markup',
                        xml: `<w:tc><w:tcPr><w:tcW w:w="${width}" w:type="pct"/>${gridSpanXml}${vMergeXml}</w:tcPr>`,
                    };
                    const texts = slot.cell.paragraphs.length > 0 ? slot.cell.paragraphs : [''];
                    yield* this.paragraphs(texts, undefined, this.directions?.get(texts));
                    yield { kind: 'markup', xml: '</w:tc>' };
                } else if (slot?.kind === 'vcont') {
                    const width = unitWidth * slot.colSpan;
                    const gridSpanXml = slot.colSpan > 1 ? `<w:gridSpan w:val="${slot.colSpan}"/>` : '';
                    yield {
                        kind: 'markup',
                        xml: `<w:tc><w:tcPr><w:tcW w:w="${width}" w:type="pct"/>${gridSpanXml}<w:vMerge/></w:tcPr><w:p/></w:tc>`,
                    };
                } else {
                    yield {
                        kind: 'markup',
                        xml: `<w:tc><w:tcPr><w:tcW w:w="${unitWidth}" w:type="pct"/></w:tcPr><w:p/></w:tc>`,
                    };
                }
            }
            yield { kind: 'markup', xml: '</w:tr>' };
        }
        yield { kind: 'markup', xml: '</w:tbl>' };
        this.endsWithTable = true;
    }

    private *flushPendingTail(): Generator<TDocxBodyPart> {
        const pending = this.pendingTail;
        if (!pending) {
            return;
        }
        this.pendingTail = null;
        yield {
            kind: 'paragraph',
            text: pending.text,
            rtl: pending.rtl,
        };
        this.endsWithTable = false;
    }

    *page(page: TDocxTextPage): Generator<TDocxBodyPart> {
        const number = typeof page === 'string' ? undefined : page.pageNumber;
        if (number !== undefined && this.previousPage !== undefined && number !== this.previousPage + 1) {
            yield* this.flushPendingTail();
        }
        this.previousPage = number;
        this.directions = typeof page === 'string' ? undefined : page.directions;
        const text = typeof page === 'string' ? page : page.text;
        const rawRegions = typeof page === 'string' || !page.layout || page.layout.regions.length === 0 ? null : page.layout.regions;
        if (!rawRegions) {
            yield* this.flushPendingTail();
            if (this.hasContent) {
                yield { kind: 'markup', xml: DOCUMENT_PAGE_BREAK };
            }
            this.hasContent = true;
            yield* this.paragraphs(iterateLines(text));
            return;
        }

        const regions = rawRegions.filter((region) => !this.shouldSuppressRunningRegion(region));
        if (regions.length === 0) {
            return;
        }

        // Check whether the previous layout page ended mid-sentence and this page continues it.
        let mergedLead = false;
        const firstRegion = regions[0]!;
        const firstParagraph = isPlainProseRegion(firstRegion) ? firstRegion.columns[0]?.[0] : undefined;
        if (
            this.pendingTail !== null &&
            firstParagraph !== undefined &&
            !this.directions?.get(firstRegion.columns[0]!)?.has(0) &&
            (/\p{L}-$/u.test(this.pendingTail.text.trimEnd()) || /^\p{Ll}/u.test(firstParagraph.trimStart()))
        ) {
            const joined = joinCrossPageParagraphs(this.pendingTail.text, firstParagraph);
            this.pendingTail = null;
            mergedLead = true;
            // If this joined paragraph is ALSO the only paragraph on the page and stays open,
            // keep it pending for the following page.
            const isSoleParagraphOnPage = regions.length === 1 && firstRegion.columns[0]!.length === 1;
            if (isSoleParagraphOnPage && looksOpenParagraph(joined)) {
                this.pendingTail = { text: joined, rtl: this.isRtl(joined) };
                return;
            }
            yield {
                kind: 'paragraph',
                text: joined,
                rtl: this.isRtl(joined),
            };
            this.endsWithTable = false;
        } else {
            yield* this.flushPendingTail();
            if (this.hasContent) {
                yield { kind: 'markup', xml: DOCUMENT_PAGE_BREAK };
            }
        }
        this.hasContent = true;

        for (let regionIndex = 0; regionIndex < regions.length; regionIndex += 1) {
            const region = regions[regionIndex]!;
            const isLastRegion = regionIndex === regions.length - 1;
            if (region.kind === 'table' && region.table !== undefined) {
                yield* this.emitStructuredTable(region.table, region.direction === 'rtl');
                continue;
            }
            if (region.columns.length === 1) {
                const style = styleForRegion(region);
                const column = region.columns[0]!;
                const startIndex = mergedLead && regionIndex === 0 ? 1 : 0;
                const overrides = this.directions?.get(column);
                const holdTail =
                    !overrides?.has(column.length - 1) &&
                    isLastRegion &&
                    isPlainProseRegion(region) &&
                    column.length > startIndex &&
                    looksOpenParagraph(column[column.length - 1]!);
                const endIndex = holdTail ? column.length - 1 : column.length;
                for (let index = startIndex; index < endIndex; index += 1) {
                    const paragraphText = column[index]!;
                    yield {
                        kind: 'paragraph',
                        text: paragraphText,
                        rtl: overrides?.get(index) ?? this.isRtl(paragraphText),
                        ...(style === undefined ? {} : { style }),
                    };
                    this.endsWithTable = false;
                }
                if (holdTail) {
                    const tailText = column[column.length - 1]!;
                    this.pendingTail = { text: tailText, rtl: this.isRtl(tailText) };
                }
                continue;
            }
            // Columns come in reading order; a bidi table shows the first cell
            // of a right-to-left region on the right.
            yield {
                kind: 'markup',
                xml: columnsTableStart(region.columns.length, region.direction === 'rtl'),
            };
            const cellWidth = Math.floor(FULL_WIDTH_PERCENT_FIFTIETHS / region.columns.length);
            for (const column of region.columns) {
                yield {
                    kind: 'markup',
                    xml: `<w:tc><w:tcPr><w:tcW w:w="${cellWidth}" w:type="pct"/></w:tcPr>`,
                };
                // A cell holds at least one paragraph.
                yield* this.paragraphs(column.length > 0 ? column : [''], undefined, this.directions?.get(column));
                yield {
                    kind: 'markup',
                    xml: '</w:tc>',
                };
            }
            yield {
                kind: 'markup',
                xml: '</w:tr></w:tbl>',
            };
            this.endsWithTable = true;
        }
    }

    /** Flushes any buffered cross-page paragraph before closing the document body. */
    *finish(): Generator<TDocxBodyPart> {
        yield* this.flushPendingTail();
    }

    /** The body ends with a paragraph, as Word requires after a table. */
    end() {
        let tailXml = '';
        if (this.pendingTail !== null) {
            const pending = this.pendingTail;
            this.pendingTail = null;
            tailXml = `${paragraphPrefix(pending.rtl)}${runPrefix(pending.rtl)}${escapeXml(pending.text)}</w:t></w:r></w:p>`;
            this.endsWithTable = false;
        }
        return `${tailXml}${this.endsWithTable ? '<w:p/>' : ''}${DOCUMENT_SECTION_PROPERTIES}</w:body></w:document>`;
    }
}

const CONTENT_TYPES_XML =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' +
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
    '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
    '<Default Extension="xml" ContentType="application/xml"/>' +
    '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>' +
    '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>' +
    '</Types>';
const RELS_XML =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' +
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>' +
    '</Relationships>';
const DOCUMENT_RELS_XML =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' +
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>' +
    '</Relationships>';
const STYLES_XML =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' +
    '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">' +
    '<w:style w:type="paragraph" w:default="1" w:styleId="Normal">' +
    '<w:name w:val="Normal"/>' +
    '<w:pPr><w:spacing w:after="120" w:line="276" w:lineRule="auto"/></w:pPr>' +
    '<w:rPr><w:sz w:val="22"/><w:szCs w:val="22"/></w:rPr>' +
    '</w:style>' +
    '<w:style w:type="paragraph" w:styleId="Heading1">' +
    '<w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/>' +
    '<w:pPr><w:keepNext/><w:spacing w:before="240" w:after="120"/><w:outlineLvl w:val="0"/></w:pPr>' +
    '<w:rPr><w:b/><w:bCs/><w:sz w:val="32"/><w:szCs w:val="32"/></w:rPr>' +
    '</w:style>' +
    '<w:style w:type="paragraph" w:styleId="Heading2">' +
    '<w:name w:val="heading 2"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/>' +
    '<w:pPr><w:keepNext/><w:spacing w:before="200" w:after="80"/><w:outlineLvl w:val="1"/></w:pPr>' +
    '<w:rPr><w:b/><w:bCs/><w:sz w:val="26"/><w:szCs w:val="26"/></w:rPr>' +
    '</w:style>' +
    '<w:style w:type="paragraph" w:styleId="Heading3">' +
    '<w:name w:val="heading 3"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/>' +
    '<w:pPr><w:keepNext/><w:spacing w:before="160" w:after="60"/><w:outlineLvl w:val="2"/></w:pPr>' +
    '<w:rPr><w:b/><w:bCs/><w:sz w:val="23"/><w:szCs w:val="23"/></w:rPr>' +
    '</w:style>' +
    '<w:style w:type="paragraph" w:styleId="NoteText">' +
    '<w:name w:val="Footnote Text"/><w:basedOn w:val="Normal"/>' +
    '<w:pPr><w:spacing w:after="60" w:line="240" w:lineRule="auto"/><w:ind w:left="360"/></w:pPr>' +
    '<w:rPr><w:sz w:val="19"/><w:szCs w:val="19"/></w:rPr>' +
    '</w:style>' +
    '<w:style w:type="paragraph" w:styleId="Caption">' +
    '<w:name w:val="caption"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/>' +
    '<w:pPr><w:spacing w:after="120"/></w:pPr>' +
    '<w:rPr><w:i/><w:iCs/><w:sz w:val="19"/><w:szCs w:val="19"/></w:rPr>' +
    '</w:style>' +
    '<w:style w:type="paragraph" w:styleId="AsideText">' +
    '<w:name w:val="Aside Text"/><w:basedOn w:val="Normal"/>' +
    '<w:pPr><w:spacing w:after="80"/><w:ind w:left="480"/></w:pPr>' +
    '<w:rPr><w:sz w:val="19"/><w:szCs w:val="19"/></w:rPr>' +
    '</w:style>' +
    '</w:styles>';

interface ICentralDirectoryEntry extends IZipEntryLayout {
    name: Uint8Array;
    crc: number;
    size: number;
    offset: number;
}

interface IStreamingEntry {
    name: string;
    data?: Uint8Array;
}

function concatBytes(parts: readonly Uint8Array[], byteLength: number) {
    const output = new Uint8Array(byteLength);
    let offset = 0;
    for (const part of parts) {
        output.set(part, offset);
        offset += part.byteLength;
    }
    return output;
}

/**
 * Raw DEFLATE as bytes go in: the platform compressor's output is collected
 * while it is produced, so the document is never held whole.
 */
function createDeflateEncoder() {
    const compressor = new CompressionStream('deflate-raw');
    const writer = compressor.writable.getWriter();
    const reader = compressor.readable.getReader();
    const compressed: Uint8Array[] = [];
    const reading = (async () => {
        let result = await reader.read();
        while (!result.done) {
            compressed.push(result.value);
            result = await reader.read();
        }
    })();
    // finish() still awaits and rethrows a read failure; this only stops it being reported as unhandled.
    reading.catch(() => undefined);
    return {
        write: (bytes: Uint8Array<ArrayBuffer>) => writer.write(bytes),
        async finish() {
            await writer.close();
            await reading;
        },
        async abort(reason: unknown) {
            await writer.abort(reason).catch(() => undefined);
        },
        takeCompressed: () => compressed.splice(0),
    };
}

/**
 * Stream a DOCX ZIP. The document entry is DEFLATE-compressed as it streams and
 * uses a data descriptor, because its CRC and sizes are known only after the last page.
 */
export async function* createDocxFromTextChunks(
    pages: TDocxTextPageSource,
    direction: TDocxParagraphDirection = false,
    signal?: AbortSignal,
): AsyncGenerator<Uint8Array> {
    throwIfAborted(signal);
    const centralDirectory: ICentralDirectoryEntry[] = [];
    let archiveOffset = 0;
    let pendingChunks: Uint8Array[] = [];
    let pendingByteLength = 0;

    const flushPending = () => {
        if (pendingByteLength === 0) {
            return null;
        }
        if (pendingChunks.length === 1) {
            const chunk = pendingChunks[0];
            pendingChunks = [];
            pendingByteLength = 0;
            return chunk ?? null;
        }
        const chunk = concatBytes(pendingChunks, pendingByteLength);
        pendingChunks = [];
        pendingByteLength = 0;
        return chunk;
    };

    const flushPendingToBrowser = async function* (): AsyncGenerator<Uint8Array> {
        const chunk = flushPending();
        if (!chunk) {
            return;
        }
        yield chunk;
        await yieldToBrowser();
        throwIfAborted(signal);
    };

    const emit = async function* (bytes: Uint8Array): AsyncGenerator<Uint8Array> {
        let offset = 0;
        while (offset < bytes.byteLength) {
            throwIfAborted(signal);
            const remainingCapacity = DOCX_STREAM_CHUNK_BYTES - pendingByteLength;
            const chunkLength = Math.min(remainingCapacity, bytes.byteLength - offset);
            const chunk = bytes.subarray(offset, offset + chunkLength);
            pendingChunks.push(chunk);
            pendingByteLength += chunkLength;
            offset += chunkLength;
            archiveOffset += chunkLength;
            assertZip32Value(archiveOffset, 'archive size');
            if (pendingByteLength === DOCX_STREAM_CHUNK_BYTES) {
                yield* flushPendingToBrowser();
            }
        }
    };

    const emitKnownEntry = async function* (entry: IStreamingEntry): AsyncGenerator<Uint8Array> {
        throwIfAborted(signal);
        const data = entry.data ?? new Uint8Array();
        const name = encodeUtf8(entry.name);
        const entryOffset = archiveOffset;
        const crc = crc32(data);
        const header = makeLocalHeader(name, crc, data.byteLength);
        yield* emit(header);
        yield* emit(data);
        centralDirectory.push({
            name,
            crc,
            size: data.byteLength,
            offset: entryOffset,
            usesDataDescriptor: false,
        });
    };

    throwIfAborted(signal);
    yield* emitKnownEntry({
        name: '[Content_Types].xml',
        data: encodeUtf8(CONTENT_TYPES_XML),
    });
    throwIfAborted(signal);
    yield* emitKnownEntry({
        name: '_rels/.rels',
        data: encodeUtf8(RELS_XML),
    });

    const documentName = encodeUtf8('word/document.xml');
    const documentOffset = archiveOffset;
    throwIfAborted(signal);
    yield* emit(
        makeLocalHeader(documentName, 0, 0, {
            method: ZIP_METHOD_DEFLATE,
            usesDataDescriptor: true,
        }),
    );

    const deflate = createDeflateEncoder();
    let documentCrc = 0xffffffff;
    let documentSize = 0;
    let documentCompressedSize = 0;
    // Uncompressed bytes wait here until a transport chunk's worth is ready to deflate.
    let uncompressedParts: Uint8Array[] = [];
    let uncompressedByteLength = 0;
    const emitCompressed = async function* (): AsyncGenerator<Uint8Array> {
        for (const compressed of deflate.takeCompressed()) {
            documentCompressedSize += compressed.byteLength;
            assertZip32Value(documentCompressedSize, 'document.xml compressed size');
            yield* emit(compressed);
        }
    };
    const deflatePending = async function* (): AsyncGenerator<Uint8Array> {
        if (uncompressedByteLength === 0) {
            return;
        }
        const input = concatBytes(uncompressedParts, uncompressedByteLength);
        uncompressedParts = [];
        uncompressedByteLength = 0;
        await deflate.write(input);
        yield* emitCompressed();
    };
    const emitDocumentBytes = async function* (bytes: Uint8Array): AsyncGenerator<Uint8Array> {
        throwIfAborted(signal);
        documentCrc = updateCrc32(documentCrc, bytes);
        documentSize += bytes.byteLength;
        assertZip32Value(documentSize, 'document.xml entry size');
        uncompressedParts.push(bytes);
        uncompressedByteLength += bytes.byteLength;
        if (uncompressedByteLength >= DOCX_STREAM_CHUNK_BYTES) {
            yield* deflatePending();
        }
    };
    const emitDocumentText = async function* (text: string): AsyncGenerator<Uint8Array> {
        throwIfAborted(signal);
        yield* emitDocumentBytes(encodeUtf8(text));
    };
    const emitParagraph = async function* (line: string, isRtl: boolean, style?: TDocxParagraphStyle): AsyncGenerator<Uint8Array> {
        throwIfAborted(signal);
        yield* emitDocumentText(paragraphPrefix(isRtl, style));
        if (line.length === 0) {
            yield* emitDocumentText(runPrefix(isRtl));
            yield* emitDocumentText(`</w:t>${paragraphSuffix()}`);
            return;
        }

        let start = 0;
        while (start < line.length) {
            throwIfAborted(signal);
            const { end, rtl } = takeTextRun(line, start, isRtl);
            yield* emitDocumentText(runPrefix(rtl));
            yield* emitDocumentText(escapeXml(line.slice(start, end)));
            yield* emitDocumentText('</w:t></w:r>');
            start = end;
        }
        yield* emitDocumentText('</w:p>');
    };

    // An abort, an error or an early return before finish() must release the compressor.
    let deflateFinished = false;
    try {
        throwIfAborted(signal);
        yield* emitDocumentText(DOCUMENT_XML_PREFIX);
        const body = new DocxBodyWriter(direction);
        for await (const page of pages) {
            throwIfAborted(signal);
            if (typeof page !== 'string' && (typeof page !== 'object' || page === null || typeof page.text !== 'string')) {
                throw new TypeError('DOCX text pages must yield text');
            }
            for (const part of body.page(page)) {
                throwIfAborted(signal);
                if (part.kind === 'markup') {
                    yield* emitDocumentText(part.xml);
                } else {
                    yield* emitParagraph(part.text, part.rtl, part.style);
                }
            }
        }
        for (const part of body.finish()) {
            throwIfAborted(signal);
            if (part.kind === 'markup') {
                yield* emitDocumentText(part.xml);
            } else {
                yield* emitParagraph(part.text, part.rtl, part.style);
            }
        }

        throwIfAborted(signal);
        yield* emitDocumentText(body.end());
        yield* deflatePending();
        await deflate.finish();
        deflateFinished = true;
    } finally {
        if (!deflateFinished) {
            await deflate.abort(signal?.reason);
        }
    }
    yield* emitCompressed();
    const finalDocumentCrc = (documentCrc ^ 0xffffffff) >>> 0;
    yield* emit(makeDataDescriptor(finalDocumentCrc, documentCompressedSize, documentSize));
    centralDirectory.push({
        name: documentName,
        crc: finalDocumentCrc,
        size: documentSize,
        offset: documentOffset,
        method: ZIP_METHOD_DEFLATE,
        compressedSize: documentCompressedSize,
        usesDataDescriptor: true,
    });

    yield* emitKnownEntry({
        name: 'word/_rels/document.xml.rels',
        data: encodeUtf8(DOCUMENT_RELS_XML),
    });
    yield* emitKnownEntry({
        name: 'word/styles.xml',
        data: encodeUtf8(STYLES_XML),
    });

    const centralOffset = archiveOffset;
    let centralSize = 0;
    for (const entry of centralDirectory) {
        throwIfAborted(signal);
        const header = makeCentralHeader(entry.name, entry.crc, entry.size, entry.offset, entry);
        centralSize += header.byteLength;
        assertZip32Value(centralSize, 'central directory size');
        yield* emit(header);
    }
    throwIfAborted(signal);
    yield* emit(makeEndOfCentralDirectory(centralDirectory.length, centralSize, centralOffset));
    yield* flushPendingToBrowser();
}
