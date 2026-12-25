import { describe, expect, it, vi } from 'vitest';
import { generateBuildArtifacts } from '@scripts/generateBuildArtifacts';
import { unicodeRanges } from '@scripts/generateFirstUnsupportedAnnotationCharacter';

// The private web deployment ships verified WASM and omits native/ entirely.
vi.mock('@scripts/native-build-id.mjs', () => ({
    getNativeExternalBuildInputs() {
        throw new Error('Native sources are absent from the hosted build');
    },
}));

describe('build artifact generation', () => {
    it('loads and skips desktop generators in the hosted web build', async () => {
        expect(await generateBuildArtifacts({ env: { VERCEL: '1' } })).toBe(false);
    });
});

function u16(...values: number[]) {
    const buffer = Buffer.alloc(values.length * 2);
    values.forEach((value, index) => buffer.writeUInt16BE(value, index * 2));
    return buffer;
}

function format12(groups: ReadonlyArray<readonly [number, number, number]>) {
    const buffer = Buffer.alloc(16 + groups.length * 12);
    buffer.writeUInt16BE(12, 0);
    buffer.writeUInt32BE(buffer.length, 4);
    buffer.writeUInt32BE(groups.length, 12);
    groups.forEach(([start, end, startGlyph], index) => {
        buffer.writeUInt32BE(start, 16 + index * 12);
        buffer.writeUInt32BE(end, 20 + index * 12);
        buffer.writeUInt32BE(startGlyph, 24 + index * 12);
    });
    return buffer;
}

// Segments: 0x20-0x22 direct, 0x50-0x51 through a glyph array (0x50 maps to glyph 0), sentinel.
function format4() {
    return Buffer.concat([
        u16(4, 44, 0, 6, 4, 1, 2),
        u16(0x22, 0x51, 0xffff, 0),
        u16(0x20, 0x50, 0xffff),
        u16(0, 0, 1),
        u16(0, 4, 0),
        u16(0, 7),
    ]);
}

function sfnt(
    subtables: ReadonlyArray<{
        platform: number;
        encoding: number;
        body: Buffer;
    }>,
) {
    const cmapHeaderLength = 4 + subtables.length * 8;
    let offset = cmapHeaderLength;
    const records = subtables.map(({ platform, encoding, body }) => {
        const record = u16(platform, encoding);
        const offsetBuffer = Buffer.alloc(4);
        offsetBuffer.writeUInt32BE(offset, 0);
        offset += body.length;
        return Buffer.concat([record, offsetBuffer]);
    });
    const cmap = Buffer.concat([u16(0, subtables.length), ...records, ...subtables.map(({ body }) => body)]);
    const header = Buffer.alloc(12);
    header.writeUInt32BE(0x00010000, 0);
    header.writeUInt16BE(1, 4);
    const tableRecord = Buffer.alloc(16);
    tableRecord.write('cmap', 0, 'latin1');
    tableRecord.writeUInt32BE(28, 8);
    tableRecord.writeUInt32BE(cmap.length, 12);
    return Buffer.concat([header, tableRecord, cmap]);
}

describe('first unsupported annotation character table generation', () => {
    it('reads the full-repertoire format 12 subtable over a BMP format 4 subtable and drops glyph 0 mappings', () => {
        const font = sfnt([
            {
                platform: 3,
                encoding: 1,
                body: format4(),
            },
            {
                platform: 3,
                encoding: 10,
                body: format12([
                    [0x41, 0x41, 1],
                    [0x42, 0x44, 0],
                    [0x1f600, 0x1f600, 5],
                ]),
            },
        ]);

        expect(unicodeRanges(font)).toEqual([
            [0x41, 0x41],
            [0x43, 0x44],
            [0x1f600, 0x1f600],
        ]);
    });

    it('reads a format 4 subtable through idRangeOffset glyph arrays and drops glyph 0 mappings', () => {
        const font = sfnt([
            {
                platform: 3,
                encoding: 1,
                body: format4(),
            },
        ]);

        expect(unicodeRanges(font)).toEqual([
            [0x20, 0x22],
            [0x51, 0x51],
        ]);
    });

    it('refuses a symbol subtable because its codepoint mapping differs from the Unicode table', () => {
        const font = sfnt([
            {
                platform: 3,
                encoding: 0,
                body: format4(),
            },
        ]);

        expect(() => unicodeRanges(font)).toThrow(/unsupported cmap subtable/);
    });

    it('merges updated font cmap coverage without duplicate ranges', () => {
        const original = sfnt([
            {
                platform: 3,
                encoding: 10,
                body: format12([[0x41, 0x41, 1]]),
            },
        ]);
        const changed = sfnt([
            {
                platform: 3,
                encoding: 10,
                body: format12([[0x41, 0x42, 1]]),
            },
        ]);

        const originalTable = unicodeRanges(original);
        const changedTable = unicodeRanges([original, changed]);

        expect(changedTable).not.toEqual(originalTable);
        expect(changedTable).toEqual([[0x41, 0x42]]);
    });
});
