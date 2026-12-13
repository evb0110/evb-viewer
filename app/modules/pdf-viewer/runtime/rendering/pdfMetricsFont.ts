/**
 * Synthesizes minimal, OTS-valid TrueType metrics-only fonts (`hmtx` + `cmap` +
 * `hhea`/`OS/2`) from Rust-extracted PDF glyph advance widths so browser text
 * selection, drag hit-testing, and search highlights align with individual
 * rendered PDF letters.
 */

export interface IPdfMetricsFontSpec {
    readonly ascent: number;
    readonly descent: number;
    readonly charWidths: Readonly<Record<string, number>>;
}

export interface ILoadedPdfMetricsFont {
    readonly familyName: string;
    readonly ascender: number;
    readonly descender: number;
    readonly spaceAdvance: number;
    readonly charWidths: ReadonlyMap<number, number>;
    /** Releases this text-layer lease so the FontFace may be evicted once unused. */
    readonly release: () => void;
}

interface ILoadedPdfMetricsFontData {
    readonly familyName: string;
    readonly ascender: number;
    readonly descender: number;
    readonly spaceAdvance: number;
    readonly charWidths: ReadonlyMap<number, number>;
}

const UNITS_PER_EM = 1000;
const DEFAULT_SPACE_ADVANCE = 250;
const NOTDEF_ADVANCE = 500;
const MAX_GLYPH_ADVANCE = 10_000;
const MIN_ASCENDER = 50;
const MAX_ASCENDER = 1500;
const MIN_DESCENDER = -1500;
const MAX_DESCENDER = -50;
const MIN_VERTICAL_SPAN = 200;
const MAX_CACHED_FONTS = 128;

interface ICachedFontEntry {
    readonly loaded: Promise<ILoadedPdfMetricsFontData | null>;
    face: FontFace | null;
    activeRefs: number;
}

const registriesByDocument = new WeakMap<Document, Map<string, ICachedFontEntry>>();
let nextFontId = 1;

function clampInt(value: number, min: number, max: number): number {
    if (!Number.isFinite(value)) {
        return min;
    }
    return Math.min(max, Math.max(min, Math.round(value)));
}

function resolveVerticalMetrics(ascent: number, descent: number): { ascender: number; descender: number } {
    let ascender = clampInt(ascent * UNITS_PER_EM, MIN_ASCENDER, MAX_ASCENDER);
    let descender = clampInt(descent * UNITS_PER_EM, MIN_DESCENDER, MAX_DESCENDER);
    if (ascender - descender < MIN_VERTICAL_SPAN) {
        const deficit = MIN_VERTICAL_SPAN - (ascender - descender);
        ascender = Math.min(MAX_ASCENDER, ascender + Math.ceil(deficit / 2));
        descender = Math.max(MIN_DESCENDER, descender - Math.floor(deficit / 2));
    }
    return { ascender, descender };
}

function collectNormalizedGlyphWidths(charWidths: Readonly<Record<string, number>>): {
    entries: Array<{ codePoint: number; advance: number }>;
    spaceAdvance: number;
    map: Map<number, number>;
} {
    const map = new Map<number, number>();
    for (const [key, rawAdvance] of Object.entries(charWidths)) {
        if (!Number.isFinite(rawAdvance) || rawAdvance < 0) {
            continue;
        }
        const cp = key.codePointAt(0);
        if (cp === undefined || cp === 0 || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)) {
            continue;
        }
        // Only single-scalar keys map cleanly to cmap code points.
        if (String.fromCodePoint(cp) !== key) {
            continue;
        }
        map.set(cp, clampInt(rawAdvance, 0, MAX_GLYPH_ADVANCE));
    }

    const spaceAdvance = map.get(0x20) ?? DEFAULT_SPACE_ADVANCE;
    if (!map.has(0x20)) {
        map.set(0x20, spaceAdvance);
    }

    const entries = Array.from(map.entries())
        .map(([codePoint, advance]) => ({ codePoint, advance }))
        .sort((left, right) => left.codePoint - right.codePoint);

    return { entries, spaceAdvance, map };
}

function buildFontSignature(ascender: number, descender: number, entries: ReadonlyArray<{ codePoint: number; advance: number }>): string {
    const parts = new Array<string>(entries.length + 2);
    parts[0] = String(ascender);
    parts[1] = String(descender);
    for (let i = 0; i < entries.length; i += 1) {
        const entry = entries[i]!;
        parts[i + 2] = `${entry.codePoint.toString(16)}:${entry.advance}`;
    }
    return parts.join(',');
}

