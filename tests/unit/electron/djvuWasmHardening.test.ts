import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { Worker } from 'node:worker_threads';
import esbuild from 'esbuild';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { readDesktopWasmPins } from '../../../scripts/desktopWasmManifest.mjs';
import type { TDjvuEngineWorkerReply, TDjvuEngineWorkerRequest } from '@electron/features/djvu/main/djvuEngineProtocol';
import { createDjvuLibreEngine, type IDjvuLibreEngine, type TDjvuLibreModuleFactory } from '@djvu-core/djvuLibreEngine';
import { encodePbmP4, encodePbmP4Header, encodePgmP5Header, encodePpmP6, encodePpmP6Header } from '@djvu-core/djvuPnm';
import { DJVU_MAX_COMPONENT_BYTES, readDjvuSourceLayout } from '@djvu-core/djvuSourceLayout';

const DJVU_TEST_TIMEOUT_MS = 60_000;

// Real 64x48 grayscale IW44 chunk generated via `c44 -slice 74` (major=0x81, minor=0x02).
const GRAY_IW44_64X48_HEX =
    '004a81020040003000d73ea400d8ff0c512531a83b716987311217cde7bbdd0d1d22540ec56bdce8261ba885812ee8c379798541264c4894d005cd78594dd356584241bef2813bd279a856b6528b2ff36cb53e9447b8ad3bd840c6c9ca16cea85a9066444424228f8c5dd0e1cbb0e9c720804df67c634be978';

function hexToBytes(hex: string): Uint8Array {
    const out = new Uint8Array(hex.length / 2);
    for (let i = 0; i < out.length; i += 1) {
        out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    }
    return out;
}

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

function extractFirstChunkPayload(djvuBytes: Uint8Array, chunkId: string): Uint8Array {
    const view = new DataView(djvuBytes.buffer, djvuBytes.byteOffset, djvuBytes.byteLength);
    let pos = 16;
    while (pos + 8 <= djvuBytes.byteLength) {
        const id = new TextDecoder('ascii').decode(djvuBytes.subarray(pos, pos + 4));
        const len = view.getUint32(pos + 4);
        if (id === chunkId) {
            return djvuBytes.slice(pos + 8, pos + 8 + len);
        }
        pos += 8 + len + (len & 1);
    }
    throw new Error(`Chunk ${chunkId} not found`);
}

function buildMalformedTextZoneTxta(zoneTypes: readonly number[]): Uint8Array {
    const text = asciiBytes('hello');
    const totalBytes = 3 + text.byteLength + 1 + zoneTypes.length * 17;
    const buf = new Uint8Array(totalBytes);
    const view = new DataView(buf.buffer);
    // 24-bit text length
    buf[0] = (text.byteLength >>> 16) & 0xff;
    buf[1] = (text.byteLength >>> 8) & 0xff;
    buf[2] = text.byteLength & 0xff;
    buf.set(text, 3);
    let pos = 3 + text.byteLength;
    buf[pos++] = 1; // Zone::version
    for (let i = 0; i < zoneTypes.length; i += 1) {
        const isLast = i === zoneTypes.length - 1;
        buf[pos++] = zoneTypes[i]!;
        // x, y, width, height relative (for first node: x=0,y=0,w=100,h=100; for children: x=0,y=0,w=100,h=100)
        view.setUint16(pos, 0x8000);
        pos += 2;
        view.setUint16(pos, 0x8000);
        pos += 2;
        view.setUint16(pos, 0x8000 + 100);
        pos += 2;
        view.setUint16(pos, 0x8000 + 100);
        pos += 2;
        // text_start delta = 0
        view.setUint16(pos, 0x8000);
        pos += 2;
        // text_length = 5 (24-bit)
        buf[pos++] = 0;
        buf[pos++] = 0;
        buf[pos++] = text.byteLength;
        // children count = 1 (or 0 for leaf)
        buf[pos++] = 0;
        buf[pos++] = 0;
        buf[pos++] = isLast ? 0 : 1;
    }
    return makeChunk('TXTa', buf);
}

