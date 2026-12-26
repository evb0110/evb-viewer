import type { IPdfConformanceProfile, TPdfConformanceProfileBase, TPdfaLevel } from '@contracts/pdfConformance';

const PDFA_PART_PATTERN = /<pdfaid:part>\s*([^<\s]{1,256})\s*<\/pdfaid:part>/iu;
const PDFA_CONFORMANCE_PATTERN = /<pdfaid:conformance>\s*([^<\s]{1,256})\s*<\/pdfaid:conformance>/iu;
const PDF_ENCRYPT_PATTERN = /\/Encrypt\b/u;
export const PDF_ENCRYPT_SCAN_REGION_BYTES = 32 * 1024;
const pdfBinaryDecoder = new TextDecoder('latin1');

type TPdfStructuralConformanceFacts = Pick<
    TPdfConformanceProfileBase,
    'isSigned' | 'isEncrypted' | 'isTagged' | 'hasAcroForm' | 'hasXfa'
> & {
    pdfaLevel?: TPdfaLevel | null;
    hasAcroFormFields?: boolean | null;
    needsRendering?: boolean | null;
};
type TPdfConformanceMarkerEvidence = Pick<TPdfConformanceProfileBase, 'isEncrypted' | 'pdfaLevel'>;

export function detectPdfaLevelFromPdfText(text: string): TPdfaLevel | null {
    const partMatch = text.match(PDFA_PART_PATTERN);
    if (!partMatch?.[1]) {
        return null;
    }

    const conformanceMatch = text.match(PDFA_CONFORMANCE_PATTERN);
    const conformance = conformanceMatch?.[1]?.trim().toUpperCase() ?? '';
    return `PDF/A-${partMatch[1].trim()}${conformance}`;
}

export function hasPdfEncryptMarkersInPdfText(text: string) {
    return PDF_ENCRYPT_PATTERN.test(text);
}

export function containsPdfEncryptMarker(bytes: Uint8Array) {
    return hasPdfEncryptMarkersInPdfText(pdfBinaryDecoder.decode(bytes));
}

export function createDefaultPdfConformanceProfile(): IPdfConformanceProfile {
    return {
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        pdfaLevel: null,
        hasAcroForm: false,
        hasXfa: false,
        canIncrementalSave: true,
        saveRestrictions: [],
    };
}

/**
 * The conformance policy for a document whose structure pdf-page-ops read.
 * Structural facts are authoritative whenever the structural read succeeded:
 * trailer `/Encrypt`, catalog `/Metadata` XMP `pdfaLevel`, signing, tagging,
 * AcroForm, and XFA are taken directly from structure without raw marker
 * OR-ing.
 */
export function createPdfConformanceProfile(structuralFacts: TPdfStructuralConformanceFacts): IPdfConformanceProfile {
    const profileBase = {
        isSigned: structuralFacts.isSigned,
        isEncrypted: structuralFacts.isEncrypted,
        isTagged: structuralFacts.isTagged,
        pdfaLevel: structuralFacts.pdfaLevel ?? null,
        hasAcroForm: structuralFacts.hasAcroForm,
        hasXfa: structuralFacts.hasXfa,
        ...(structuralFacts.hasAcroFormFields === undefined ? {} : { hasAcroFormFields: structuralFacts.hasAcroFormFields }),
        ...(structuralFacts.needsRendering === undefined ? {} : { needsRendering: structuralFacts.needsRendering }),
        canIncrementalSave: !(structuralFacts.isEncrypted || structuralFacts.hasXfa),
    };

    return {
        ...profileBase,
        saveRestrictions: buildPdfSaveRestrictions(profileBase),
    };
}

export function buildPdfSaveRestrictions(profile: TPdfConformanceProfileBase) {
    const restrictions: string[] = [];

    if (profile.isSigned) {
        restrictions.push('signed_original_requires_save_as');
    }
    if (profile.isEncrypted) {
        restrictions.push('encrypted_document_requires_preservation');
    }
    if (profile.hasXfa) {
        restrictions.push('xfa_forms_are_not_supported_for_rewrite');
    }
    if (profile.isTagged) {
        restrictions.push('tagged_pdf_requires_structure_preservation');
    }
    if (profile.pdfaLevel) {
        restrictions.push(`pdfa_preservation_required:${profile.pdfaLevel}`);
    }
    if (!profile.canIncrementalSave) {
        restrictions.push('incremental_save_not_supported');
    }

    return restrictions;
}

