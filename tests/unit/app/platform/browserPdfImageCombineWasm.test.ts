import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { PDFDocument } from 'pdf-lib';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { encodeMultiPageTiffHeader } from '@pdf-core/tiffEncoding';
import { PDF_IMAGE_COMBINE_HOST_ABI_VERSION } from '@contracts/pdfImageCombineHostAbi';

const NativeWebAssembly = WebAssembly;
const wasmGlobalMockBase = { Memory: NativeWebAssembly.Memory };
const loggerWarn = vi.hoisted(() => vi.fn());

vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { warn: loggerWarn } }));

function createFetchMock() {
    return vi.fn(async () => new Response(new ArrayBuffer(8)));
}

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

async function stubSuccessfulImageCombineWasmFetch() {
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm'));
    const fetchMock = vi.fn(async () => new Response(toArrayBuffer(wasmBytes)));
    vi.stubGlobal('fetch', fetchMock);
    return fetchMock;
}

function createPngBytes(width: number, height: number, fillByte: number) {
    const crcTable = new Uint32Array(256);
    for (let index = 0; index < 256; index += 1) {
        let value = index;
        for (let bit = 0; bit < 8; bit += 1) {
            value = (value & 1) !== 0 ? 0xedb8_8320 ^ (value >>> 1) : value >>> 1;
        }
        crcTable[index] = value >>> 0;
    }
    const crc32 = (chunk: Uint8Array) => {
        let crc = 0xffff_ffff;
        for (const byte of chunk) {
            crc = crcTable[(crc ^ byte) & 0xff]! ^ (crc >>> 8);
        }
        return (crc ^ 0xffff_ffff) >>> 0;
    };
    const makeChunk = (type: string, data: Uint8Array) => {
        const chunk = new Uint8Array(12 + data.byteLength);
        const view = new DataView(chunk.buffer);
        view.setUint32(0, data.byteLength, false);
        for (let index = 0; index < 4; index += 1) {
            chunk[4 + index] = type.charCodeAt(index);
        }
        chunk.set(data, 8);
        view.setUint32(8 + data.byteLength, crc32(chunk.subarray(4, 8 + data.byteLength)), false);
        return chunk;
    };
    const ihdr = new Uint8Array(13);
    const ihdrView = new DataView(ihdr.buffer);
    ihdrView.setUint32(0, width, false);
    ihdrView.setUint32(4, height, false);
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB
    const raw = new Uint8Array(height * (1 + width * 3));
    for (let y = 0; y < height; y += 1) {
        const rowStart = y * (1 + width * 3);
        raw[rowStart] = 0;
        raw.fill(fillByte, rowStart + 1, rowStart + 1 + width * 3);
    }
    const signature = Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a);
    const chunks = [
        signature,
        makeChunk('IHDR', ihdr),
        makeChunk('IDAT', new Uint8Array(deflateSync(raw))),
        makeChunk('IEND', new Uint8Array()),
    ];
    const totalLength = chunks.reduce((sum, part) => sum + part.byteLength, 0);
    const png = new Uint8Array(totalLength);
    let offset = 0;
    for (const part of chunks) {
        png.set(part, offset);
        offset += part.byteLength;
    }
    return png;
}

function createWebpHeaderBytes(width: number, height: number) {
    // Animated VP8X WebP header: exercises the browser OffscreenCanvas fallback path
    // (static VP8/VP8L WebPs decode directly in WASM without Canvas).
    const bytes = new Uint8Array(30);
    bytes.set(new TextEncoder().encode('RIFF'), 0);
    const view = new DataView(bytes.buffer);
    view.setUint32(4, bytes.byteLength - 8, true);
    bytes.set(new TextEncoder().encode('WEBPVP8X'), 8);
    view.setUint32(16, 10, true);
    bytes[20] = 0x02; // animation flag -> browser fallback
    const wMinus1 = width - 1;
    const hMinus1 = height - 1;
    bytes[24] = wMinus1 & 0xff;
    bytes[25] = (wMinus1 >> 8) & 0xff;
    bytes[26] = (wMinus1 >> 16) & 0xff;
    bytes[27] = hMinus1 & 0xff;
    bytes[28] = (hMinus1 >> 8) & 0xff;
    bytes[29] = (hMinus1 >> 16) & 0xff;
    return bytes;
}

function createPgmBytes(value: number) {
    const header = new TextEncoder().encode('P5\n1 1\n255\n');
    const bytes = new Uint8Array(header.byteLength + 1);
    bytes.set(header);
    bytes[header.byteLength] = value;
    return bytes;
}