function buildDir0BundledDjvu(
    pages: ReadonlyArray<{
        name: string;
        formBytes: Uint8Array;
    }>,
): Uint8Array {
    // Compute DIR0 payload size: 2 + sum(name.length + 1 + 1 + 4 + 4)
    const dir0BodySize = 2 + pages.reduce((sum, entry) => sum + asciiBytes(entry.name).byteLength + 10, 0);
    const dir0ChunkLen = 8 + dir0BodySize + (dir0BodySize & 1);
    let currentOffset = 16 + dir0ChunkLen;
    const offsets: number[] = [];
    const paddedPages: Uint8Array[] = [];
    for (const page of pages) {
        offsets.push(currentOffset);
        const paddedLen = page.formBytes.byteLength + (page.formBytes.byteLength & 1);
        const padded = new Uint8Array(paddedLen);
        padded.set(page.formBytes, 0);
        paddedPages.push(padded);
        currentOffset += paddedLen;
    }

    const dir0Payload = new Uint8Array(dir0BodySize);
    const dir0View = new DataView(dir0Payload.buffer);
    dir0View.setUint16(0, pages.length);
    let pos = 2;
    for (let i = 0; i < pages.length; i += 1) {
        const nameBytes = asciiBytes(pages[i]!.name);
        dir0Payload.set(nameBytes, pos);
        pos += nameBytes.byteLength;
        dir0Payload[pos++] = 0; // NUL
        dir0Payload[pos++] = 1; // iff_file = true
        dir0View.setUint32(pos, offsets[i]!);
        pos += 4;
        dir0View.setUint32(pos, pages[i]!.formBytes.byteLength);
        pos += 4;
    }
    const dir0Chunk = makeChunk('DIR0', dir0Payload);
    return makeForm('DJVM', [dir0Chunk, ...paddedPages], true);
}