export const PDF_LOSSLESS_OPTIMIZE_MIN_BYTES = 64 * 1024 * 1024;
export const PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES = 4 * 1024 * 1024;
export const PDF_CONFORMANCE_MARKER_SCAN_OVERLAP_BYTES = 4 * 1024;

export function getPdfOptimizeRefusalReason(profile: IPdfConformanceProfile, options?: { allowRemovePdfa?: boolean }): string | null {
    if (profile.isSigned) {
        return 'signed PDF';
    }
    if (profile.isEncrypted) {
        return 'encrypted PDF';
    }
    if (profile.pdfaLevel && options?.allowRemovePdfa !== true) {
        return `${profile.pdfaLevel} PDF`;
    }
    if (profile.hasXfa) {
        return 'XFA PDF';
    }
    return null;
}

export function getPdfLosslessOptimizationSkipReason(profile: IPdfConformanceProfile): string | null {
    return getPdfOptimizeRefusalReason(profile);
}

const MAX_PDFA_MARKER_TOKEN_BYTES = 256;
const PDFA_PART_OPEN_BYTES = new TextEncoder().encode('<pdfaid:part>');
const PDFA_PART_CLOSE_BYTES = new TextEncoder().encode('</pdfaid:part>');
const PDFA_CONFORMANCE_OPEN_BYTES = new TextEncoder().encode('<pdfaid:conformance>');
const PDFA_CONFORMANCE_CLOSE_BYTES = new TextEncoder().encode('</pdfaid:conformance>');
const MIN_ENCRYPT_MARKER_BYTES = 8; // "/Encrypt"
const MIN_PDFA_PART_TAG_BYTES = PDFA_PART_OPEN_BYTES.byteLength + 1 + PDFA_PART_CLOSE_BYTES.byteLength;

function isLatin1JsWhitespaceByte(byte: number): boolean {
    return byte === 0x20 || (byte >= 0x09 && byte <= 0x0d) || byte === 0xa0;
}

function isLatin1JsWordByte(byte: number): boolean {
    return (byte >= 0x30 && byte <= 0x39) || (byte >= 0x41 && byte <= 0x5a) || (byte >= 0x61 && byte <= 0x7a) || byte === 0x5f;
}

function asciiBytesEqualIgnoreCase(a: number, b: number): boolean {
    if (a === b) {
        return true;
    }
    const lowerA = a >= 0x41 && a <= 0x5a ? a | 0x20 : a;
    const lowerB = b >= 0x41 && b <= 0x5a ? b | 0x20 : b;
    return lowerA === lowerB;
}

function matchXmlTagAtOffset(
    data: Uint8Array,
    start: number,
    openBytes: Uint8Array,
    closeBytes: Uint8Array,
    uppercase: boolean,
): string | null {
    const len = data.byteLength;
    const openLen = openBytes.byteLength;
    if (start + openLen >= len) {
        return null;
    }
    for (let j = 8; j < openLen; j += 1) {
        if (!asciiBytesEqualIgnoreCase(data[start + j]!, openBytes[j]!)) {
            return null;
        }
    }
    let pos = start + openLen;
    while (pos < len && isLatin1JsWhitespaceByte(data[pos]!)) {
        pos += 1;
    }
    const tokenStart = pos;
    while (pos < len && data[pos]! !== 0x3c && !isLatin1JsWhitespaceByte(data[pos]!)) {
        pos += 1;
        if (pos - tokenStart > MAX_PDFA_MARKER_TOKEN_BYTES) {
            return null;
        }
    }
    const tokenEnd = pos;
    if (tokenEnd === tokenStart) {
        return null;
    }
    while (pos < len && isLatin1JsWhitespaceByte(data[pos]!)) {
        pos += 1;
    }
    const closeLen = closeBytes.byteLength;
    if (pos + closeLen > len) {
        return null;
    }
    for (let j = 0; j < closeLen; j += 1) {
        if (!asciiBytesEqualIgnoreCase(data[pos + j]!, closeBytes[j]!)) {
            return null;
        }
    }
    const decoded = pdfBinaryDecoder.decode(data.subarray(tokenStart, tokenEnd));
    return uppercase ? decoded.toUpperCase() : decoded;
}