function createNetpbmBytes(channels: 1 | 3, width: number, height: number, pixel: (x: number, y: number, channel: number) => number) {
    const header = new TextEncoder().encode(`${channels === 1 ? 'P5' : 'P6'}\n${width} ${height}\n255\n`);
    const bytes = new Uint8Array(header.byteLength + width * height * channels);
    bytes.set(header);
    let offset = header.byteLength;
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            for (let channel = 0; channel < channels; channel += 1) {
                bytes[offset++] = pixel(x, y, channel);
            }
        }
    }
    return bytes;
}

// A smooth, lightly textured photograph: JPEG keeps it smaller than Flate.
function photo(x: number, y: number, channel: number) {
    const grain = ((x * 7_919) ^ (y * 104_729) ^ (channel * 1_299_709)) & 15;
    return Math.round(128 + 70 * Math.sin(x / 9) * Math.cos(y / 13) + channel * 12 + grain - 8);
}

async function runBrowserPdfCombineWorker(
    inputs: Array<{
        fileName: string;
        data: Uint8Array;
    }>,
    wasmImagePreprocessing?: Record<string, unknown>,
    imagePageWidthPoints?: number,
) {
    let messageListener: ((event: MessageEvent<unknown>) => void | Promise<void>) | undefined;
    const postedMessages: unknown[] = [];
    vi.stubGlobal('self', {
        addEventListener: vi.fn((_type: string, listener: (event: MessageEvent<unknown>) => void | Promise<void>) => {
            messageListener = listener;
        }),
        postMessage: vi.fn((message: unknown) => {
            postedMessages.push(message);
        }),
    });
    await import('@app/platform/browser-api/browserPdfCombine.worker');
    if (!messageListener) {
        throw new Error('Browser PDF combine worker did not register its message listener');
    }
    await messageListener({
        data: {
            id: 1,
            type: 'combinePdfs',
            payload: {
                inputs,
                ...(wasmImagePreprocessing ? { wasmImagePreprocessing } : {}),
                ...(imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints }),
            },
        },
    } as MessageEvent<unknown>);
    return postedMessages.at(-1);
}

function createWasmExportsMock(
    options: {
        allocReturnsZero?: boolean;
        allocThrows?: boolean;
        buildResultCode?: number;
        output?: Uint8Array;
        reportedOutputLength?: number;
        errorText?: string;
    } = {},
) {
    const memory = new NativeWebAssembly.Memory({ initial: 1 });
    const output = options.output ?? new Uint8Array([0x25, 0x50, 0x44, 0x46]);
    let cursor = 1024;
    let capturedRequest = new Uint8Array();
    let outputPointer = 0;
    let errorPointer = 0;
    let liveAllocation: {
        pointer: number;
        byteLength: number;
    } | null = null;
    let nextAllocationPointer: number | null = null;
    const error = new TextEncoder().encode(options.errorText ?? 'wasm failed');
    const free = vi.fn((pointer: number, byteLength: number) => {
        if (liveAllocation?.pointer === pointer && liveAllocation.byteLength === byteLength) {
            liveAllocation = null;
        }
    });
    const buildPdf = vi.fn((requestPointer: number, requestLength: number) => {
        capturedRequest = new Uint8Array(memory.buffer, requestPointer, requestLength).slice();
        if (options.buildResultCode && options.buildResultCode !== 0) {
            errorPointer = cursor;
            cursor += error.byteLength + 16;
            new Uint8Array(memory.buffer, errorPointer, error.byteLength).set(error);
            return options.buildResultCode;
        }

        outputPointer = cursor;
        cursor += output.byteLength + 16;
        new Uint8Array(memory.buffer, outputPointer, output.byteLength).set(output);
        return 0;
    });

    const alloc = vi.fn((len: number) => {
        if (options.allocThrows) {
            throw new NativeWebAssembly.RuntimeError('alloc failed');
        }
        if (options.allocReturnsZero || liveAllocation !== null) {
            return 0;
        }
        const pointer = nextAllocationPointer ?? cursor;
        nextAllocationPointer = null;
        if (pointer === cursor) {
            cursor += len + 16;
        }
        liveAllocation = {
            pointer,
            byteLength: len,
        };
        return pointer;
    });

    return {
        alloc,
        capturedRequest: () => capturedRequest,
        exports: {
            memory,
            evb_wasm_request_allocation_abi_version: vi.fn(() => 1),
            evb_pdf_image_combine_alloc: alloc,
            evb_pdf_image_combine_free: free,
            evb_pdf_image_combine_build_pdf: buildPdf,
            evb_pdf_image_combine_host_abi_version: vi.fn(() => PDF_IMAGE_COMBINE_HOST_ABI_VERSION),
            evb_pdf_image_combine_build_pdf_host: vi.fn((_pointer: number, _length: number) => -1),
            evb_pdf_image_combine_output_ptr: vi.fn(() => outputPointer),
            evb_pdf_image_combine_output_len: vi.fn(() => options.reportedOutputLength ?? output.byteLength),
            evb_pdf_image_combine_error_ptr: vi.fn(() => errorPointer),
            evb_pdf_image_combine_error_len: vi.fn(() => error.byteLength),
        },
        free,
        setNextAllocationPointer(pointer: number) {
            nextAllocationPointer = pointer;
        },
    };
}