describe('DjVuLibre WASM hardening (memory limits, text zones, legacy formats)', () => {
    let engine: IDjvuLibreEngine;
    let photoArtBytes: Uint8Array;
    let photoArtBg44: Uint8Array;
    let tempDir = '';

    beforeAll(async () => {
        photoArtBytes = new Uint8Array(await readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu')));
        photoArtBg44 = extractFirstChunkPayload(photoArtBytes, 'BG44');
        tempDir = await mkdtemp(join(tmpdir(), 'djvu-wasm-hardening-'));
        engine = createDjvuLibreEngine({
            loadEngine: async () => {
                const [imported, wasmBytes] = await Promise.all([
                    import(pathToFileURL(resolve(process.cwd(), 'public/wasm/evb-djvulibre.mjs')).href) as Promise<{
                        default: TDjvuLibreModuleFactory;
                    }>,
                    readFile(resolve(process.cwd(), 'public/wasm/evb-djvulibre.wasm')),
                ]);
                return {
                    factory: imported.default,
                    module: await WebAssembly.compile(wasmBytes),
                };
            },
        });
    }, DJVU_TEST_TIMEOUT_MS);

    afterAll(async () => {
        engine?.dispose();
        if (tempDir) {
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    describe('Finding 1: byte limits, pre-decode raster checks, and dictionary cache eviction', () => {
        it('rejects oversized bundled components in readDjvuSourceLayout before full allocation', async () => {
            const componentOffset = 4_500_000;
            const oversizedFormBody = DJVU_MAX_COMPONENT_BYTES + 1024;
            const totalFileSize = componentOffset + 8 + oversizedFormBody + 64;

            // Minimal bundled DIRM with 1 component at componentOffset.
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

                // Confirm the shared WASM instance did not trap and still renders valid documents.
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

    describe('Desktop worker end-to-end (djvuEngineWorker.ts)', () => {
        let workerPath = '';
        let workerWasmModule: WebAssembly.Module;

        beforeAll(async () => {
            workerPath = join(tempDir, 'djvuEngineWorker.mjs');
            const [, wasmBytes] = await Promise.all([
                esbuild.build({
                    entryPoints: [resolve('electron/features/djvu/main/djvuEngineWorker.ts')],
                    bundle: true,
                    platform: 'node',
                    format: 'esm',
                    define: { __EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(process.cwd())) },
                    outfile: workerPath,
                }),
                readFile(resolve('public/wasm/evb-djvulibre.wasm')),
            ]);
            workerWasmModule = await WebAssembly.compile(wasmBytes);
        }, DJVU_TEST_TIMEOUT_MS);

        type TDjvuWorkerRequestPayload = TDjvuEngineWorkerRequest extends infer T
            ? T extends TDjvuEngineWorkerRequest
                ? Omit<T, 'id'>
                : never
            : never;

        async function withDesktopWorker<T>(
            run: (send: <TRes = unknown>(req: TDjvuWorkerRequestPayload) => Promise<TRes>) => Promise<T>,
        ): Promise<T> {
            const worker = new Worker(workerPath, {
                workerData: { engineDir: resolve('public/wasm'), wasmModule: workerWasmModule },
            });
            let nextId = 1;
            const pending = new Map<
                number,
                {
                    resolve: (value: unknown) => void;
                    reject: (error: Error) => void;
                }
            >();
            worker.on('message', (reply: TDjvuEngineWorkerReply) => {
                const entry = pending.get(reply.id);
                if (!entry) {
                    return;
                }
                pending.delete(reply.id);
                if (reply.ok) {
                    entry.resolve(reply.result);
                } else {
                    const err = reply.errorName === 'RangeError' ? new RangeError(reply.error) : new Error(reply.error);
                    if (reply.errorName) {
                        err.name = reply.errorName;
                    }
                    entry.reject(err);
                }
            });
            const send = <TRes = unknown>(req: TDjvuWorkerRequestPayload) =>
                new Promise<TRes>((resolvePromise, rejectPromise) => {
                    const id = nextId++;
                    pending.set(id, {
                        resolve: (value) => resolvePromise(value as TRes),
                        reject: rejectPromise,
                    });
                    worker.postMessage({
                        ...req,
                        id,
                    });
                });
            try {
                return await run(send);
            } finally {
                await worker.terminate();
            }
        }

        it(
            'opens, queries page sizes, and renders FORM:BM44, FORM:PM44, and FORM:DJVM+DIR0 files via the desktop worker',
            async () => {
                // BM44 with an ANTa chunk preceding BM44 exercises the worker's getPageInfo fallback path.
                const bm44Path = join(tempDir, 'legacy-gray.djvu');
                const bm44Bytes = makeForm(
                    'BM44',
                    [makeChunk('ANTa', asciiBytes('(metadata (Title "Legacy BM44"))')), makeChunk('BM44', hexToBytes(GRAY_IW44_64X48_HEX))],
                    true,
                );
                await writeFile(bm44Path, bm44Bytes);

                const pm44Path = join(tempDir, 'legacy-color.djvu');
                const pm44Bytes = makeForm('PM44', [makeChunk('PM44', photoArtBg44)], true);
                await writeFile(pm44Path, pm44Bytes);

                const dir0Path = join(tempDir, 'legacy-dir0.djvu');
                const dir0Bytes = buildDir0BundledDjvu([
                    {
                        name: 'p1.djvu',
                        formBytes: makeForm(
                            'DJVU',
                            [
                                makeInfoChunk(64, 48, 200),
                                makeChunk('NDIR', asciiBytes('p1.djvu\np2.pm44\n')),
                                makeChunk('BG44', hexToBytes(GRAY_IW44_64X48_HEX)),
                            ],
                            false,
                        ),
                    },
                    {
                        name: 'p2.pm44',
                        formBytes: makeForm('PM44', [makeChunk('PM44', photoArtBg44)], false),
                    },
                ]);
                await writeFile(dir0Path, dir0Bytes);

                await withDesktopWorker(async (send) => {
                    const bm44Doc = await send<{
                        pageCount: number;
                        sourceDpi: number;
                    }>({
                        type: 'getDocInfo',
                        djvuPath: bm44Path,
                    });
                    expect(bm44Doc.pageCount).toBe(1);
                    expect(bm44Doc.sourceDpi).toBe(100);
                    expect(
                        await send({
                            type: 'getPageSizes',
                            djvuPath: bm44Path,
                        }),
                    ).toEqual([
                        {
                            width: 64,
                            height: 48,
                            dpi: 100,
                        },
                    ]);
                    const bm44Out = join(tempDir, 'bm44.ppm');
                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: bm44Path,
                            pageNumber: 1,
                            outputPath: bm44Out,
                            options: { format: 'ppm' },
                        }),
                    ).toEqual({
                        width: 64,
                        height: 48,
                        present: true,
                    });

                    const pm44Doc = await send<{
                        pageCount: number;
                        sourceDpi: number;
                    }>({
                        type: 'getDocInfo',
                        djvuPath: pm44Path,
                    });
                    expect(pm44Doc.pageCount).toBe(1);
                    expect(pm44Doc.sourceDpi).toBe(100);
                    expect(
                        await send({
                            type: 'getPageSizes',
                            djvuPath: pm44Path,
                        }),
                    ).toEqual([
                        {
                            width: 640,
                            height: 480,
                            dpi: 100,
                        },
                    ]);
                    const pm44Out = join(tempDir, 'pm44.ppm');
                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: pm44Path,
                            pageNumber: 1,
                            outputPath: pm44Out,
                            options: { format: 'ppm' },
                        }),
                    ).toEqual({
                        width: 640,
                        height: 480,
                        present: true,
                    });

                    const dir0Doc = await send<{
                        pageCount: number;
                        docType: string;
                        sourceDpi: number;
                    }>({
                        type: 'getDocInfo',
                        djvuPath: dir0Path,
                    });
                    expect(dir0Doc.docType).toBe('old-bundled');
                    expect(dir0Doc.pageCount).toBe(2);
                    expect(dir0Doc.sourceDpi).toBe(200);
                    expect(
                        await send({
                            type: 'getPageSizes',
                            djvuPath: dir0Path,
                        }),
                    ).toEqual([
                        {
                            width: 64,
                            height: 48,
                            dpi: 200,
                        },
                        {
                            width: 640,
                            height: 480,
                            dpi: 100,
                        },
                    ]);
                    const dir0Out2 = join(tempDir, 'dir0-p2.ppm');
                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: dir0Path,
                            pageNumber: 2,
                            outputPath: dir0Out2,
                            options: { format: 'ppm' },
                        }),
                    ).toEqual({
                        width: 640,
                        height: 480,
                        present: true,
                    });
                });
            },
            DJVU_TEST_TIMEOUT_MS,
        );

        it(
            'writes byte-identical P4, P5, and P6 Netpbm files for odd widths and missing-layer white fills',
            async () => {
                const oddWidth = 13;
                const oddHeight = 7;
                const photoPath = resolve('tests/fixtures/djvu/sources/photo-art.djvu');
                const layeredPath = resolve('tests/fixtures/djvu/sources/layered.djvu');
                const layeredBytes = new Uint8Array(await readFile(layeredPath));

                const layeredDoc = await engine.openDocument({ initBytes: layeredBytes });
                let expectedPpm!: Uint8Array;
                let expectedPbm!: Uint8Array;
                let expectedPgm!: Uint8Array;
                try {
                    const rgb = await layeredDoc.renderPage(1, {
                        mode: 'color',
                        pixelFormat: 'rgb',
                        targetWidth: oddWidth,
                        targetHeight: oddHeight,
                    });
                    expect(rgb.present).toBe(true);
                    expectedPpm = encodePpmP6(oddWidth, oddHeight, rgb.bytes);

                    const pbm = await layeredDoc.renderPage(1, {
                        mode: 'mask',
                        pixelFormat: 'pbm',
                        targetWidth: oddWidth,
                        targetHeight: oddHeight,
                    });
                    expect(pbm.present).toBe(true);
                    expect(pbm.bytes.byteLength).toBe(Math.ceil(oddWidth / 8) * oddHeight);
                    expectedPbm = encodePbmP4(oddWidth, oddHeight, pbm.bytes);

                    const pgmHeader = encodePgmP5Header(oddWidth, oddHeight);
                    expectedPgm = new Uint8Array(pgmHeader.byteLength + oddWidth * oddHeight);
                    expectedPgm.set(pgmHeader, 0);
                    for (let i = 0; i < oddWidth * oddHeight; i += 1) {
                        const r = rgb.bytes[i * 3] ?? 255;
                        const g = rgb.bytes[i * 3 + 1] ?? 255;
                        const b = rgb.bytes[i * 3 + 2] ?? 255;
                        expectedPgm[pgmHeader.byteLength + i] = (5 * r + 9 * g + 2 * b) >> 4;
                    }
                } finally {
                    layeredDoc.close();
                }

                await withDesktopWorker(async (send) => {
                    const ppmOut = join(tempDir, 'odd-present.ppm');
                    const pbmOut = join(tempDir, 'odd-present.pbm');
                    const pgmOut = join(tempDir, 'odd-present.pgm');

                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: layeredPath,
                            pageNumber: 1,
                            outputPath: ppmOut,
                            options: {
                                format: 'ppm',
                                mode: 'color',
                                targetWidthPx: oddWidth,
                                targetHeightPx: oddHeight,
                            },
                        }),
                    ).toEqual({
                        width: oddWidth,
                        height: oddHeight,
                        present: true,
                    });
                    expect(Buffer.from(await readFile(ppmOut)).equals(Buffer.from(expectedPpm))).toBe(true);

                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: layeredPath,
                            pageNumber: 1,
                            outputPath: pbmOut,
                            options: {
                                format: 'pbm',
                                mode: 'mask',
                                targetWidthPx: oddWidth,
                                targetHeightPx: oddHeight,
                            },
                        }),
                    ).toEqual({
                        width: oddWidth,
                        height: oddHeight,
                        present: true,
                    });
                    expect(Buffer.from(await readFile(pbmOut)).equals(Buffer.from(expectedPbm))).toBe(true);

                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: layeredPath,
                            pageNumber: 1,
                            outputPath: pgmOut,
                            options: {
                                format: 'pgm',
                                mode: 'color',
                                targetWidthPx: oddWidth,
                                targetHeightPx: oddHeight,
                            },
                        }),
                    ).toEqual({
                        width: oddWidth,
                        height: oddHeight,
                        present: true,
                    });
                    expect(Buffer.from(await readFile(pgmOut)).equals(Buffer.from(expectedPgm))).toBe(true);

                    // photo-art.djvu has no foreground/mask layer: rendering mode='mask' exercises
                    // missing-image white fills across P4 (zeros), P5 (0xff), and P6 (0xff).
                    const missingPbmOut = join(tempDir, 'odd-missing.pbm');
                    const missingPgmOut = join(tempDir, 'odd-missing.pgm');
                    const missingPpmOut = join(tempDir, 'odd-missing.ppm');

                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: photoPath,
                            pageNumber: 1,
                            outputPath: missingPbmOut,
                            options: {
                                format: 'pbm',
                                mode: 'mask',
                                targetWidthPx: oddWidth,
                                targetHeightPx: oddHeight,
                            },
                        }),
                    ).toEqual({
                        width: oddWidth,
                        height: oddHeight,
                        present: false,
                    });
                    expect(
                        Buffer.from(await readFile(missingPbmOut)).equals(
                            Buffer.from(
                                concatBytes([encodePbmP4Header(oddWidth, oddHeight), new Uint8Array(Math.ceil(oddWidth / 8) * oddHeight)]),
                            ),
                        ),
                    ).toBe(true);

                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: photoPath,
                            pageNumber: 1,
                            outputPath: missingPgmOut,
                            options: {
                                format: 'pgm',
                                mode: 'mask',
                                targetWidthPx: oddWidth,
                                targetHeightPx: oddHeight,
                            },
                        }),
                    ).toEqual({
                        width: oddWidth,
                        height: oddHeight,
                        present: false,
                    });
                    expect(
                        Buffer.from(await readFile(missingPgmOut)).equals(
                            Buffer.from(
                                concatBytes([encodePgmP5Header(oddWidth, oddHeight), new Uint8Array(oddWidth * oddHeight).fill(255)]),
                            ),
                        ),
                    ).toBe(true);

                    expect(
                        await send({
                            type: 'renderPageToFile',
                            djvuPath: photoPath,
                            pageNumber: 1,
                            outputPath: missingPpmOut,
                            options: {
                                format: 'ppm',
                                mode: 'mask',
                                targetWidthPx: oddWidth,
                                targetHeightPx: oddHeight,
                            },
                        }),
                    ).toEqual({
                        width: oddWidth,
                        height: oddHeight,
                        present: false,
                    });
                    expect(
                        Buffer.from(await readFile(missingPpmOut)).equals(
                            Buffer.from(
                                concatBytes([encodePpmP6Header(oddWidth, oddHeight), new Uint8Array(oddWidth * oddHeight * 3).fill(255)]),
                            ),
                        ),
                    ).toBe(true);
                });
            },
            DJVU_TEST_TIMEOUT_MS,
        );
    });
});