/**
 * Scans raw PDF bytes for `/Encrypt\b` and XMP PDF/A tags without allocating
 * latin1 chunk strings or breaking across internal chunk boundaries, even with
 * arbitrary whitespace inside `<pdfaid:*>` elements.
 */
export function scanPdfMarkerEvidence(data: Uint8Array): TPdfConformanceMarkerEvidence {
    const len = data.byteLength;
    let isEncrypted = false;
    let pdfaPart: string | null = null;
    let pdfaConformance: string | null = null;

    // Anchor on rare bytes ('y' = 0x79 inside "/Encrypt", ':' = 0x3a inside
    // "<pdfaid:") so PDFs dense with '/' names or '<...>' hex-encoded text
    // operands fly through native TypedArray.prototype.indexOf without stalling.
    if (len >= MIN_ENCRYPT_MARKER_BYTES) {
        const maxEncryptYPos = len - 3;
        for (let yPos = data.indexOf(0x79, 5); yPos !== -1 && yPos <= maxEncryptYPos; yPos = data.indexOf(0x79, yPos + 1)) {
            if (
                data[yPos - 5] === 0x2f &&
                data[yPos - 4] === 0x45 &&
                data[yPos - 3] === 0x6e &&
                data[yPos - 2] === 0x63 &&
                data[yPos - 1] === 0x72 &&
                data[yPos + 1] === 0x70 &&
                data[yPos + 2] === 0x74
            ) {
                const after = yPos + 3;
                if (after === len || !isLatin1JsWordByte(data[after]!)) {
                    isEncrypted = true;
                    break;
                }
            }
        }
    }

    if (len >= MIN_PDFA_PART_TAG_BYTES) {
        for (let colonPos = data.indexOf(0x3a, 7); colonPos !== -1; colonPos = data.indexOf(0x3a, colonPos + 1)) {
            if (
                data[colonPos - 7] !== 0x3c ||
                (data[colonPos - 6]! | 0x20) !== 0x70 ||
                (data[colonPos - 5]! | 0x20) !== 0x64 ||
                (data[colonPos - 4]! | 0x20) !== 0x66 ||
                (data[colonPos - 3]! | 0x20) !== 0x61 ||
                (data[colonPos - 2]! | 0x20) !== 0x69 ||
                (data[colonPos - 1]! | 0x20) !== 0x64
            ) {
                continue;
            }
            const start = colonPos - 7;
            if (pdfaPart === null) {
                pdfaPart = matchXmlTagAtOffset(data, start, PDFA_PART_OPEN_BYTES, PDFA_PART_CLOSE_BYTES, false);
            }
            if (pdfaConformance === null) {
                pdfaConformance = matchXmlTagAtOffset(data, start, PDFA_CONFORMANCE_OPEN_BYTES, PDFA_CONFORMANCE_CLOSE_BYTES, true);
            }
            if (pdfaPart !== null && pdfaConformance !== null) {
                break;
            }
        }
    }

    return {
        isEncrypted,
        pdfaLevel: pdfaPart === null ? null : `PDF/A-${pdfaPart}${pdfaConformance ?? ''}`,
    };
}

/**
 * Standard/mechanical PDF trailer and cross-reference stream dictionary keys (ISO 32000-1 Tables 5, 15, 17).
 * Any key outside this set is a private or extension trailer key that a lossless structural rewrite must not drop.
 */
const STANDARD_PDF_TRAILER_KEYS: ReadonlySet<string> = new Set([
    'Size',
    'Prev',
    'Root',
    'Encrypt',
    'Info',
    'ID',
    'XRefStm',
    'Type',
    'Index',
    'W',
    'Length',
    'Filter',
    'DecodeParms',
    'F',
    'FFilter',
    'FDecodeParms',
    'DL',
]);

const TRAILER_TAIL_SCAN_BYTES = 64 * 1024;
const TRAILER_HEADER_SCAN_BYTES = 1024;
const TRAILER_XREF_SCAN_CHUNK_BYTES = 64 * 1024;
const TRAILER_XREF_SCAN_OVERLAP_BYTES = 32;
const TRAILER_DICT_INITIAL_BYTES = 64 * 1024;
const TRAILER_DICT_MAX_BYTES = 1024 * 1024;
const MAX_TRAILER_SECTIONS = 64;