function computeTableChecksum(bytes: Uint8Array): number {
    let sum = 0;
    const len = bytes.length;
    for (let i = 0; i < len; i += 4) {
        const b0 = bytes[i] ?? 0;
        const b1 = bytes[i + 1] ?? 0;
        const b2 = bytes[i + 2] ?? 0;
        const b3 = bytes[i + 3] ?? 0;
        sum = (sum + (((b0 << 24) | (b1 << 16) | (b2 << 8) | b3) >>> 0)) >>> 0;
    }
    return sum;
}

function writeAsciiTag(view: DataView, offset: number, tag: string): void {
    view.setUint8(offset, tag.charCodeAt(0));
    view.setUint8(offset + 1, tag.charCodeAt(1));
    view.setUint8(offset + 2, tag.charCodeAt(2));
    view.setUint8(offset + 3, tag.charCodeAt(3));
}

function buildNotdefGlyf(): Uint8Array {
    // Minimal valid simple glyph: 1 square contour (0,0)-(100,100) so OTS accepts glyf.
    // Header (10) + endPtsOfContours (2) + instructionLength (2) + flags (4) + xCoords (4) + yCoords (4) = 26 -> pad to 28.
    const buf = new Uint8Array(28);
    const view = new DataView(buf.buffer);
    view.setInt16(0, 1, false); // numberOfContours = 1
    view.setInt16(2, 0, false); // xMin
    view.setInt16(4, 0, false); // yMin
    view.setInt16(6, 100, false); // xMax
    view.setInt16(8, 100, false); // yMax
    view.setUint16(10, 3, false); // endPtsOfContours[0] = 3
    view.setUint16(12, 0, false); // instructionLength = 0
    // Flags: 0x01=onCurve, 0x02=xShort, 0x04=yShort, 0x10=xSameOrPos, 0x20=ySameOrPos
    // Point 0: (0,0)     -> xSame(0x10), ySame(0x20) -> 0x31
    // Point 1: (0,+100)  -> xSame(0x10), yShort+Pos(0x24) -> 0x35
    // Point 2: (+100,0)  -> xShort+Pos(0x12), ySame(0x20) -> 0x33
    // Point 3: (0,-100)  -> xSame(0x10), yShort+Neg(0x04) -> 0x15
    buf[14] = 0x31;
    buf[15] = 0x35;
    buf[16] = 0x33;
    buf[17] = 0x15;
    // xCoords (only point 2 has dx = +100)
    buf[18] = 100;
    // yCoords (point 1 dy = +100, point 3 dy = -100)
    buf[19] = 100;
    buf[20] = 100;
    return buf;
}

function buildCmapFormat4(bmpEntries: ReadonlyArray<{ codePoint: number; gid: number }>): Uint8Array | null {
    interface ISegment {
        startCode: number;
        endCode: number;
        idDelta: number;
    }
    const segments: ISegment[] = [];
    for (const entry of bmpEntries) {
        if (entry.codePoint >= 0xffff) {
            continue;
        }
        const delta = (entry.gid - entry.codePoint) & 0xffff;
        const last = segments.at(-1);
        if (last && entry.codePoint === last.endCode + 1 && delta === last.idDelta) {
            last.endCode = entry.codePoint;
        } else {
            segments.push({
                startCode: entry.codePoint,
                endCode: entry.codePoint,
                idDelta: delta,
            });
        }
    }
    segments.push({ startCode: 0xffff, endCode: 0xffff, idDelta: 1 });

    const segCount = segments.length;
    const length = 16 + segCount * 8;
    // Format 4 stores table length in a uint16; fall back to Format 12 when exceeded.
    if (length > 0xffff) {
        return null;
    }
    const segCountX2 = segCount * 2;
    let maxPow2 = 1;
    let entrySelector = 0;
    while (maxPow2 * 2 <= segCount) {
        maxPow2 *= 2;
        entrySelector += 1;
    }
    const searchRange = maxPow2 * 2;
    const rangeShift = segCountX2 - searchRange;
    const buf = new Uint8Array(length);
    const view = new DataView(buf.buffer);
    view.setUint16(0, 4, false); // format
    view.setUint16(2, length, false);
    view.setUint16(4, 0, false); // language
    view.setUint16(6, segCountX2, false);
    view.setUint16(8, searchRange, false);
    view.setUint16(10, entrySelector, false);
    view.setUint16(12, rangeShift, false);

    let offset = 14;
    for (const seg of segments) {
        view.setUint16(offset, seg.endCode, false);
        offset += 2;
    }
    view.setUint16(offset, 0, false); // reservedPad
    offset += 2;
    for (const seg of segments) {
        view.setUint16(offset, seg.startCode, false);
        offset += 2;
    }
    for (const seg of segments) {
        view.setUint16(offset, seg.idDelta, false);
        offset += 2;
    }
    // idRangeOffset entries stay 0
    return buf;
}

