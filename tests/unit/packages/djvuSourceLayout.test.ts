import { describe, expect, it } from 'vitest';
import { isIndirectDjvuHeader, parseDjvuPageHead } from '@djvu-core/djvuSourceLayout';

function pageHead(formType: 'DJVU' | 'BM44' | 'PM44', payload: readonly number[], declaredLength = payload.length) {
    const chunkId = formType === 'DJVU' ? 'INFO' : formType;
    const head = new Uint8Array(20 + payload.length);
    head.set([0x46, 0x4f, 0x52, 0x4d]); // FORM
    head.set(
        Uint8Array.from(`${formType}${chunkId}`, (character) => character.charCodeAt(0)),
        8,
    );
    const lengths = new DataView(head.buffer);
    lengths.setUint32(4, 1024); // The head is a prefix of the full page FORM.
    lengths.setUint32(16, declaredLength);
    head.set(payload, 20);
    return head;
}

function infoPayload(width = 560, height = 308, dpi = 150, flags = 1) {
    return [width >> 8, width & 0xff, height >> 8, height & 0xff, 24, 0, dpi & 0xff, dpi >> 8, 22, flags];
}

function expectInvalidPageHead(head: Uint8Array, message: string) {
    expect(() => parseDjvuPageHead(head, 7)).toThrow(
        expect.objectContaining({
            errorEnvelope: {
                code: 'invalid-djvu',
                message,
            },
        }),
    );
}

describe('DjVu page-head admission', () => {
    it('rejects corrupt FORM magic with a valid INFO chunk', () => {
        const head = pageHead('DJVU', infoPayload());
        head[0] = 0x58;
        expectInvalidPageHead(head, 'DjVu page 7 does not start with a valid FORM header');
    });

    it.each([
        [4, 10],
        [10, 9],
    ])('rejects INFO with %i declared bytes and %i available', (declaredLength, availableLength) => {
        const head = pageHead('DJVU', infoPayload().slice(0, availableLength), declaredLength);
        expectInvalidPageHead(head, 'DjVu page 7 has a truncated INFO chunk');
    });

    it.each([
        [0, 308],
        [560, 0],
    ])('rejects INFO dimensions %i by %i', (width, height) => {
        const head = pageHead('DJVU', infoPayload(width, height));
        expectInvalidPageHead(head, 'DjVu page 7 has invalid INFO dimensions');
    });

    it.each([
        [5, 300],
        [8, 150],
        [10, 150],
    ])('reads a valid %i-byte INFO payload', (length, dpi) => {
        const head = pageHead('DJVU', infoPayload().slice(0, length));
        expect(parseDjvuPageHead(head, 7)).toEqual({ width: 560, height: 308, dpi });
    });

    it.each([5, 6])('swaps asymmetric INFO dimensions for rotation flag %i', (flags) => {
        const head = pageHead('DJVU', infoPayload(560, 308, 150, flags));
        expect(parseDjvuPageHead(head, 7)).toEqual({ width: 308, height: 560, dpi: 150 });
    });

    it.each([
        [24, 300],
        [25, 25],
        [6000, 6000],
        [6001, 300],
    ])('reads INFO DPI %i as %i', (encodedDpi, dpi) => {
        const head = pageHead('DJVU', infoPayload(560, 308, encodedDpi));
        expect(parseDjvuPageHead(head, 7)).toEqual({ width: 560, height: 308, dpi });
    });

    describe.each(['BM44', 'PM44'] as const)('%s IW44 headers', (formType) => {
        const payload: readonly number[] = [0, 1, 1, 2, 0x02, 0x30, 0x01, 0x34];

        it('reads an exact 8-byte header with codec minor version 2', () => {
            expect(parseDjvuPageHead(pageHead(formType, payload), 7)).toEqual({ width: 560, height: 308, dpi: 100 });
        });

        it.each([
            [7, 8],
            [8, 7],
        ])('rejects a header with %i declared bytes and %i available', (declaredLength, availableLength) => {
            const head = pageHead(formType, payload.slice(0, availableLength), declaredLength);
            expectInvalidPageHead(head, `DjVu page 7 has a truncated ${formType} header`);
        });

        it.each([
            ['minor version 3', payload.with(3, 3)],
            ['nonzero serial', payload.with(0, 1)],
            ['wrong major version', payload.with(2, 2)],
            ['zero width', payload.with(4, 0).with(5, 0)],
            ['zero height', payload.with(6, 0).with(7, 0)],
        ])('rejects %s', (_description, invalidPayload) => {
            expectInvalidPageHead(pageHead(formType, invalidPayload), `DjVu page 7 has an invalid ${formType} IW44 header`);
        });
    });
});

describe('DjVu index detection', () => {
    it.each([
        ['indirect', 0x01, true],
        ['bundled', 0x81, false],
    ])('classifies the 25-byte %s index head', (_kind, dirmFlags, isIndirect) => {
        const head = Uint8Array.of(
            0x41,
            0x54,
            0x26,
            0x54, // AT&T
            0x46,
            0x4f,
            0x52,
            0x4d, // FORM
            0,
            0,
            0,
            88,
            0x44,
            0x4a,
            0x56,
            0x4d, // DJVM
            0x44,
            0x49,
            0x52,
            0x4d, // DIRM
            0,
            0,
            0,
            31,
            dirmFlags,
        );
        expect(isIndirectDjvuHeader(head)).toBe(isIndirect);
    });
});