const isPdfWhitespace = (byte: number) =>
    byte === 0x00 || byte === 0x09 || byte === 0x0a || byte === 0x0c || byte === 0x0d || byte === 0x20;

const isPdfDelimiter = (byte: number) =>
    byte === 0x28 || // (
    byte === 0x29 || // )
    byte === 0x3c || // <
    byte === 0x3e || // >
    byte === 0x5b || // [
    byte === 0x5d || // ]
    byte === 0x7b || // {
    byte === 0x7d || // }
    byte === 0x2f || // /
    byte === 0x25; // %

const isAsciiDigit = (byte: number) => byte >= 0x30 && byte <= 0x39;

function hexNibble(byte: number): number {
    if (byte >= 0x30 && byte <= 0x39) {
        return byte - 0x30;
    }
    if (byte >= 0x41 && byte <= 0x46) {
        return byte - 0x41 + 10;
    }
    if (byte >= 0x61 && byte <= 0x66) {
        return byte - 0x61 + 10;
    }
    return -1;
}

async function readPdfByteRange(source: Blob | Uint8Array, start: number, end: number): Promise<Uint8Array> {
    const size = source instanceof Uint8Array ? source.byteLength : source.size;
    const clampedStart = Math.max(0, Math.min(size, start));
    const clampedEnd = Math.max(clampedStart, Math.min(size, end));
    if (source instanceof Uint8Array) {
        return source.subarray(clampedStart, clampedEnd);
    }
    return new Uint8Array(await source.slice(clampedStart, clampedEnd).arrayBuffer());
}

function skipPdfWhitespaceAndComments(bytes: Uint8Array, offset: number): number {
    let pos = offset;
    const len = bytes.byteLength;
    while (pos < len) {
        const byte = bytes[pos]!;
        if (isPdfWhitespace(byte)) {
            pos += 1;
            continue;
        }
        if (byte === 0x25) {
            pos += 1;
            while (pos < len && bytes[pos] !== 0x0a && bytes[pos] !== 0x0d) {
                pos += 1;
            }
            continue;
        }
        break;
    }
    return pos;
}

function readPdfName(bytes: Uint8Array, offset: number): { name: string; next: number } | null {
    if (offset >= bytes.byteLength || bytes[offset] !== 0x2f) {
        return null;
    }
    let pos = offset + 1;
    const out: number[] = [];
    while (pos < bytes.byteLength) {
        const byte = bytes[pos]!;
        if (isPdfWhitespace(byte) || isPdfDelimiter(byte)) {
            break;
        }
        if (byte === 0x23) {
            if (pos + 2 >= bytes.byteLength) {
                return null;
            }
            const hi = hexNibble(bytes[pos + 1]!);
            const lo = hexNibble(bytes[pos + 2]!);
            if (hi < 0 || lo < 0) {
                return null;
            }
            out.push((hi << 4) | lo);
            pos += 3;
            continue;
        }
        out.push(byte);
        pos += 1;
    }
    return { name: pdfBinaryDecoder.decode(new Uint8Array(out)), next: pos };
}

function readAsciiToken(bytes: Uint8Array, offset: number): { token: string; next: number } {
    let pos = offset;
    while (pos < bytes.byteLength && !isPdfWhitespace(bytes[pos]!) && !isPdfDelimiter(bytes[pos]!)) {
        pos += 1;
    }
    return { token: pdfBinaryDecoder.decode(bytes.subarray(offset, pos)), next: pos };
}

interface IPdfValueScanResult {
    status: 'ok' | 'truncated' | 'invalid';
    next: number;
    integerValue?: number;
    nameValue?: string;
}