function buildCmapFormat12(allEntries: ReadonlyArray<{ codePoint: number; gid: number }>): Uint8Array {
    interface IGroup {
        startCharCode: number;
        endCharCode: number;
        startGlyphID: number;
    }
    const groups: IGroup[] = [];
    for (const entry of allEntries) {
        const last = groups.at(-1);
        if (last && entry.codePoint === last.endCharCode + 1 && entry.gid === last.startGlyphID + (entry.codePoint - last.startCharCode)) {
            last.endCharCode = entry.codePoint;
        } else {
            groups.push({
                startCharCode: entry.codePoint,
                endCharCode: entry.codePoint,
                startGlyphID: entry.gid,
            });
        }
    }
    const length = 16 + groups.length * 12;
    const buf = new Uint8Array(length);
    const view = new DataView(buf.buffer);
    view.setUint16(0, 12, false); // format
    view.setUint16(2, 0, false); // reserved
    view.setUint32(4, length, false);
    view.setUint32(8, 0, false); // language
    view.setUint32(12, groups.length, false);
    let offset = 16;
    for (const group of groups) {
        view.setUint32(offset, group.startCharCode, false);
        view.setUint32(offset + 4, group.endCharCode, false);
        view.setUint32(offset + 8, group.startGlyphID, false);
        offset += 12;
    }
    return buf;
}

function buildCmapTable(entries: ReadonlyArray<{ codePoint: number; gid: number }>): Uint8Array {
    const bmpEntries = entries.filter((entry) => entry.codePoint <= 0xffff);
    const hasAstral = entries.some((entry) => entry.codePoint > 0xffff);
    const format4 = buildCmapFormat4(bmpEntries);
    const format12 = hasAstral || format4 === null ? buildCmapFormat12(entries) : null;

    const subtables: Array<{ encodingId: number; bytes: Uint8Array }> = [];
    if (format4) {
        // Platform 3 (Windows), Encoding 1 (Unicode BMP)
        subtables.push({ encodingId: 1, bytes: format4 });
    }
    if (format12) {
        // Platform 3 (Windows), Encoding 10 (Unicode full repertoire)
        subtables.push({ encodingId: 10, bytes: format12 });
    }

    const numRecords = subtables.length;
    const headerSize = 4 + numRecords * 8;
    let totalLen = headerSize;
    for (const sub of subtables) {
        totalLen += sub.bytes.length;
    }

    const buf = new Uint8Array(totalLen);
    const view = new DataView(buf.buffer);
    view.setUint16(0, 0, false); // version
    view.setUint16(2, numRecords, false);

    let dataOffset = headerSize;
    for (let i = 0; i < subtables.length; i += 1) {
        const sub = subtables[i]!;
        const recOffset = 4 + i * 8;
        view.setUint16(recOffset, 3, false); // platformID: Windows
        view.setUint16(recOffset + 2, sub.encodingId, false);
        view.setUint32(recOffset + 4, dataOffset, false);
        buf.set(sub.bytes, dataOffset);
        dataOffset += sub.bytes.length;
    }
    return buf;
}

function encodeUtf16Be(value: string): Uint8Array {
    const bytes = new Uint8Array(value.length * 2);
    const view = new DataView(bytes.buffer);
    for (let i = 0; i < value.length; i += 1) {
        view.setUint16(i * 2, value.charCodeAt(i), false);
    }
    return bytes;
}

