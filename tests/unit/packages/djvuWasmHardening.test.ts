import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { createDjvuEngine, type IDjvuEngine } from '@djvu-core/djvuEngine';
import { DJVU_MAX_COMPONENT_BYTES, readDjvuSourceLayout } from '@djvu-core/djvuSourceLayout';

const DJVU_TEST_TIMEOUT_MS = 60_000;

function asciiBytes(text: string): Uint8Array {
    return new TextEncoder().encode(text);
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
    const total = parts.reduce((sum, part) => sum + part.byteLength, 0);
    const out = new Uint8Array(total);
    let offset = 0;
    for (const part of parts) {
        out.set(part, offset);
        offset += part.byteLength;
    }
    return out;
}

function makeChunk(id: string, payload: Uint8Array): Uint8Array {
    const padded = payload.byteLength + (payload.byteLength & 1);
    const out = new Uint8Array(8 + padded);
    out.set(asciiBytes(id), 0);
    new DataView(out.buffer).setUint32(4, payload.byteLength);
    out.set(payload, 8);
    return out;
}

function makeForm(formType: string, chunks: readonly Uint8Array[], includeMagic = true): Uint8Array {
    const body = concatBytes(chunks);
    const prefix = includeMagic ? asciiBytes('AT&T') : new Uint8Array(0);
    const header = new Uint8Array(12);
    header.set(asciiBytes('FORM'), 0);
    new DataView(header.buffer).setUint32(4, 4 + body.byteLength);
    header.set(asciiBytes(formType), 8);
    return concatBytes([prefix, header, body]);
}

function makeInfoChunk(width: number, height: number, dpi = 300): Uint8Array {
    const payload = new Uint8Array(10);
    const view = new DataView(payload.buffer);
    view.setUint16(0, width);
    view.setUint16(2, height);
    payload[4] = 24;
    payload[5] = 0;
    view.setUint16(6, dpi, true);
    payload[8] = 22;
    payload[9] = 1;
    return makeChunk('INFO', payload);
}

function buildMalformedTextZoneTxta(zoneTypes: readonly number[]): Uint8Array {
    const text = asciiBytes('hello');
    const totalBytes = 3 + text.byteLength + 1 + zoneTypes.length * 17;
    const buf = new Uint8Array(totalBytes);
    const view = new DataView(buf.buffer);
    buf[0] = (text.byteLength >>> 16) & 0xff;
    buf[1] = (text.byteLength >>> 8) & 0xff;
    buf[2] = text.byteLength & 0xff;
    buf.set(text, 3);
    let pos = 3 + text.byteLength;
    buf[pos++] = 1;
    for (let i = 0; i < zoneTypes.length; i += 1) {
        const isLast = i === zoneTypes.length - 1;
        buf[pos++] = zoneTypes[i]!;
        view.setUint16(pos, 0x8000);
        pos += 2;
        view.setUint16(pos, 0x8000);
        pos += 2;
        view.setUint16(pos, 0x8000 + 100);
        pos += 2;
        view.setUint16(pos, 0x8000 + 100);
        pos += 2;
        view.setUint16(pos, 0x8000);
        pos += 2;
        buf[pos++] = 0;
        buf[pos++] = 0;
        buf[pos++] = text.byteLength;
        buf[pos++] = 0;
        buf[pos++] = 0;
        buf[pos++] = isLast ? 0 : 1;
    }
    return makeChunk('TXTa', buf);
}