function skipPdfValue(bytes: Uint8Array, offset: number, depth: number): IPdfValueScanResult {
    if (depth > 64) {
        return { status: 'invalid', next: offset };
    }
    const len = bytes.byteLength;
    const pos = skipPdfWhitespaceAndComments(bytes, offset);
    if (pos >= len) {
        return { status: 'truncated', next: pos };
    }
    const byte = bytes[pos]!;

    // Dictionary << ... >>
    if (byte === 0x3c && bytes[pos + 1] === 0x3c) {
        let cur = pos + 2;
        while (true) {
            cur = skipPdfWhitespaceAndComments(bytes, cur);
            if (cur >= len) {
                return { status: 'truncated', next: cur };
            }
            if (bytes[cur] === 0x3e) {
                if (cur + 1 >= len) {
                    return { status: 'truncated', next: cur };
                }
                if (bytes[cur + 1] === 0x3e) {
                    return { status: 'ok', next: cur + 2 };
                }
                return { status: 'invalid', next: cur };
            }
            const key = readPdfName(bytes, cur);
            if (!key) {
                return { status: 'invalid', next: cur };
            }
            const val = skipPdfValue(bytes, key.next, depth + 1);
            if (val.status !== 'ok') {
                return val;
            }
            cur = val.next;
        }
    }

    // Hex string <...>
    if (byte === 0x3c) {
        let cur = pos + 1;
        while (cur < len && bytes[cur] !== 0x3e) {
            cur += 1;
        }
        return cur >= len ? { status: 'truncated', next: cur } : { status: 'ok', next: cur + 1 };
    }

    // Literal string (...)
    if (byte === 0x28) {
        let cur = pos + 1;
        let parens = 1;
        while (cur < len && parens > 0) {
            const ch = bytes[cur]!;
            if (ch === 0x5c) {
                cur += 2;
                continue;
            }
            if (ch === 0x28) {
                parens += 1;
            } else if (ch === 0x29) {
                parens -= 1;
            }
            cur += 1;
        }
        return parens === 0 ? { status: 'ok', next: cur } : { status: 'truncated', next: len };
    }

    // Array [...]
    if (byte === 0x5b) {
        let cur = pos + 1;
        while (true) {
            cur = skipPdfWhitespaceAndComments(bytes, cur);
            if (cur >= len) {
                return { status: 'truncated', next: cur };
            }
            if (bytes[cur] === 0x5d) {
                return { status: 'ok', next: cur + 1 };
            }
            const item = skipPdfValue(bytes, cur, depth + 1);
            if (item.status !== 'ok') {
                return item;
            }
            cur = item.next;
        }
    }

    // Name /...
    if (byte === 0x2f) {
        const name = readPdfName(bytes, pos);
        if (!name) {
            return { status: 'invalid', next: pos };
        }
        if (name.next >= len) {
            return { status: 'truncated', next: name.next };
        }
        return { status: 'ok', next: name.next, nameValue: name.name };
    }

    // Unexpected closing delimiters
    if (isPdfDelimiter(byte)) {
        return { status: 'invalid', next: pos };
    }

    // Regular token (number, boolean, null, or indirect reference N G R)
    const first = readAsciiToken(bytes, pos);
    if (first.next >= len) {
        return { status: 'truncated', next: first.next };
    }
    if (/^\d+$/u.test(first.token)) {
        const afterFirst = skipPdfWhitespaceAndComments(bytes, first.next);
        if (afterFirst < len && isAsciiDigit(bytes[afterFirst]!)) {
            const second = readAsciiToken(bytes, afterFirst);
            if (second.next >= len) {
                return { status: 'truncated', next: second.next };
            }
            if (/^\d+$/u.test(second.token)) {
                const afterSecond = skipPdfWhitespaceAndComments(bytes, second.next);
                if (afterSecond < len && bytes[afterSecond] === 0x52) {
                    const third = readAsciiToken(bytes, afterSecond);
                    if (third.token === 'R') {
                        return { status: 'ok', next: third.next };
                    }
                }
            }
        }
        const parsedInt = Number(first.token);
        return Number.isSafeInteger(parsedInt)
            ? { status: 'ok', next: first.next, integerValue: parsedInt }
            : { status: 'invalid', next: first.next };
    }
    return { status: 'ok', next: first.next };
}

type TPdfTrailerDictParseResult =
    | {
          status: 'ok';
          keys: string[];
          prev?: number;
          xrefStm?: number;
          typeName?: string;
      }
    | { status: 'truncated' }
    | { status: 'invalid' };