function buildNameTable(familyName: string): Uint8Array {
    const records: Array<{ nameId: number; bytes: Uint8Array }> = [
        { nameId: 1, bytes: encodeUtf16Be(familyName) },
        { nameId: 2, bytes: encodeUtf16Be('Regular') },
        { nameId: 3, bytes: encodeUtf16Be(familyName) },
        { nameId: 4, bytes: encodeUtf16Be(familyName) },
        { nameId: 5, bytes: encodeUtf16Be('Version 1.0') },
        { nameId: 6, bytes: encodeUtf16Be(familyName) },
    ];
    const stringOffset = 6 + records.length * 12;
    const stringTotal = records.reduce((sum, rec) => sum + rec.bytes.length, 0);
    const buf = new Uint8Array(stringOffset + stringTotal);
    const view = new DataView(buf.buffer);
    view.setUint16(0, 0, false); // format
    view.setUint16(2, records.length, false);
    view.setUint16(4, stringOffset, false);

    let cursor = 0;
    for (let i = 0; i < records.length; i += 1) {
        const rec = records[i]!;
        const recOffset = 6 + i * 12;
        view.setUint16(recOffset, 3, false); // platformID = Windows
        view.setUint16(recOffset + 2, 1, false); // encodingID = Unicode BMP
        view.setUint16(recOffset + 4, 0x0409, false); // languageID = en-US
        view.setUint16(recOffset + 6, rec.nameId, false);
        view.setUint16(recOffset + 8, rec.bytes.length, false);
        view.setUint16(recOffset + 10, cursor, false);
        buf.set(rec.bytes, stringOffset + cursor);
        cursor += rec.bytes.length;
    }
    return buf;
}

/**
 * Builds a complete, OTS-valid TrueType metrics-only font binary for the given
 * PDF font metrics. All mapped glyphs are empty outlines with exact `hmtx`
 * advance widths and PDF `ascender`/`descender`.
 */