describe('DjVu WASM hardening (memory limits, text zones)', () => {
    let engine: IDjvuEngine;
    let compiledWasmModule: WebAssembly.Module;
    let photoArtBytes: Uint8Array;
    let hugePageBytes: Uint8Array;

    beforeAll(async () => {
        [photoArtBytes, hugePageBytes, compiledWasmModule] = await Promise.all([
            readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu')).then((buf) => new Uint8Array(buf)),
            readFile(resolve('tests/fixtures/djvu/sources/huge-page.djvu')).then((buf) => new Uint8Array(buf)),
            readFile(resolve('public/wasm/evb-djvu.wasm')).then((buf) => WebAssembly.compile(buf)),
        ]);
        engine = createDjvuEngine({
            loadEngine: async () => compiledWasmModule,
        });
    }, DJVU_TEST_TIMEOUT_MS);

    afterAll(() => {
        engine?.dispose();
    });

    describe('Finding 1: byte limits before full allocation', () => {
        it('rejects oversized bundled components in readDjvuSourceLayout before full allocation', async () => {
            const componentOffset = 4_500_000;
            const oversizedFormBody = DJVU_MAX_COMPONENT_BYTES + 1024;
            const totalFileSize = componentOffset + 8 + oversizedFormBody + 64;

            const dirmData = new Uint8Array(3 + 4 + 1);
            dirmData[0] = 0x81;
            new DataView(dirmData.buffer).setUint16(1, 1);
            new DataView(dirmData.buffer).setUint32(3, componentOffset);
            const dirmChunk = makeChunk('DIRM', dirmData);
            const fileHeader = new Uint8Array(16 + dirmChunk.byteLength);
            fileHeader.set(asciiBytes('AT&TFORM'), 0);
            new DataView(fileHeader.buffer).setUint32(8, totalFileSize - 12);
            fileHeader.set(asciiBytes('DJVM'), 12);
            fileHeader.set(dirmChunk, 16);

            const compHeader = new Uint8Array(12);
            compHeader.set(asciiBytes('FORM'), 0);
            new DataView(compHeader.buffer).setUint32(4, oversizedFormBody);
            compHeader.set(asciiBytes('DJVU'), 8);

            const requestedLengths: number[] = [];
            const readRange = vi.fn(async (offset: number, length: number) => {
                requestedLengths.push(length);
                if (length > 4 * 1024 * 1024) {
                    throw new Error(`Oversized readRange should not be called (got ${length})`);
                }
                const out = new Uint8Array(length);
                if (offset < fileHeader.byteLength) {
                    const end = Math.min(fileHeader.byteLength, offset + length);
                    out.set(fileHeader.subarray(offset, end), 0);
                }
                const compStart = Math.max(offset, componentOffset);
                const compEnd = Math.min(offset + length, componentOffset + compHeader.byteLength);
                if (compStart < compEnd) {
                    out.set(compHeader.subarray(compStart - componentOffset, compEnd - componentOffset), compStart - offset);
                }
                return out;
            });

            const layout = await readDjvuSourceLayout({
                fileSize: totalFileSize,
                readRange,
            });
            await expect(
                layout.readComponent({
                    index: 0,
                    name: 'huge.djvu',
                }),
            ).rejects.toThrow(RangeError);
            expect(requestedLengths.every((len) => len <= 4 * 1024 * 1024)).toBe(true);
        });
    });

    describe('Finding 2: malformed text zones reject cleanly without WASM stack overflow', () => {
        it.each([
            {
                label: 'inverted WORD -> LINE hierarchy',
                zoneTypes: [1, 6, 5],
            },
        ])(
            'cleanly rejects $label on both pageHasText and getPageText without trapping WASM',
            async ({ zoneTypes }) => {
                const malformed = makeForm('DJVU', [makeInfoChunk(100, 100, 300), buildMalformedTextZoneTxta(zoneTypes)], true);

                const doc = await engine.openDocument({ initBytes: malformed });
                try {
                    await expect(doc.pageHasText(1)).rejects.toThrow(/corrupt_text|Failed to probe/iu);
                    await expect(doc.getPageText(1, { includeZones: true })).rejects.toThrow(/corrupt_text|Failed to extract/iu);
                    await expect(doc.getPageText(1, { includeZones: false })).rejects.toThrow(/corrupt_text|Failed to extract/iu);
                } finally {
                    doc.close();
                }

                const healthy = await engine.openDocument({ initBytes: photoArtBytes });
                try {
                    const pageInfo = await healthy.getPageInfo(1);
                    expect(pageInfo.width).toBe(640);
                    expect(pageInfo.height).toBe(480);
                } finally {
                    healthy.close();
                }
            },
            DJVU_TEST_TIMEOUT_MS,
        );
    });

    describe('Finding 3: reduced 390px previews stay below the 256 MiB worker recycle threshold', () => {
        it(
            'serves two 390px previews of the 10000x8001 grayscale fixture without exceeding 256 MiB or advancing generation',
            async () => {
                const highWaterBytes = 256 * 1024 * 1024;
                const previewEngine = createDjvuEngine({
                    loadEngine: async () => compiledWasmModule,
                });
                let activeDoc = await previewEngine.openDocument({ initBytes: hugePageBytes });
                try {
                    let firstBytes: Uint8Array | null = null;
                    for (let pass = 0; pass < 2; pass += 1) {
                        const rendered = await activeDoc.renderPage(1, {
                            mode: 'color',
                            pixelFormat: 'rgba',
                            targetWidth: 390,
                            targetHeight: 312,
                        });
                        if (previewEngine.getHeapBytes() > highWaterBytes) {
                            activeDoc.close();
                            previewEngine.dispose();
                            activeDoc = await previewEngine.openDocument({ initBytes: hugePageBytes });
                        }
                        const memory = previewEngine.readMemorySample();
                        expect(rendered.width).toBe(390);
                        expect(rendered.height).toBe(312);
                        expect(rendered.bytes.byteLength).toBe(390 * 312 * 4);
                        expect(memory.peakLinearBytes).toBeLessThanOrEqual(highWaterBytes);
                        expect(memory.retainedLinearBytes).toBeGreaterThan(0);
                        expect(memory.generation).toBe(1);
                        if (firstBytes === null) {
                            firstBytes = rendered.bytes.slice();
                        } else {
                            expect(rendered.bytes).toEqual(firstBytes);
                        }
                    }
                } finally {
                    activeDoc.close();
                    previewEngine.dispose();
                }
            },
            DJVU_TEST_TIMEOUT_MS,
        );
    });
});