function parseTopLevelPdfTrailerDictionary(bytes: Uint8Array, dictOffset: number): TPdfTrailerDictParseResult {
    const len = bytes.byteLength;
    const start = skipPdfWhitespaceAndComments(bytes, dictOffset);
    if (start + 1 >= len) {
        return { status: 'truncated' };
    }
    if (bytes[start] !== 0x3c || bytes[start + 1] !== 0x3c) {
        return { status: 'invalid' };
    }
    const keys: string[] = [];
    let prev: number | undefined;
    let xrefStm: number | undefined;
    let typeName: string | undefined;
    let cur = start + 2;
    while (true) {
        cur = skipPdfWhitespaceAndComments(bytes, cur);
        if (cur >= len) {
            return { status: 'truncated' };
        }
        if (bytes[cur] === 0x3e) {
            if (cur + 1 >= len) {
                return { status: 'truncated' };
            }
            if (bytes[cur + 1] === 0x3e) {
                return {
                    status: 'ok',
                    keys,
                    ...(prev === undefined ? {} : { prev }),
                    ...(xrefStm === undefined ? {} : { xrefStm }),
                    ...(typeName === undefined ? {} : { typeName }),
                };
            }
            return { status: 'invalid' };
        }
        const key = readPdfName(bytes, cur);
        if (!key) {
            return { status: 'invalid' };
        }
        const value = skipPdfValue(bytes, key.next, 0);
        if (value.status !== 'ok') {
            return { status: value.status };
        }
        keys.push(key.name);
        if (key.name === 'Prev') {
            if (value.integerValue === undefined) {
                return { status: 'invalid' };
            }
            prev = value.integerValue;
        } else if (key.name === 'XRefStm') {
            if (value.integerValue === undefined) {
                return { status: 'invalid' };
            }
            xrefStm = value.integerValue;
        } else if (key.name === 'Type' && value.nameValue !== undefined) {
            typeName = value.nameValue;
        }
        cur = value.next;
    }
}

async function parseTrailerDictAtOffset(
    source: Blob | Uint8Array,
    size: number,
    dictOffset: number,
): Promise<Exclude<TPdfTrailerDictParseResult, { status: 'truncated' }>> {
    let windowBytes = TRAILER_DICT_INITIAL_BYTES;
    while (true) {
        const end = Math.min(size, dictOffset + windowBytes);
        const slice = await readPdfByteRange(source, dictOffset, end);
        const parsed = parseTopLevelPdfTrailerDictionary(slice, 0);
        if (parsed.status !== 'truncated') {
            return parsed;
        }
        if (end >= size || windowBytes >= TRAILER_DICT_MAX_BYTES) {
            return { status: 'invalid' };
        }
        windowBytes = Math.min(TRAILER_DICT_MAX_BYTES, windowBytes * 2);
    }
}

function findKeywordToken(bytes: Uint8Array, keyword: string, startOffset = 0): number {
    const text = pdfBinaryDecoder.decode(bytes);
    let from = startOffset;
    while (from < text.length) {
        const idx = text.indexOf(keyword, from);
        if (idx === -1) {
            return -1;
        }
        const beforeOk = idx === 0 || isPdfWhitespace(bytes[idx - 1]!) || isPdfDelimiter(bytes[idx - 1]!);
        const afterPos = idx + keyword.length;
        const afterOk = afterPos >= bytes.byteLength || isPdfWhitespace(bytes[afterPos]!) || isPdfDelimiter(bytes[afterPos]!);
        if (beforeOk && afterOk) {
            return idx;
        }
        from = idx + 1;
    }
    return -1;
}

async function findClassicTrailerDictOffset(source: Blob | Uint8Array, size: number, xrefOffset: number): Promise<number | null> {
    let cursor = xrefOffset;
    while (cursor < size) {
        const end = Math.min(size, cursor + TRAILER_XREF_SCAN_CHUNK_BYTES);
        const chunk = await readPdfByteRange(source, cursor, end);
        const trailerIdx = findKeywordToken(chunk, 'trailer');
        const eofIdx = findKeywordToken(chunk, '%%EOF');
        if (trailerIdx !== -1 && (eofIdx === -1 || trailerIdx < eofIdx)) {
            return cursor + trailerIdx + 'trailer'.length;
        }
        if (eofIdx !== -1 || end >= size) {
            return null;
        }
        cursor = end - TRAILER_XREF_SCAN_OVERLAP_BYTES;
    }
    return null;
}