export function buildMetricsTrueTypeFont(options: {
    familyName: string;
    ascent: number;
    descent: number;
    charWidths: Readonly<Record<string, number>>;
}): { bytes: Uint8Array; ascender: number; descender: number; spaceAdvance: number; charWidths: Map<number, number> } | null {
    const { ascender, descender } = resolveVerticalMetrics(options.ascent, options.descent);
    const { entries, spaceAdvance, map } = collectNormalizedGlyphWidths(options.charWidths);
    if (entries.length === 0) {
        return null;
    }
    // Limit glyph count well below u16 max (65535) for safety.
    const boundedEntries = entries.slice(0, 65_000).map((entry, idx) => ({
        codePoint: entry.codePoint,
        advance: entry.advance,
        gid: idx + 1,
    }));
    const numGlyphs = boundedEntries.length + 1;

    let maxAdvance = NOTDEF_ADVANCE;
    let advanceSum = 0;
    for (const entry of boundedEntries) {
        if (entry.advance > maxAdvance) {
            maxAdvance = entry.advance;
        }
        advanceSum += entry.advance;
    }
    const avgAdvance = Math.max(1, Math.round(advanceSum / boundedEntries.length));
    const firstCharIndex = Math.min(boundedEntries[0]!.codePoint, 0xffff);
    const lastCharIndex = Math.min(boundedEntries.at(-1)!.codePoint, 0xffff);

    // 1. OS/2 (version 4, 96 bytes)
    const os2 = new Uint8Array(96);
    {
        const v = new DataView(os2.buffer);
        v.setUint16(0, 4, false); // version
        v.setInt16(2, avgAdvance, false);
        v.setUint16(4, 400, false); // usWeightClass
        v.setUint16(6, 5, false); // usWidthClass
        v.setUint16(8, 0, false); // fsType
        v.setInt16(10, 650, false); // ySubscriptXSize
        v.setInt16(12, 600, false); // ySubscriptYSize
        v.setInt16(14, 0, false);
        v.setInt16(16, 75, false);
        v.setInt16(18, 650, false);
        v.setInt16(20, 600, false);
        v.setInt16(22, 0, false);
        v.setInt16(24, 350, false);
        v.setInt16(26, 50, false); // yStrikeoutSize
        v.setInt16(28, 300, false); // yStrikeoutPosition
        v.setInt16(30, 0, false); // sFamilyClass
        writeAsciiTag(v, 58, 'EVBV');
        v.setUint16(62, 0x00c0, false); // REGULAR | USE_TYPO_METRICS
        v.setUint16(64, firstCharIndex, false);
        v.setUint16(66, lastCharIndex, false);
        v.setInt16(68, ascender, false); // sTypoAscender
        v.setInt16(70, descender, false); // sTypoDescender
        v.setInt16(72, 0, false); // sTypoLineGap
        v.setUint16(74, Math.max(0, ascender), false); // usWinAscent
        v.setUint16(76, Math.max(0, -descender), false); // usWinDescent
        v.setUint32(78, 1, false); // ulCodePageRange1 (Latin 1)
        v.setUint32(82, 0, false);
        v.setInt16(86, Math.round(ascender * 0.6), false); // sxHeight
        v.setInt16(88, ascender, false); // sCapHeight
        v.setUint16(90, 0, false); // usDefaultChar
        v.setUint16(92, 0x20, false); // usBreakChar
        v.setUint16(94, 0, false); // usMaxContext
    }

    // 2. cmap
    const cmap = buildCmapTable(boundedEntries);

    // 3. glyf
    const glyf = buildNotdefGlyf();

    // 4. head (54 bytes)
    const head = new Uint8Array(54);
    {
        const v = new DataView(head.buffer);
        v.setUint16(0, 1, false);
        v.setUint16(2, 0, false);
        v.setUint32(4, 0x00010000, false);
        v.setUint32(8, 0, false); // checkSumAdjustment filled after assembly
        v.setUint32(12, 0x5f0f3cf5, false); // magicNumber
        v.setUint16(16, 0x000b, false); // flags
        v.setUint16(18, UNITS_PER_EM, false);
        v.setInt16(36, 0, false); // xMin
        v.setInt16(38, descender, false); // yMin
        v.setInt16(40, Math.max(100, maxAdvance), false); // xMax
        v.setInt16(42, Math.max(100, ascender), false); // yMax
        v.setUint16(44, 0, false); // macStyle
        v.setUint16(46, 8, false); // lowestRecPPEM
        v.setInt16(48, 2, false); // fontDirectionHint
        v.setInt16(50, 1, false); // indexToLocFormat = long (32-bit)
        v.setInt16(52, 0, false); // glyphDataFormat
    }

    // 5. hhea (36 bytes)
    const hhea = new Uint8Array(36);
    {
        const v = new DataView(hhea.buffer);
        v.setUint16(0, 1, false);
        v.setUint16(2, 0, false);
        v.setInt16(4, ascender, false);
        v.setInt16(6, descender, false);
        v.setInt16(8, 0, false); // lineGap
        v.setUint16(10, maxAdvance, false);
        v.setInt16(12, 0, false); // minLeftSideBearing
        v.setInt16(14, 0, false); // minRightSideBearing
        v.setInt16(16, Math.max(100, maxAdvance), false); // xMaxExtent
        v.setInt16(18, 1, false); // caretSlopeRise
        v.setInt16(20, 0, false); // caretSlopeRun
        v.setInt16(22, 0, false); // caretOffset
        v.setInt16(32, 0, false); // metricDataFormat
        v.setUint16(34, numGlyphs, false); // numberOfHMetrics
    }

    // 6. hmtx
    const hmtx = new Uint8Array(numGlyphs * 4);
    {
        const v = new DataView(hmtx.buffer);
        v.setUint16(0, NOTDEF_ADVANCE, false);
        v.setInt16(2, 0, false);
        for (const entry of boundedEntries) {
            const off = entry.gid * 4;
            v.setUint16(off, entry.advance, false);
            v.setInt16(off + 2, 0, false);
        }
    }

    // 7. loca (32-bit offsets: glyph 0 occupies [0, glyf.length), all others are empty)
    const loca = new Uint8Array((numGlyphs + 1) * 4);
    {
        const v = new DataView(loca.buffer);
        v.setUint32(0, 0, false);
        for (let i = 1; i <= numGlyphs; i += 1) {
            v.setUint32(i * 4, glyf.length, false);
        }
    }

    // 8. maxp (version 1.0, 32 bytes)
    const maxp = new Uint8Array(32);
    {
        const v = new DataView(maxp.buffer);
        v.setUint32(0, 0x00010000, false);
        v.setUint16(4, numGlyphs, false);
        v.setUint16(6, 4, false); // maxPoints
        v.setUint16(8, 1, false); // maxContours
        v.setUint16(14, 2, false); // maxZones
    }

    // 9. name
    const name = buildNameTable(options.familyName);

    // 10. post (version 3.0, 32 bytes)
    const post = new Uint8Array(32);
    {
        const v = new DataView(post.buffer);
        v.setUint32(0, 0x00030000, false);
    }

    // Tables MUST be in ascending ASCII tag order.
    const tables: Array<{ tag: string; data: Uint8Array }> = [
        { tag: 'OS/2', data: os2 },
        { tag: 'cmap', data: cmap },
        { tag: 'glyf', data: glyf },
        { tag: 'head', data: head },
        { tag: 'hhea', data: hhea },
        { tag: 'hmtx', data: hmtx },
        { tag: 'loca', data: loca },
        { tag: 'maxp', data: maxp },
        { tag: 'name', data: name },
        { tag: 'post', data: post },
    ];

    const headerLen = 12 + tables.length * 16;
    let totalLen = headerLen;
    for (const table of tables) {
        totalLen += (table.data.length + 3) & ~3;
    }

    const fontBytes = new Uint8Array(totalLen);
    const view = new DataView(fontBytes.buffer);
    view.setUint32(0, 0x00010000, false); // sfntVersion
    view.setUint16(4, tables.length, false);
    view.setUint16(6, 128, false); // searchRange = 2^3 * 16
    view.setUint16(8, 3, false); // entrySelector = floor(log2(10))
    view.setUint16(10, tables.length * 16 - 128, false); // rangeShift

    let dataOffset = headerLen;
    let headOffset = 0;
    for (let i = 0; i < tables.length; i += 1) {
        const table = tables[i]!;
        const recOffset = 12 + i * 16;
        writeAsciiTag(view, recOffset, table.tag);
        view.setUint32(recOffset + 4, computeTableChecksum(table.data), false);
        view.setUint32(recOffset + 8, dataOffset, false);
        view.setUint32(recOffset + 12, table.data.length, false);
        fontBytes.set(table.data, dataOffset);
        if (table.tag === 'head') {
            headOffset = dataOffset;
        }
        dataOffset += (table.data.length + 3) & ~3;
    }

    const wholeChecksum = computeTableChecksum(fontBytes);
    const adjustment = (0xb1b0afba - wholeChecksum) >>> 0;
    view.setUint32(headOffset + 8, adjustment, false);

    return { bytes: fontBytes, ascender, descender, spaceAdvance, charWidths: map };
}