describe('tryCombineImageInputsWithWasm', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        vi.unstubAllGlobals();
        vi.stubGlobal('location', { href: 'https://viewer.test/electron' });
    });

    it.each([
        ['RGB', 3, 'page.ppm'],
        ['gray', 1, 'page.pgm'],
    ] as const)('writes Optimize %s pages as JPEG or Flate, whichever desktop would keep', async (_label, channels, fileName) => {
        await stubSuccessfulImageCombineWasmFetch();
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const pageSize = {
            widthPoints: 48,
            heightPoints: 48,
        };
        const combine = (data: Uint8Array) =>
            tryCombineImageInputsWithWasm([], {
                pageSpecs: [
                    {
                        kind: 'image-jpeg-with-flate-fallback',
                        pageSize,
                        jpegQuality: 82,
                        image: {
                            fileName,
                            data,
                        },
                    },
                ],
            });

        const photograph = await combine(createNetpbmBytes(channels, 128, 128, photo));
        const flat = await combine(createNetpbmBytes(channels, 128, 128, () => 200));

        for (const [outcome, isJpeg] of [
            [photograph, true],
            [flat, false],
        ] as const) {
            if (outcome.status !== 'success') {
                throw new Error(`Expected PDF bytes, got ${outcome.status}`);
            }
            expect(Buffer.from(outcome.data).toString('latin1').includes('/DCTDecode')).toBe(isJpeg);
            expect((await PDFDocument.load(outcome.data)).getPage(0).getSize()).toEqual({
                width: 48,
                height: 48,
            });
        }
    });

    it('writes an Optimize black-and-white page as one bilevel image', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const square = createNetpbmBytes(1, 96, 96, (x, y) => (x >= 24 && x < 72 && y >= 24 && y < 72 ? 20 : 235));

        const outcome = await tryCombineImageInputsWithWasm([], {
            jpegQuality: 82,
            ppiCap: 300,
            pageSpecs: [
                {
                    kind: 'image-bw',
                    pageSize: {
                        widthPoints: 72,
                        heightPoints: 72,
                    },
                    image: {
                        fileName: 'page.pgm',
                        data: square,
                    },
                },
            ],
        });

        if (outcome.status !== 'success') {
            throw new Error(`Expected PDF bytes, got ${outcome.status}`);
        }
        const text = Buffer.from(outcome.data).toString('latin1');
        expect(text).toContain('/BitsPerComponent 1');
        expect(text).toContain('/Width 96');
        expect((await PDFDocument.load(outcome.data)).getPage(0).getSize()).toEqual({
            width: 72,
            height: 72,
        });
    });

    it('builds Scan Cleanup pages from the desktop manifest lines and named planes', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const page = createNetpbmBytes(1, 96, 96, (x, y) => (x >= 24 && x < 72 && y >= 24 && y < 72 ? 20 : 235));
        const bilevel = new Uint8Array([...new TextEncoder().encode('P4\n8 1\n'), 0x80]);

        const outcome = await tryCombineImageInputsWithWasm(
            [
                {
                    fileName: 'p1-0.pbm',
                    data: bilevel,
                },
                {
                    fileName: 'p2-0.pgm',
                    data: page,
                },
                {
                    fileName: 'p3-0.pbm',
                    data: new Uint8Array([...new TextEncoder().encode('P4\n16 2\n'), 0x80, 0x01, 0x40, 0x02]),
                },
            ],
            {
                compactManifestLines: [
                    'image-bilevel\t72.000000\t36.000000\tp1-0.pbm',
                    'image-jpeg\t72.000000\t72.000000\t85\tp2-0.pgm\t0.000000\t0.000000\t36.000000\t36.000000',
                    'image\t72.000000\t36.000000\tp3-0.pbm\t7.000000\t11.000000\t48.000000\t6.000000',
                    'layered-jpeg\t72\t72\t85\tp2-0.pgm\tp3-0.pbm\t8\t9\t50\t40',
                    'soft-layered-jpeg\t72\t72\t85\tp2-0.pgm\tp2-0.pgm\t9\t10\t51\t41',
                ],
            },
        );

        if (outcome.status !== 'success') {
            throw new Error(`Expected PDF bytes, got ${outcome.status}`);
        }
        const text = Buffer.from(outcome.data).toString('latin1');
        expect(text).toContain('/BitsPerComponent 1');
        expect(text).toContain('/Width 16 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 1');
        expect(text).toContain('48.0000 0 0 6.0000 7.0000 11.0000 cm');
        expect(text.split('50.0000 0 0 40.0000 8.0000 9.0000 cm')).toHaveLength(3);
        expect(text.split('51.0000 0 0 41.0000 9.0000 10.0000 cm')).toHaveLength(3);
        const pdf = await PDFDocument.load(outcome.data);
        expect(pdf.getPages().map((pdfPage) => pdfPage.getSize())).toEqual([
            {
                width: 72,
                height: 36,
            },
            {
                width: 72,
                height: 72,
            },
            {
                width: 72,
                height: 36,
            },
            { width: 72, height: 72 },
            { width: 72, height: 72 },
        ]);
    });

    it('keeps the Optimize kinds to the renders desktop gives them', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const pageSize = {
            widthPoints: 72,
            heightPoints: 72,
        };
        const rgb = {
            fileName: 'page.ppm',
            data: createNetpbmBytes(3, 8, 8, () => 128),
        };

        await expect(
            tryCombineImageInputsWithWasm([], {
                pageSpecs: [
                    {
                        kind: 'image-bw',
                        pageSize,
                        image: rgb,
                    },
                ],
            }),
        ).resolves.toEqual({ status: 'unsupported' });
        await expect(
            tryCombineImageInputsWithWasm([], {
                pageSpecs: [
                    {
                        kind: 'image-jpeg-with-flate-fallback',
                        pageSize,
                        jpegQuality: 60,
                        image: {
                            fileName: 'page.png',
                            data: new Uint8Array(8),
                        },
                    },
                ],
            }),
        ).resolves.toEqual({ status: 'unsupported' });
        // A misnamed render still reaches the engine, which checks its bytes.
        await expect(
            tryCombineImageInputsWithWasm([], {
                pageSpecs: [
                    {
                        kind: 'image-bw',
                        pageSize,
                        image: {
                            ...rgb,
                            fileName: 'page.pgm',
                        },
                    },
                ],
            }),
        ).resolves.toMatchObject({
            status: 'fatal',
            error: { message: expect.stringContaining('binary Netpbm render') },
        });
    });

    it('combines a browser-exported multi-page RGBA TIFF back into an ordered PDF', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        const pages = [
            {
                width: 2,
                height: 1,
                dataLength: 8,
                dpiX: 144,
                dpiY: 144,
            },
            {
                width: 1,
                height: 2,
                dataLength: 8,
                dpiX: 72,
                dpiY: 72,
            },
        ];
        const { header, firstDataOffset, totalByteLength } = encodeMultiPageTiffHeader(pages);
        const tiff = new Uint8Array(totalByteLength);
        tiff.set(header);
        tiff.set(Uint8Array.of(220, 30, 40, 255, 20, 180, 50, 255), firstDataOffset);
        tiff.set(Uint8Array.of(60, 60, 60, 255, 200, 200, 200, 255), firstDataOffset + 8);

        const response = await runBrowserPdfCombineWorker([
            {
                fileName: 'exported.tif',
                data: tiff,
            },
        ]);

        expect(response).toMatchObject({
            id: 1,
            type: 'combinePdfs',
            ok: true,
        });
        if (!response || typeof response !== 'object' || !('data' in response) || !(response.data instanceof Uint8Array)) {
            throw new Error('Expected the browser combine worker to return PDF bytes for exported RGBA TIFF');
        }
        const combined = await PDFDocument.load(response.data);
        expect(combined.getPages().map((page) => page.getSize())).toEqual([
            {
                width: 1,
                height: 0.5,
            },
            {
                width: 1,
                height: 2,
            },
        ]);
        expect(fetchMock).toHaveBeenCalledOnce();
    });

    it('combines JP2 and grayscale pages through real WASM without re-encoding the JP2', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const jp2 = new Uint8Array(
            Buffer.from((await readFile(join(process.cwd(), 'tests/fixtures/electron/jp2-rgb-scan.jp2.b64'), 'utf8')).trim(), 'base64'),
        );
        const response = await runBrowserPdfCombineWorker([
            {
                fileName: 'scan.JP2',
                data: jp2,
            },
            {
                fileName: 'gray.pgm',
                data: createPgmBytes(80),
            },
        ]);
        expect(response).toMatchObject({ ok: true });
        if (!response || typeof response !== 'object' || !('data' in response) || !(response.data instanceof Uint8Array)) {
            throw new Error('Expected JP2 PDF bytes');
        }
        const combined = await PDFDocument.load(response.data);
        expect(combined.getPages().map((page) => page.getSize())).toEqual([
            {
                width: 64,
                height: 40,
            },
            {
                width: 1,
                height: 1,
            },
        ]);
        expect(Buffer.from(response.data).includes(Buffer.from(jp2))).toBe(true);
    });

    it('rejects malformed and oversized JP2 headers before decoding', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        const jp2 = new Uint8Array(
            Buffer.from((await readFile(join(process.cwd(), 'tests/fixtures/electron/jp2-rgb-scan.jp2.b64'), 'utf8')).trim(), 'base64'),
        );
        const oversized = jp2.slice();
        const header = Buffer.from(oversized).indexOf('ihdr');
        new DataView(oversized.buffer).setUint32(header + 4, 100_000, false);
        new DataView(oversized.buffer).setUint32(header + 8, 100_000, false);
        for (const data of [jp2.slice(0, header + 8), oversized]) {
            vi.resetModules();
            const response = await runBrowserPdfCombineWorker([
                {
                    fileName: 'scan.jp2',
                    data,
                },
            ]);
            expect(response).toMatchObject({
                ok: false,
                error: expect.any(String),
            });
            expect(response).not.toHaveProperty('data');
        }
        expect(fetchMock).not.toHaveBeenCalled();
    });

    it('returns a worker decode error without loading WASM for malformed TIFF input', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        const tiff = Uint8Array.of(1, 2, 3);
        const sourceSnapshot = tiff.slice();

        const response = await runBrowserPdfCombineWorker([
            {
                fileName: 'malformed.tiff',
                data: tiff,
            },
        ]);

        expect(response).toMatchObject({
            id: 1,
            ok: false,
            error: expect.any(String),
        });
        expect(response).not.toHaveProperty('data');
        expect(fetchMock).not.toHaveBeenCalled();
        expect(tiff).toEqual(sourceSnapshot);
    });

    it('surfaces invalid image decode failures cleanly and closes decoded bitmaps on failure', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        let closedBitmaps = 0;
        vi.stubGlobal(
            'createImageBitmap',
            vi.fn(async () => ({
                width: 2,
                height: 1,
                close: () => {
                    closedBitmaps += 1;
                },
            })),
        );
        class FailingOffscreenCanvas {
            public getContext() {
                return {
                    drawImage: () => {
                        throw new Error('canvas draw failed');
                    },
                };
            }
        }
        vi.stubGlobal('OffscreenCanvas', FailingOffscreenCanvas);

        const decodeFailure = await runBrowserPdfCombineWorker([
            {
                fileName: 'broken.webp',
                data: createWebpHeaderBytes(2, 1),
            },
        ]);
        expect(decodeFailure).toMatchObject({
            id: 1,
            ok: false,
            error: 'canvas draw failed',
        });
        expect(decodeFailure).not.toHaveProperty('data');
        expect(closedBitmaps).toBe(1);

        vi.resetModules();
        const headerFailure = await runBrowserPdfCombineWorker([
            {
                fileName: 'valid.png',
                data: createPngBytes(2, 1, 0x40),
            },
            {
                fileName: 'corrupt.gif',
                data: Uint8Array.of(0x00, 0x01, 0x02),
            },
        ]);
        expect(headerFailure).toMatchObject({
            id: 1,
            ok: false,
            error: 'ERR_BROWSER_PDF_COMBINE_UNREADABLE_IMAGE_HEADER:corrupt.gif',
        });
        expect(headerFailure).not.toHaveProperty('data');
        expect(fetchMock).not.toHaveBeenCalled();
    });

    it('stops before WASM allocation when admission is canceled after module loading', async () => {
        const wasmMock = createWasmExportsMock();
        const admission = Promise.withResolvers<{ instance: { exports: object } }>();
        const instantiateMock = vi.fn(() => admission.promise);
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: instantiateMock,
        });
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const controller = new AbortController();
        const combining = tryCombineImageInputsWithWasm(
            [
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ],
            undefined,
            controller.signal,
        );

        await vi.waitFor(() => expect(instantiateMock).toHaveBeenCalledOnce());
        controller.abort();
        admission.resolve({ instance: { exports: wasmMock.exports } });

        await expect(combining).rejects.toMatchObject({ name: 'AbortError' });
        expect(wasmMock.alloc).not.toHaveBeenCalled();
        expect(wasmMock.exports.evb_pdf_image_combine_build_pdf).not.toHaveBeenCalled();
    });

    it('reports a cached module with an incompatible allocation ABI as unavailable', async () => {
        const wasmMock = createWasmExportsMock();
        wasmMock.exports.evb_wasm_request_allocation_abi_version.mockReturnValue(0);
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({ instance: { exports: wasmMock.exports } })),
        });
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toEqual({ status: 'unavailable' });
        expect(wasmMock.exports.evb_pdf_image_combine_alloc).not.toHaveBeenCalled();
    });

    it('fails closed with the native error code when the WASM export rejects the image payload', async () => {
        const wasmMock = createWasmExportsMock({
            buildResultCode: -1,
            errorText: JSON.stringify({
                code: 'corrupt-xref',
                message: 'wasm failed',
            }),
        });
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({ instance: { exports: wasmMock.exports } })),
        });
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'scan.png',
                data: new Uint8Array([1]),
            },
        ]);

        expect(result).toMatchObject({
            status: 'fatal',
            error: {
                code: 'corrupt-xref',
                message: 'wasm failed',
            },
        });
        expect(wasmMock.free).toHaveBeenCalledTimes(1);
        expect(loggerWarn).toHaveBeenCalledWith('browser-wasm', 'PDF image combine WASM failed', {
            error: 'wasm failed',
            code: 'corrupt-xref',
        });
    });

    it.each(['allocation', 'combine'])('allows the next image import after a WASM %s trap', async (phase) => {
        const wasmMock = createWasmExportsMock({ allocThrows: phase === 'allocation' });
        if (phase === 'combine') {
            wasmMock.exports.evb_pdf_image_combine_build_pdf.mockImplementation(() => {
                throw new NativeWebAssembly.RuntimeError('unreachable');
            });
        }
        const healthyWasm = createWasmExportsMock();
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi
                .fn()
                .mockResolvedValueOnce({ instance: { exports: wasmMock.exports } })
                .mockResolvedValue({ instance: { exports: healthyWasm.exports } }),
        });
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'scan.png',
                data: new Uint8Array([1]),
            },
        ]);

        expect(result).toMatchObject({
            status: 'fatal',
            error: { code: 'too-large' },
        });
        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'next-scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toEqual({
            status: 'success',
            data: new TextEncoder().encode('%PDF'),
        });
    });

    it('refuses an oversized WASM request before loading or allocating its memory', async () => {
        const wasmMock = createWasmExportsMock();
        const fetchMock = createFetchMock();
        vi.stubGlobal('fetch', fetchMock);
        const instantiateMock = vi.fn(async () => ({ instance: { exports: wasmMock.exports } }));
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: instantiateMock,
        });
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const data = new Uint8Array([1]);
        Object.defineProperty(data, 'byteLength', { value: 0x8000_0000 });

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data,
                },
            ]),
        ).resolves.toMatchObject({
            status: 'fatal',
            error: {
                code: 'too-large',
                message: 'Image combine WASM request exceeds the admission ceiling',
            },
        });
        expect(fetchMock).not.toHaveBeenCalled();
        expect(instantiateMock).not.toHaveBeenCalled();
        expect(wasmMock.alloc).not.toHaveBeenCalled();
        expect(wasmMock.exports.evb_pdf_image_combine_build_pdf).not.toHaveBeenCalled();
    });

    it('decodes proven BMP, GIF, and WebP variants directly in the worker without Canvas', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const loadFixture = async (name: string) => ({
            fileName: name,
            data: new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name))),
        });

        const directCases = [
            ['bmp-24-no-density.bmp', { width: 24, height: 16 }],
            ['bmp-24-300dpi.bmp', { width: 24, height: 16 }],
            ['bmp-24-unequal-dpi.bmp', { width: 24, height: 16 }],
            ['bmp-bitfields-16.bmp', { width: 24, height: 16 }],
            ['bmp-32-no-alpha-mask.bmp', { width: 24, height: 16 }],
            ['bmp-32-with-alpha-mask.bmp', { width: 24, height: 16 }],
            ['gif-static.gif', { width: 24, height: 16 }],
            ['gif-transparent.gif', { width: 24, height: 16 }],
            ['gif-animated-subframe.gif', { width: 24, height: 16 }],
            ['webp-lossy.webp', { width: 24, height: 16 }],
            ['webp-lossless.webp', { width: 24, height: 16 }],
            ['webp-alpha.webp', { width: 24, height: 16 }],
            ['webp-animated.webp', { width: 24, height: 16 }],
            ['webp-odd-dims.webp', { width: 23, height: 17 }],
        ] as const;

        for (const [fileName, expectedSize] of directCases) {
            vi.resetModules();
            await stubSuccessfulImageCombineWasmFetch();
            const response = await runBrowserPdfCombineWorker([await loadFixture(fileName)]);
            expect(response, fileName).toMatchObject({ ok: true });
            if (!response || typeof response !== 'object' || !('data' in response) || !(response.data instanceof Uint8Array)) {
                throw new Error(`Expected PDF output for ${fileName}`);
            }
            const pdf = await PDFDocument.load(response.data);
            expect(pdf.getPageCount(), fileName).toBe(1);
            expect(pdf.getPage(0).getSize(), fileName).toEqual(expectedSize);
        }
    });

    it('keeps 72 DPI BMP sizing beside both orientation-6 JPEG (V5) and two-frame TIFF (V2 FramePolicy::All)', async () => {
        const loadFixture = async (name: string) => ({
            fileName: name,
            data: new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name))),
        });

        await stubSuccessfulImageCombineWasmFetch();
        const bmpBesideTiff = await runBrowserPdfCombineWorker([
            await loadFixture('bmp-24-300dpi.bmp'),
            await loadFixture('tiff-two-frame.tif'),
        ]);
        expect(bmpBesideTiff).toMatchObject({ ok: true });
        if (
            !bmpBesideTiff ||
            typeof bmpBesideTiff !== 'object' ||
            !('data' in bmpBesideTiff) ||
            !(bmpBesideTiff.data instanceof Uint8Array)
        ) {
            throw new Error('Expected PDF output for BMP + two-frame TIFF');
        }
        const tiffPdf = await PDFDocument.load(bmpBesideTiff.data);
        expect(tiffPdf.getPages().map((page) => page.getSize())).toEqual([
            { width: 24, height: 16 },
            { width: 20, height: 12 },
            { width: 14, height: 18 },
        ]);

        vi.resetModules();
        await stubSuccessfulImageCombineWasmFetch();
        const bmpBesideOrient6 = await runBrowserPdfCombineWorker([
            await loadFixture('bmp-24-300dpi.bmp'),
            await loadFixture('jpeg-exif-orient6.jpg'),
        ]);
        expect(bmpBesideOrient6).toMatchObject({ ok: true });
        if (
            !bmpBesideOrient6 ||
            typeof bmpBesideOrient6 !== 'object' ||
            !('data' in bmpBesideOrient6) ||
            !(bmpBesideOrient6.data instanceof Uint8Array)
        ) {
            throw new Error('Expected PDF output for BMP + EXIF JPEG');
        }
        const orientPdf = await PDFDocument.load(bmpBesideOrient6.data);
        expect(
            orientPdf.getPages().map((page) => ({
                size: page.getSize(),
                rotate: page.getRotation().angle,
            })),
        ).toEqual([
            { size: { width: 24, height: 16 }, rotate: 0 },
            { size: { width: 24, height: 12 }, rotate: 90 },
        ]);
    });

    it('rejects truncated and over-pixel-limit BMP, GIF, and WebP inputs cleanly without partial output', async () => {
        const loadFixture = async (name: string) => ({
            fileName: name,
            data: new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name))),
        });

        for (const overLimit of ['bad-over-pixel-limit.bmp', 'bad-over-pixel-limit.gif', 'bad-over-pixel-limit.webp']) {
            vi.resetModules();
            const fetchMock = await stubSuccessfulImageCombineWasmFetch();
            const response = await runBrowserPdfCombineWorker([await loadFixture(overLimit)]);
            expect(response, overLimit).toMatchObject({
                ok: false,
                error: `ERR_BROWSER_PDF_COMBINE_IMAGE_TOO_LARGE:${overLimit}`,
            });
            expect(response).not.toHaveProperty('data');
            expect(fetchMock).not.toHaveBeenCalled();
        }

        for (const truncated of ['bad-truncated.bmp', 'bad-truncated.gif', 'bad-truncated.webp']) {
            vi.resetModules();
            const fetchMock = await stubSuccessfulImageCombineWasmFetch();
            const response = await runBrowserPdfCombineWorker([await loadFixture(truncated)]);
            expect(response, truncated).toMatchObject({
                ok: false,
                errorEnvelope: { code: 'native-failure' },
            });
            expect(response).not.toHaveProperty('data');
            expect(fetchMock).toHaveBeenCalledOnce();
        }
    });

    it('emits unchanged V1 bytes when imagePageWidthPoints is unset and wraps V1, V2, and EXIF V5 in V7 when set', async () => {
        const loadFixture = async (name: string) => ({
            fileName: name,
            data: new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name))),
        });

        // Verify binary framing directly: unset emits V1 (version 1 at offset 4), set wraps in V7 (7, innerVersion, f64 width, then identical header/body).
        const wasmMock = createWasmExportsMock({ output: new TextEncoder().encode('%PDF-1.4\n%%EOF\n') });
        vi.resetModules();
        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({
                instance: {
                    exports: wasmMock.exports,
                },
            })),
        });
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const pngInput = { fileName: 'tiny.png', data: createPngBytes(4, 2, 0x80) };
        const plainOutcome = await tryCombineImageInputsWithWasm([pngInput]);
        expect(plainOutcome.status).toBe('success');
        const plainReq = wasmMock.capturedRequest();
        const matchedOutcome = await tryCombineImageInputsWithWasm([pngInput], { imagePageWidthPoints: 595.276 });
        expect(matchedOutcome.status).toBe('success');
        const v7Req = wasmMock.capturedRequest();

        const plainView = new DataView(plainReq.buffer, plainReq.byteOffset, plainReq.byteLength);
        const v7View = new DataView(v7Req.buffer, v7Req.byteOffset, v7Req.byteLength);
        expect(new TextDecoder().decode(plainReq.subarray(0, 4))).toBe('EPIC');
        expect(plainView.getUint32(4, true)).toBe(1);
        expect(new TextDecoder().decode(v7Req.subarray(0, 4))).toBe('EPIC');
        expect(v7View.getUint32(4, true)).toBe(7);
        expect(v7View.getUint32(8, true)).toBe(1);
        expect(v7View.getFloat64(12, true)).toBe(595.276);
        expect(v7Req.byteLength).toBe(plainReq.byteLength + 12);
        expect(Array.from(v7Req.subarray(20))).toEqual(Array.from(plainReq.subarray(8)));

        // V6 compact manifest cannot carry imagePageWidthPoints; invalid widths fail as invalid-request.
        expect(
            await tryCombineImageInputsWithWasm([pngInput], {
                compactManifestLines: ['image\t10\t10\ttiny.png'],
                imagePageWidthPoints: 595.276,
            }),
        ).toEqual({ status: 'unsupported' });
        expect(await tryCombineImageInputsWithWasm([pngInput], { imagePageWidthPoints: 0 })).toMatchObject({
            status: 'fatal',
            error: { code: 'invalid-request' },
        });
        expect(await tryCombineImageInputsWithWasm([pngInput], { imagePageWidthPoints: Number.NaN })).toMatchObject({
            status: 'fatal',
            error: { code: 'invalid-request' },
        });

        // End-to-end against real shipped WASM through the worker for V1, V2 (BMP+TIFF), and V5 (BMP+EXIF-rotated JPEG).
        vi.resetModules();
        await stubSuccessfulImageCombineWasmFetch();
        const v1Res = await runBrowserPdfCombineWorker([pngInput], undefined, 595.276);
        expect(v1Res).toMatchObject({ ok: true });
        const v1Pdf = await PDFDocument.load((v1Res as { data: Uint8Array }).data);
        expect(v1Pdf.getPage(0).getSize()).toEqual({
            width: expect.closeTo(595.276, 3),
            height: expect.closeTo(297.638, 3),
        });

        vi.resetModules();
        await stubSuccessfulImageCombineWasmFetch();
        const v2Res = await runBrowserPdfCombineWorker(
            [await loadFixture('bmp-24-300dpi.bmp'), await loadFixture('tiff-two-frame.tif')],
            undefined,
            595.276,
        );
        expect(v2Res).toMatchObject({ ok: true });
        const v2Pdf = await PDFDocument.load((v2Res as { data: Uint8Array }).data);
        expect(v2Pdf.getPages().map((page) => page.getSize())).toEqual([
            { width: expect.closeTo(595.276, 3), height: expect.closeTo((595.276 * 16) / 24, 2) },
            { width: expect.closeTo(595.276, 3), height: expect.closeTo((595.276 * 12) / 20, 2) },
            { width: expect.closeTo(595.276, 3), height: expect.closeTo((595.276 * 18) / 14, 2) },
        ]);

        vi.resetModules();
        await stubSuccessfulImageCombineWasmFetch();
        const v5Res = await runBrowserPdfCombineWorker(
            [await loadFixture('bmp-24-300dpi.bmp'), await loadFixture('jpeg-exif-orient6.jpg')],
            undefined,
            595.276,
        );
        expect(v5Res).toMatchObject({ ok: true });
        const v5Pdf = await PDFDocument.load((v5Res as { data: Uint8Array }).data);
        expect(
            v5Pdf.getPages().map((page) => ({
                size: page.getSize(),
                rotate: page.getRotation().angle,
            })),
        ).toEqual([
            { size: { width: expect.closeTo(595.276, 3), height: expect.closeTo((595.276 * 16) / 24, 2) }, rotate: 0 },
            // Orientation 6 rotates 90 degrees so displayed width is unrotated height (595.276) and unrotated width is 2 * 595.276.
            { size: { width: expect.closeTo(595.276 * 2, 2), height: expect.closeTo(595.276, 3) }, rotate: 90 },
        ]);
    });
});