/**
 * Checks every trailer and cross-reference stream dictionary reachable from the PDF's `startxref`
 * chain (`/Prev`, `/XRefStm`) using bounded byte-range reads. Returns `true` only when every
 * reachable trailer parses cleanly and contains exclusively standard/mechanical PDF trailer keys,
 * failing closed (`false`) on any private/custom trailer key or unreadable trailer chain.
 */
export async function hasOnlyStandardPdfTrailerKeys(source: Blob | Uint8Array): Promise<boolean> {
    const size = source instanceof Uint8Array ? source.byteLength : source.size;
    if (size < 16) {
        return false;
    }

    const head = await readPdfByteRange(source, 0, Math.min(size, TRAILER_HEADER_SCAN_BYTES));
    const headerOffset = pdfBinaryDecoder.decode(head).indexOf('%PDF-');
    if (headerOffset < 0) {
        return false;
    }

    const tailStart = Math.max(0, size - TRAILER_TAIL_SCAN_BYTES);
    const tail = await readPdfByteRange(source, tailStart, size);
    const tailText = pdfBinaryDecoder.decode(tail);
    let lastStartXref = -1;
    let searchFrom = tailText.length;
    while (searchFrom > 0) {
        const idx = tailText.lastIndexOf('startxref', searchFrom);
        if (idx === -1) {
            break;
        }
        const beforeOk = idx === 0 || isPdfWhitespace(tail[idx - 1]!) || isPdfDelimiter(tail[idx - 1]!);
        const afterPos = idx + 'startxref'.length;
        const afterOk = afterPos < tail.byteLength && isPdfWhitespace(tail[afterPos]!);
        if (beforeOk && afterOk) {
            lastStartXref = idx;
            break;
        }
        searchFrom = idx - 1;
    }
    if (lastStartXref < 0) {
        return false;
    }

    const offsetPos = skipPdfWhitespaceAndComments(tail, lastStartXref + 'startxref'.length);
    const offsetToken = readAsciiToken(tail, offsetPos).token;
    if (!/^\d+$/u.test(offsetToken)) {
        return false;
    }
    const initialOffset = Number(offsetToken);
    if (!Number.isSafeInteger(initialOffset)) {
        return false;
    }

    const queue: number[] = [headerOffset + initialOffset];
    const visited = new Set<number>();
    while (queue.length > 0) {
        if (visited.size >= MAX_TRAILER_SECTIONS) {
            return false;
        }
        const sectionOffset = queue.shift()!;
        if (sectionOffset < headerOffset || sectionOffset >= size || visited.has(sectionOffset)) {
            return false;
        }
        visited.add(sectionOffset);

        const probe = await readPdfByteRange(source, sectionOffset, Math.min(size, sectionOffset + 128));
        const pos = skipPdfWhitespaceAndComments(probe, 0);
        if (pos >= probe.byteLength) {
            return false;
        }
        const firstToken = readAsciiToken(probe, pos);
        let parsed: Exclude<TPdfTrailerDictParseResult, { status: 'truncated' }>;
        if (firstToken.token === 'xref') {
            const dictOffset = await findClassicTrailerDictOffset(source, size, sectionOffset + firstToken.next);
            if (dictOffset === null) {
                return false;
            }
            parsed = await parseTrailerDictAtOffset(source, size, dictOffset);
        } else if (/^\d+$/u.test(firstToken.token)) {
            const genPos = skipPdfWhitespaceAndComments(probe, firstToken.next);
            const genToken = readAsciiToken(probe, genPos);
            const objPos = skipPdfWhitespaceAndComments(probe, genToken.next);
            const objToken = readAsciiToken(probe, objPos);
            if (!/^\d+$/u.test(genToken.token) || objToken.token !== 'obj') {
                return false;
            }
            parsed = await parseTrailerDictAtOffset(source, size, sectionOffset + objToken.next);
            if (parsed.status === 'ok' && parsed.typeName !== 'XRef') {
                return false;
            }
        } else {
            return false;
        }

        if (parsed.status !== 'ok' || parsed.keys.length === 0) {
            return false;
        }
        for (const key of parsed.keys) {
            if (!STANDARD_PDF_TRAILER_KEYS.has(key)) {
                return false;
            }
        }
        if (parsed.prev !== undefined) {
            queue.push(headerOffset + parsed.prev);
        }
        if (parsed.xrefStm !== undefined) {
            queue.push(headerOffset + parsed.xrefStm);
        }
    }

    return visited.size > 0;
}