function canRegisterFontFace(doc: Document): boolean {
    const view = doc.defaultView;
    return typeof FontFace === 'function' && typeof doc.fonts?.add === 'function' && Boolean(view);
}

function getDocumentRegistry(doc: Document): Map<string, ICachedFontEntry> {
    let registry = registriesByDocument.get(doc);
    if (!registry) {
        registry = new Map<string, ICachedFontEntry>();
        registriesByDocument.set(doc, registry);
    }
    return registry;
}

function deleteFaceFromDocument(doc: Document, face: FontFace | null): void {
    if (!face || typeof doc.fonts?.delete !== 'function') {
        return;
    }
    try {
        doc.fonts.delete(face);
    } catch {
        // Ignore font-set teardown errors on detached documents.
    }
}

function evictUnusedFontsIfNeeded(doc: Document, registry: Map<string, ICachedFontEntry>, maxEntries: number): void {
    if (registry.size <= maxEntries) {
        return;
    }
    for (const [key, entry] of registry) {
        if (registry.size <= maxEntries) {
            break;
        }
        // Keep faces registered while any rendered text layer holds a lease.
        if (entry.activeRefs > 0) {
            continue;
        }
        registry.delete(key);
        deleteFaceFromDocument(doc, entry.face);
    }
}

function createFontLease(doc: Document, registry: Map<string, ICachedFontEntry>, signature: string, entry: ICachedFontEntry): () => void {
    let released = false;
    return () => {
        if (released) {
            return;
        }
        released = true;
        entry.activeRefs = Math.max(0, entry.activeRefs - 1);
        if (entry.activeRefs === 0 && registry.get(signature) === entry) {
            registry.delete(signature);
            registry.set(signature, entry);
            evictUnusedFontsIfNeeded(doc, registry, MAX_CACHED_FONTS);
        }
    };
}

/**
 * Loads (or reuses from the bounded LRU cache) an OTS-valid metrics-only
 * `FontFace` for a PDF font style and acquires a lease keeping it registered
 * in `doc.fonts` until `release()` is called. Returns `null` when `FontFace`
 * is unavailable (e.g. headless DOM tests) or the spec has no usable metrics.
 */
export function ensurePdfMetricsFont(doc: Document, spec: IPdfMetricsFontSpec): Promise<ILoadedPdfMetricsFont | null> {
    if (!canRegisterFontFace(doc)) {
        return Promise.resolve(null);
    }
    const { ascender, descender } = resolveVerticalMetrics(spec.ascent, spec.descent);
    const { entries } = collectNormalizedGlyphWidths(spec.charWidths);
    if (entries.length === 0) {
        return Promise.resolve(null);
    }

    const registry = getDocumentRegistry(doc);
    const signature = buildFontSignature(ascender, descender, entries);
    const existing = registry.get(signature);
    if (existing) {
        existing.activeRefs += 1;
        // Refresh LRU order.
        registry.delete(signature);
        registry.set(signature, existing);
        const release = createFontLease(doc, registry, signature, existing);
        return existing.loaded.then((base) => {
            if (!base) {
                release();
                return null;
            }
            return { ...base, release };
        });
    }

    const familyName = `evb-pdf-m-${nextFontId}`;
    nextFontId += 1;

    const built = buildMetricsTrueTypeFont({
        familyName,
        ascent: spec.ascent,
        descent: spec.descent,
        charWidths: spec.charWidths,
    });
    if (!built) {
        return Promise.resolve(null);
    }

    evictUnusedFontsIfNeeded(doc, registry, MAX_CACHED_FONTS - 1);

    const entryHolder: { current: ICachedFontEntry | null } = { current: null };
    const loaded = (async (): Promise<ILoadedPdfMetricsFontData | null> => {
        try {
            const face = new FontFace(familyName, built.bytes as BufferSource);
            await face.load();
            const current = entryHolder.current;
            if (!current || registry.get(signature) !== current) {
                return null;
            }
            current.face = face;
            doc.fonts.add(face);
            if (current.activeRefs === 0) {
                evictUnusedFontsIfNeeded(doc, registry, MAX_CACHED_FONTS);
            }
            return {
                familyName,
                ascender: built.ascender,
                descender: built.descender,
                spaceAdvance: built.spaceAdvance,
                charWidths: built.charWidths,
            };
        } catch {
            const current = entryHolder.current;
            if (current && registry.get(signature) === current) {
                registry.delete(signature);
            }
            return null;
        }
    })();
    const entry: ICachedFontEntry = {
        face: null,
        loaded,
        activeRefs: 1,
    };
    entryHolder.current = entry;
    registry.set(signature, entry);

    const release = createFontLease(doc, registry, signature, entry);
    return loaded.then((base) => {
        if (!base) {
            release();
            return null;
        }
        return { ...base, release };
    });
}

/**
 * Computes the CSS baseline offset ratio (`(baseline - top) / fontHeight`) for
 * a span using `line-height: 1` with our metrics-only font so the CSS baseline
 * sits on the exact PDF baseline and the highlight box hugs `[ascender, descender]`.
 */
export function resolveMetricsFontBaselineRatio(ascender: number, descender: number): number {
    return 0.5 + (ascender + descender) / (2 * UNITS_PER_EM);
}

/**
 * Measures the exact unscaled inline advance (in PDF units, matching
 * `fontHeight`) of `text` laid out in a metrics-only font, returning `null` if
 * any non-space scalar in `text` is missing from `font.charWidths`.
 */
export function measureMetricsFontTextWidth(
    font: ILoadedPdfMetricsFont,
    text: string,
    fontHeight: number,
    wordSpacingDeltaPx: number,
): number | null {
    if (text.length === 0 || fontHeight <= 0) {
        return null;
    }
    let totalEm = 0;
    let spaceCount = 0;
    for (const ch of text) {
        const cp = ch.codePointAt(0);
        if (cp === undefined) {
            return null;
        }
        if (cp === 0x20) {
            totalEm += font.spaceAdvance;
            spaceCount += 1;
            continue;
        }
        const width = font.charWidths.get(cp);
        if (width === undefined) {
            return null;
        }
        totalEm += width;
    }
    const width = (totalEm / UNITS_PER_EM) * fontHeight + spaceCount * wordSpacingDeltaPx;
    return Number.isFinite(width) && width > 0 ? width : null;
}
