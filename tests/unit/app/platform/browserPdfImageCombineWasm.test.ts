import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {deflateSync} from 'node:zlib';
import {PDFDocument} from 'pdf-lib';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import * as utifModule from 'utif';
import {buildTiffImageIfd, encodeTiffIfds} from '@pdf-core';
import {encodeMultiPageTiffHeader, type ITiffEncoderModule} from '@pdf-core/tiffEncoding';
import {createTiffBytes} from '../../pdf-core/createTiffBytes';

const NativeWebAssembly = WebAssembly;
const wasmGlobalMockBase = {Memory: NativeWebAssembly.Memory};
const loggerWarn = vi.hoisted(() => vi.fn());

const UTIF = utifModule as typeof utifModule & ITiffEncoderModule;

vi.mock('@app/utils/browserLogger', () => ({BrowserLogger: {warn: loggerWarn}}));

function createFetchMock() {
    return vi.fn(async () => new Response(new ArrayBuffer(8)));
}

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

async function stubSuccessfulImageCombineWasmFetch() {
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-image-combine.wasm'));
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

function createBmpHeaderBytes(width: number, height: number) {
    // OS/2 BITMAPCOREHEADER (dibSize = 12) BMP: exercises the browser OffscreenCanvas fallback path
    // (ordinary BITMAPINFOHEADER BMPs decode directly in WASM without Canvas).
    const bytes = new Uint8Array(26);
    bytes[0] = 0x42;
    bytes[1] = 0x4d;
    const view = new DataView(bytes.buffer);
    view.setUint32(2, bytes.byteLength, true);
    view.setUint32(10, 26, true);
    view.setUint32(14, 12, true);
    view.setUint16(18, width, true);
    view.setUint16(20, height, true);
    view.setUint16(22, 1, true);
    view.setUint16(24, 24, true);
    return bytes;
}

function createGifHeaderBytes(width: number, height: number) {
    const bytes = new Uint8Array(10);
    bytes.set(new TextEncoder().encode('GIF89a'), 0);
    const view = new DataView(bytes.buffer);
    view.setUint16(6, width, true);
    view.setUint16(8, height, true);
    return bytes;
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

function createTwoFrameTiffBytes() {
    const pages = [
        {
            width: 1,
            height: 1,
            dataLength: 3,
        },
        {
            width: 2,
            height: 1,
            dataLength: 6,
        },
    ];
    const buildRgbTiffImageIfd = (page: (typeof pages)[number], dataOffset: number) => {
        const {t338: _extraSamples, ...ifd} = buildTiffImageIfd(page, dataOffset);
        return {
            ...ifd,
            t258: [8, 8, 8],
            t262: [2],
            t277: [3],
        };
    };
    const header = encodeTiffIfds(
        pages.map((page) => buildRgbTiffImageIfd(page, 0)),
        UTIF,
    );
    const encoded = encodeTiffIfds(
        pages.map((page, index) =>
            buildRgbTiffImageIfd(
                page,
                header.byteLength + pages.slice(0, index).reduce((total, previous) => total + previous.dataLength, 0),
            ),
        ),
        UTIF,
    );
    const bytes = new Uint8Array(encoded.byteLength + 9);
    bytes.set(encoded);
    bytes.set(Uint8Array.of(255, 0, 0), encoded.byteLength);
    bytes.set(Uint8Array.of(0, 255, 0, 0, 0, 255), encoded.byteLength + 3);
    return bytes;
}

async function runBrowserPdfCombineWorker(
    inputs: Array<{
        fileName: string;
        data: Uint8Array;
    }>,
    wasmImagePreprocessing?: Record<string, unknown>,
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
                ...(wasmImagePreprocessing ? {wasmImagePreprocessing} : {}),
            },
        },
    } as MessageEvent<unknown>);
    return postedMessages.at(-1);
}

function decodeRequestNameAndData(request: Uint8Array) {
    const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
    let offset = 4 + 6 * 4;
    const nameLength = view.getUint32(offset, true);
    offset += 4;
    const dataLength = view.getUint32(offset, true);
    offset += 4;
    const name = new TextDecoder().decode(request.slice(offset, offset + nameLength));
    offset += nameLength;
    const data = request.slice(offset, offset + dataLength);
    return {
        data,
        name,
    };
}

function decodeInputAt(request: Uint8Array, offset: number) {
    const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
    const nameLength = view.getUint32(offset, true);
    offset += 4;
    const dataLength = view.getUint32(offset, true);
    offset += 4;
    const name = new TextDecoder().decode(request.slice(offset, offset + nameLength));
    offset += nameLength;
    const data = request.slice(offset, offset + dataLength);
    offset += dataLength;
    return {
        data,
        name,
        offset,
    };
}

function decodeV4FirstPageSpec(request: Uint8Array) {
    const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
    let offset = 4 + 6 * 4;
    const kind = view.getUint32(offset, true);
    offset += 4;
    const widthPoints = view.getFloat64(offset, true);
    offset += 8;
    const heightPoints = view.getFloat64(offset, true);
    offset += 8;
    const jpegQuality = view.getUint32(offset, true);
    offset += 4;
    const ppiCap = view.getUint32(offset, true);
    offset += 4;
    const background = decodeInputAt(request, offset);
    const mask = decodeInputAt(request, background.offset);
    offset = mask.offset;
    const foregroundColor = [view.getUint32(offset, true), view.getUint32(offset + 4, true), view.getUint32(offset + 8, true)];
    return {
        background: {
            data: background.data,
            name: background.name,
        },
        foregroundColor,
        heightPoints,
        jpegQuality,
        kind,
        mask: {
            data: mask.data,
            name: mask.name,
        },
        ppiCap,
        widthPoints,
    };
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
    const memory = new NativeWebAssembly.Memory({initial: 1});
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
        vi.stubGlobal('location', {href: 'https://viewer.test/electron'});
    });

    it('keeps one exact live request allocation across repeated awkward lengths', async () => {
        const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-image-combine.wasm'));
        const module = new NativeWebAssembly.Module(wasmBytes);
        const instance = await NativeWebAssembly.instantiate(module);
        const memory = instance.exports.memory;
        const allocationAbiVersion = instance.exports.evb_wasm_request_allocation_abi_version;
        const alloc = instance.exports.evb_pdf_image_combine_alloc;
        const free = instance.exports.evb_pdf_image_combine_free;
        if (
            !(memory instanceof NativeWebAssembly.Memory) ||
            typeof allocationAbiVersion !== 'function' ||
            typeof alloc !== 'function' ||
            typeof free !== 'function'
        ) {
            throw new Error('PDF image combine WASM allocation exports are missing');
        }
        expect(allocationAbiVersion()).toBe(1);

        for (const length of [1, 3, 17, 257, 1021, 4093]) {
            const pointer = alloc(length);
            expect(pointer).not.toBe(0);
            expect(alloc(1)).toBe(0);
            new Uint8Array(memory.buffer, pointer >>> 0, length).fill(0xa5);
            free(pointer, length);
        }
    });

    it('combines more than 500 one-page inputs, as desktop does', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        const inputs = Array.from({length: 600}, (_value, index) => ({
            fileName: `page-${index + 1}.pgm`,
            data: createPgmBytes(index % 256),
        }));

        const response = await runBrowserPdfCombineWorker(inputs);

        expect(response).toMatchObject({
            id: 1,
            type: 'combinePdfs',
            ok: true,
        });
        if (!response || typeof response !== 'object' || !('data' in response) || !(response.data instanceof Uint8Array)) {
            throw new Error('Expected the browser combine worker to return PDF bytes');
        }
        const combined = await PDFDocument.load(response.data);
        expect(combined.getPageCount()).toBe(600);
        expect(fetchMock).toHaveBeenCalledOnce();
    });

    it.each([
        ['RGB', 3, 'page.ppm'],
        ['gray', 1, 'page.pgm'],
    ] as const)('writes Optimize %s pages as JPEG or Flate, whichever desktop would keep', async (_label, channels, fileName) => {
        await stubSuccessfulImageCombineWasmFetch();
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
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
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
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
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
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
            ],
            {
                compactManifestLines: [
                    'image-bilevel\t72.000000\t36.000000\tp1-0.pbm',
                    'image-jpeg\t72.000000\t72.000000\t85\tp2-0.pgm\t0.000000\t0.000000\t36.000000\t36.000000',
                ],
            },
        );

        if (outcome.status !== 'success') {
            throw new Error(`Expected PDF bytes, got ${outcome.status}`);
        }
        const text = Buffer.from(outcome.data).toString('latin1');
        expect(text).toContain('/BitsPerComponent 1');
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
        ]);
    });

    it('keeps the Optimize kinds to the renders desktop gives them', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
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
        ).resolves.toEqual({status: 'unsupported'});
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
        ).resolves.toEqual({status: 'unsupported'});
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
            error: {message: expect.stringContaining('binary Netpbm render')},
        });
    });

    it('turns a valid two-frame TIFF into ordered worker PDF pages', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        const tiff = createTwoFrameTiffBytes();
        const response = await runBrowserPdfCombineWorker([
            {
                fileName: 'scan.tiff',
                data: tiff,
            },
        ]);
        expect(response).toMatchObject({
            id: 1,
            type: 'combinePdfs',
            ok: true,
        });
        if (!response || typeof response !== 'object' || !('data' in response) || !(response.data instanceof Uint8Array)) {
            throw new Error('Expected the browser combine worker to return TIFF PDF bytes');
        }
        const combined = await PDFDocument.load(response.data);
        expect(
            combined.getPages().map((page) => ({
                height: page.getHeight(),
                width: page.getWidth(),
            })),
        ).toEqual([
            {
                height: 1,
                width: 1,
            },
            {
                height: 1,
                width: 2,
            },
        ]);
        expect(fetchMock).toHaveBeenCalledOnce();
        expect(tiff).toEqual(createTwoFrameTiffBytes());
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
        const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader(pages, UTIF);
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

    it('does not enforce a browser-only aggregate TIFF pixel cap before calling WASM', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        // 5 frames of 8000x8000 = 320M aggregate pixels (each frame is 64M <= 80M),
        // with corrupt Deflate strips so WASM reports a decode failure rather than preflight rejecting it.
        const tiff = createTiffBytes(
            Array.from({length: 5}, () => ({
                width: 8_000,
                height: 8_000,
                grayPixels: new Uint8Array(16).fill(0xff),
                compression: 8,
            })),
        );

        const response = await runBrowserPdfCombineWorker([
            {
                fileName: 'high-dpi-multipage.tif',
                data: tiff,
            },
        ]);

        expect(response).toMatchObject({
            id: 1,
            ok: false,
            errorEnvelope: {code: 'native-failure'},
        });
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
        expect(response).toMatchObject({ok: true});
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

    it('writes every TIFF frame as a page beyond 500 pages', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        const inputs = [
            {
                fileName: 'scan.tiff',
                data: createTwoFrameTiffBytes(),
            },
            ...Array.from({length: 499}, (_value, index) => ({
                fileName: 'page-' + (index + 1) + '.pgm',
                data: createPgmBytes(index % 256),
            })),
        ];

        const response = await runBrowserPdfCombineWorker(inputs);

        expect(response).toMatchObject({
            id: 1,
            ok: true,
        });
        if (!response || typeof response !== 'object' || !('data' in response) || !(response.data instanceof Uint8Array)) {
            throw new Error('Expected the browser combine worker to return PDF bytes');
        }
        expect((await PDFDocument.load(response.data)).getPageCount()).toBe(501);
        expect(fetchMock).toHaveBeenCalledOnce();
    });

    it('leaves TIFF pixel decoding to WASM, which reports corrupt frame data', async () => {
        const fetchMock = await stubSuccessfulImageCombineWasmFetch();
        // Valid page directories over a strip that is not a Deflate stream.
        const tiff = createTiffBytes([
            {
                width: 16,
                height: 16,
                grayPixels: new Uint8Array(64).fill(0xff),
                compression: 8,
            },
        ]);

        const response = await runBrowserPdfCombineWorker([
            {
                fileName: 'corrupt.tiff',
                data: tiff,
            },
        ]);

        expect(response).toMatchObject({
            id: 1,
            ok: false,
            errorEnvelope: {code: 'native-failure'},
        });
        expect(response).not.toHaveProperty('data');
        expect(fetchMock).toHaveBeenCalledOnce();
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

    it('combines mixed BMP, GIF, WebP, and PNG inputs in exact order with byte-identical PDF output', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const decodedEntries = [
            {
                fileName: 'first.bmp',
                data: createBmpHeaderBytes(2, 1),
                width: 2,
                height: 1,
                png: createPngBytes(2, 1, 0x20),
            },
            {
                fileName: 'second.gif',
                data: createGifHeaderBytes(3, 2),
                width: 3,
                height: 2,
                png: createPngBytes(3, 2, 0x60),
            },
            {
                fileName: 'third.webp',
                data: createWebpHeaderBytes(4, 3),
                width: 4,
                height: 3,
                png: createPngBytes(4, 3, 0xa0),
            },
        ];
        const pngInput = {
            fileName: 'fourth.png',
            data: createPngBytes(5, 4, 0xe0),
        };
        const pngBySize = new Map(decodedEntries.map((entry) => [`${entry.width}x${entry.height}`, entry.png]));

        let liveBitmaps = 0;
        vi.stubGlobal(
            'createImageBitmap',
            vi.fn(async (blob: Blob) => {
                const bytes = new Uint8Array(await blob.arrayBuffer());
                const matched = decodedEntries.find(
                    (entry) => entry.data.byteLength === bytes.byteLength && entry.data.every((byte, idx) => byte === bytes[idx]),
                );
                if (!matched) {
                    throw new Error('Unexpected image blob');
                }
                liveBitmaps += 1;
                let closed = false;
                return {
                    width: matched.width,
                    height: matched.height,
                    close: () => {
                        if (!closed) {
                            closed = true;
                            liveBitmaps -= 1;
                        }
                    },
                };
            }),
        );
        class FakeOffscreenCanvas {
            private drawnKey = '';
            public constructor(
                public readonly width: number,
                public readonly height: number,
            ) {}
            public getContext(type: string) {
                if (type !== '2d') {
                    return null;
                }
                return {
                    drawImage: (bitmap: {width: number; height: number}) => {
                        this.drawnKey = `${bitmap.width}x${bitmap.height}`;
                    },
                };
            }
            public async convertToBlob() {
                const png = pngBySize.get(this.drawnKey);
                if (!png) {
                    throw new Error(`No PNG payload for ${this.drawnKey}`);
                }
                return new Blob([png], {type: 'image/png'});
            }
        }
        vi.stubGlobal('OffscreenCanvas', FakeOffscreenCanvas);

        const mixedResponse = await runBrowserPdfCombineWorker([
            ...decodedEntries.map(({fileName, data}) => ({
                fileName,
                data,
            })),
            pngInput,
        ]);

        expect(mixedResponse).toMatchObject({
            id: 1,
            type: 'combinePdfs',
            ok: true,
        });
        if (
            !mixedResponse ||
            typeof mixedResponse !== 'object' ||
            !('data' in mixedResponse) ||
            !(mixedResponse.data instanceof Uint8Array)
        ) {
            throw new Error('Expected mixed combine worker output bytes');
        }
        expect(liveBitmaps).toBe(0);

        const combined = await PDFDocument.load(mixedResponse.data);
        expect(combined.getPages().map((page) => page.getSize())).toEqual([
            {width: 2, height: 1},
            {width: 3, height: 2},
            {width: 4, height: 3},
            {width: 5, height: 4},
        ]);

        vi.resetModules();
        const directPngResponse = await runBrowserPdfCombineWorker([
            {fileName: 'first.png', data: decodedEntries[0]!.png},
            {fileName: 'second.png', data: decodedEntries[1]!.png},
            {fileName: 'third.png', data: decodedEntries[2]!.png},
            pngInput,
        ]);
        if (
            !directPngResponse ||
            typeof directPngResponse !== 'object' ||
            !('data' in directPngResponse) ||
            !(directPngResponse.data instanceof Uint8Array)
        ) {
            throw new Error('Expected direct PNG combine worker output bytes');
        }
        expect(Buffer.from(mixedResponse.data).equals(Buffer.from(directPngResponse.data))).toBe(true);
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

    it('combines supported image inputs through the WASM export', async () => {
        const fetchMock = createFetchMock();
        const wasmMock = createWasmExportsMock({output: new Uint8Array([9, 8, 7])});
        const instantiateMock = vi.fn(async () => ({instance: {exports: wasmMock.exports}}));
        vi.stubGlobal('fetch', fetchMock);
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: instantiateMock,
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'scan.png',
                data: new Uint8Array([1, 2, 3]),
            },
        ]);

        expect(result).toEqual({
            status: 'success',
            data: new Uint8Array([9, 8, 7]),
        });
        expect(fetchMock).toHaveBeenCalledWith('https://viewer.test/wasm/evb-pdf-image-combine.wasm', {signal: expect.any(AbortSignal)});
        expect(instantiateMock).toHaveBeenCalledTimes(1);
        expect(wasmMock.free).toHaveBeenCalledTimes(1);
        const request = wasmMock.capturedRequest();
        expect(new TextDecoder().decode(request.slice(0, 4))).toBe('EPIC');
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(view.getUint32(4, true)).toBe(1);
        expect(view.getUint32(4 + 5 * 4, true)).toBe(1);
        expect(decodeRequestNameAndData(request)).toEqual({
            data: new Uint8Array([1, 2, 3]),
            name: 'scan.png',
        });
    });

    it('stops before WASM allocation when admission is canceled after module loading', async () => {
        const wasmMock = createWasmExportsMock();
        const admission = Promise.withResolvers<{instance: {exports: object}}>();
        const instantiateMock = vi.fn(() => admission.promise);
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: instantiateMock,
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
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
        admission.resolve({instance: {exports: wasmMock.exports}});

        await expect(combining).rejects.toMatchObject({name: 'AbortError'});
        expect(wasmMock.alloc).not.toHaveBeenCalled();
        expect(wasmMock.exports.evb_pdf_image_combine_build_pdf).not.toHaveBeenCalled();
    });

    it('encodes layered page specs as a version 4 WASM request', async () => {
        const wasmMock = createWasmExportsMock({output: new Uint8Array([4, 5, 6])});
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const background = new Uint8Array([0x50, 0x36]);
        const mask = new Uint8Array([0x50, 0x34]);
        const result = await tryCombineImageInputsWithWasm([], {
            pageSpecs: [
                {
                    kind: 'layered-color',
                    pageSize: {
                        widthPoints: 310.32,
                        heightPoints: 471.84,
                    },
                    jpegQuality: 80,
                    ppiCap: 300,
                    foregroundColor: [128, 16, 16],
                    background: {
                        fileName: 'background.ppm',
                        data: background,
                    },
                    mask: {
                        fileName: 'mask.pbm',
                        data: mask,
                    },
                },
            ],
        });

        expect(result).toEqual({
            status: 'success',
            data: new Uint8Array([4, 5, 6]),
        });
        const request = wasmMock.capturedRequest();
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(new TextDecoder().decode(request.slice(0, 4))).toBe('EPIC');
        expect(view.getUint32(4, true)).toBe(4);
        expect(view.getUint32(4 + 5 * 4, true)).toBe(1);
        expect(decodeV4FirstPageSpec(request)).toEqual({
            background: {
                data: background,
                name: 'background.ppm',
            },
            foregroundColor: [128, 16, 16],
            heightPoints: 471.84,
            jpegQuality: 80,
            kind: 4,
            mask: {
                data: mask,
                name: 'mask.pbm',
            },
            ppiCap: 300,
            widthPoints: 310.32,
        });
    });

    it.each([90, 630] as const)('encodes page transform %i as a version 5 WASM request', async (rotationDegrees) => {
        const wasmMock = createWasmExportsMock({output: new Uint8Array([4, 5, 6])});
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        await expect(
            tryCombineImageInputsWithWasm([], {
                pageSpecs: [
                    {
                        kind: 'image',
                        pageSize: {
                            widthPoints: 72,
                            heightPoints: 36,
                        },
                        rotationDegrees,
                        image: {
                            fileName: 'page.ppm',
                            data: new Uint8Array([0x50, 0x36]),
                        },
                    },
                ],
            }),
        ).resolves.toEqual({
            status: 'success',
            data: new Uint8Array([4, 5, 6]),
        });

        const request = wasmMock.capturedRequest();
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(new TextDecoder().decode(request.slice(0, 4))).toBe('EPIC');
        expect(view.getUint32(4, true)).toBe(5);
        expect(view.getUint32(24, true)).toBe(1);
        const offset = 28 + 4 + 8 + 8 + 4 + 4;
        expect(view.getUint32(offset, true)).toBe(rotationDegrees);
    });

    it('skips WASM for mixed PDF inputs', async () => {
        const fetchMock = createFetchMock();
        vi.stubGlobal('fetch', fetchMock);
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'source.pdf',
                data: new Uint8Array([1]),
            },
        ]);

        expect(result).toEqual({status: 'unsupported'});
        expect(fetchMock).not.toHaveBeenCalled();
    });

    it('reports a cached module with an incompatible allocation ABI as unavailable', async () => {
        const wasmMock = createWasmExportsMock();
        wasmMock.exports.evb_wasm_request_allocation_abi_version.mockReturnValue(0);
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toEqual({status: 'unavailable'});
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
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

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
        const wasmMock = createWasmExportsMock({allocThrows: phase === 'allocation'});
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
                .mockResolvedValueOnce({instance: {exports: wasmMock.exports}})
                .mockResolvedValue({instance: {exports: healthyWasm.exports}}),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'scan.png',
                data: new Uint8Array([1]),
            },
        ]);

        expect(result).toMatchObject({
            status: 'fatal',
            error: {code: 'too-large'},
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

    it('fails closed when WASM allocation returns address zero', async () => {
        const wasmMock = createWasmExportsMock({allocReturnsZero: true});
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'scan.png',
                data: new Uint8Array([1]),
            },
        ]);

        expect(result).toMatchObject({
            status: 'fatal',
            error: {code: 'too-large'},
        });
        expect(wasmMock.free).not.toHaveBeenCalled();
    });

    it('returns WASM output above the former 16 MiB cap', async () => {
        const output = new Uint8Array(16 * 1024 * 1024 + 1);
        output.set(new TextEncoder().encode('%PDF-1.4'));
        const wasmMock = createWasmExportsMock({output});
        wasmMock.exports.memory.grow(Math.ceil(output.byteLength / 65536));
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm([
            {
                fileName: 'scan.png',
                data: new Uint8Array([1]),
            },
        ]);
        expect(result.status).toBe('success');
        if (result.status !== 'success') {
            throw new Error(JSON.stringify(result));
        }
        expect(Buffer.from(result.data).equals(Buffer.from(output))).toBe(true);
        expect(wasmMock.free).toHaveBeenCalledOnce();
    });

    it('refuses an oversized WASM request before loading or allocating its memory', async () => {
        const wasmMock = createWasmExportsMock();
        const fetchMock = createFetchMock();
        vi.stubGlobal('fetch', fetchMock);
        const instantiateMock = vi.fn(async () => ({instance: {exports: wasmMock.exports}}));
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: instantiateMock,
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const data = new Uint8Array([1]);
        Object.defineProperty(data, 'byteLength', {value: 0x8000_0000});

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

    it('rejects an out-of-bounds allocation pointer and releases ABI ownership', async () => {
        const wasmMock = createWasmExportsMock();
        const probePointer = wasmMock.alloc(7);
        wasmMock.free(probePointer, 6);
        expect(wasmMock.alloc(1)).toBe(0);
        wasmMock.free(probePointer, 7);
        const reusedPointer = wasmMock.alloc(1);
        expect(reusedPointer).not.toBe(0);
        wasmMock.free(reusedPointer, 1);
        wasmMock.alloc.mockClear();
        wasmMock.free.mockClear();
        wasmMock.setNextAllocationPointer(65_520);
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toMatchObject({
            status: 'fatal',
            error: {code: 'invalid-request'},
        });
        expect(wasmMock.exports.evb_pdf_image_combine_build_pdf).not.toHaveBeenCalled();
        expect(wasmMock.free).toHaveBeenCalledOnce();

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toMatchObject({status: 'success'});
        expect(wasmMock.exports.evb_pdf_image_combine_build_pdf).toHaveBeenCalledOnce();
        expect(wasmMock.free).toHaveBeenCalledTimes(2);
    });

    it('rejects an out-of-bounds output span and frees the valid request allocation', async () => {
        const wasmMock = createWasmExportsMock();
        wasmMock.exports.evb_pdf_image_combine_output_ptr.mockReturnValue(65_535);
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toMatchObject({
            status: 'fatal',
            error: {code: 'invalid-request'},
        });
        expect(wasmMock.exports.evb_pdf_image_combine_build_pdf).toHaveBeenCalledOnce();
        expect(wasmMock.free).toHaveBeenCalledOnce();
    });

    it.each([
        'not-json',
        JSON.stringify({
            code: 'future-native-code',
            message: 'future failure',
        }),
    ])('falls back to native-failure for malformed or unknown WASM errors', async (errorText) => {
        const wasmMock = createWasmExportsMock({
            buildResultCode: -1,
            errorText,
        });
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        await expect(
            tryCombineImageInputsWithWasm([
                {
                    fileName: 'scan.png',
                    data: new Uint8Array([1]),
                },
            ]),
        ).resolves.toMatchObject({
            status: 'fatal',
            error: {code: 'native-failure'},
        });
    });

    it('encodes flatPageSizes as a version 2 WASM request preserving optional neighbor sizing', async () => {
        const wasmMock = createWasmExportsMock({output: new Uint8Array([0x25, 0x50, 0x44, 0x46])});
        vi.stubGlobal('fetch', createFetchMock());
        vi.stubGlobal('WebAssembly', {
            ...wasmGlobalMockBase,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryCombineImageInputsWithWasm} = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');

        const result = await tryCombineImageInputsWithWasm(
            [
                {fileName: 'scan.bmp', data: new Uint8Array([1, 2])},
                {fileName: 'neighbor.tif', data: new Uint8Array([3, 4, 5])},
            ],
            {
                flatPageSizes: [{widthPoints: 24, heightPoints: 16}, null],
            },
        );
        expect(result.status).toBe('success');

        const request = wasmMock.capturedRequest();
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(new TextDecoder().decode(request.slice(0, 4))).toBe('EPIC');
        expect(view.getUint32(4, true)).toBe(2);
        expect(view.getUint32(24, true)).toBe(2);

        // Input 0 V2 header: target_ppi=0, max_scale=1, dark_speckle_area=0, jpeg_quality=0, 24x16
        let offset = 28;
        expect(view.getUint32(offset, true)).toBe(0);
        expect(view.getUint32(offset + 4, true)).toBe(1);
        expect(view.getUint32(offset + 8, true)).toBe(0);
        expect(view.getUint32(offset + 12, true)).toBe(0);
        expect(view.getFloat64(offset + 16, true)).toBe(24);
        expect(view.getFloat64(offset + 24, true)).toBe(16);
        const first = decodeInputAt(request, offset + 32);
        expect(first.name).toBe('scan.bmp');

        // Input 1 V2 header: default (0, 0) page size
        offset = first.offset;
        expect(view.getUint32(offset + 4, true)).toBe(1);
        expect(view.getFloat64(offset + 16, true)).toBe(0);
        expect(view.getFloat64(offset + 24, true)).toBe(0);
        const second = decodeInputAt(request, offset + 32);
        expect(second.name).toBe('neighbor.tif');
        expect(second.offset).toBe(request.byteLength);
    });

    it('decodes proven BMP, GIF, and WebP variants directly in the worker without Canvas', async () => {
        await stubSuccessfulImageCombineWasmFetch();
        const loadFixture = async (name: string) => ({
            fileName: name,
            data: new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name))),
        });

        const directCases = [
            ['bmp-24-no-density.bmp', {width: 24, height: 16}],
            ['bmp-24-300dpi.bmp', {width: 24, height: 16}],
            ['bmp-24-unequal-dpi.bmp', {width: 24, height: 16}],
            ['bmp-bitfields-16.bmp', {width: 24, height: 16}],
            ['bmp-32-no-alpha-mask.bmp', {width: 24, height: 16}],
            ['bmp-32-with-alpha-mask.bmp', {width: 24, height: 16}],
            ['gif-static.gif', {width: 24, height: 16}],
            ['gif-transparent.gif', {width: 24, height: 16}],
            ['gif-animated-subframe.gif', {width: 24, height: 16}],
            ['webp-lossy.webp', {width: 24, height: 16}],
            ['webp-lossless.webp', {width: 24, height: 16}],
            ['webp-alpha.webp', {width: 24, height: 16}],
            ['webp-animated.webp', {width: 24, height: 16}],
            ['webp-odd-dims.webp', {width: 23, height: 17}],
        ] as const;

        for (const [fileName, expectedSize] of directCases) {
            vi.resetModules();
            await stubSuccessfulImageCombineWasmFetch();
            const response = await runBrowserPdfCombineWorker([await loadFixture(fileName)]);
            expect(response, fileName).toMatchObject({ok: true});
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
        expect(bmpBesideTiff).toMatchObject({ok: true});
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
            {width: 24, height: 16},
            {width: 20, height: 12},
            {width: 14, height: 18},
        ]);

        vi.resetModules();
        await stubSuccessfulImageCombineWasmFetch();
        const bmpBesideOrient6 = await runBrowserPdfCombineWorker([
            await loadFixture('bmp-24-300dpi.bmp'),
            await loadFixture('jpeg-exif-orient6.jpg'),
        ]);
        expect(bmpBesideOrient6).toMatchObject({ok: true});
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
            {size: {width: 24, height: 16}, rotate: 0},
            {size: {width: 24, height: 12}, rotate: 90},
        ]);
    });

    it('retains color-managed V5 BMP, ICC/EXIF WebP, and layered page specs on the Canvas route', async () => {
        const loadFixture = async (name: string) => ({
            fileName: name,
            data: new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name))),
        });

        // In Node (without createImageBitmap / OffscreenCanvas), Canvas-retained variants must hit the Canvas runtime guard rather than bypassing to WASM.
        for (const retained of ['bmp-24-v5-adobe-rgb.bmp', 'webp-icc-adobe-rgb.webp', 'webp-exif-orient6.webp']) {
            vi.resetModules();
            const fetchMock = await stubSuccessfulImageCombineWasmFetch();
            const response = await runBrowserPdfCombineWorker([await loadFixture(retained)]);
            expect(response, retained).toMatchObject({
                ok: false,
                error: 'ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_IMAGE_RUNTIME',
            });
            expect(fetchMock).not.toHaveBeenCalled();
        }

        // Ordinary kind: 'image' page specs admit proven direct variants without Canvas.
        vi.resetModules();
        await stubSuccessfulImageCombineWasmFetch();
        const directPageSpec = await runBrowserPdfCombineWorker([], {
            pageSpecs: [
                {
                    kind: 'image',
                    pageSize: {widthPoints: 24, heightPoints: 16},
                    image: await loadFixture('webp-lossless.webp'),
                },
            ],
        });
        expect(directPageSpec).toMatchObject({ok: true});

        // Layered page specs keep background conversion on Canvas even for a proven ordinary WebP.
        vi.resetModules();
        const layeredFetchMock = await stubSuccessfulImageCombineWasmFetch();
        const layeredPageSpec = await runBrowserPdfCombineWorker([], {
            pageSpecs: [
                {
                    kind: 'layered',
                    pageSize: {widthPoints: 24, heightPoints: 16},
                    background: await loadFixture('webp-lossless.webp'),
                    mask: {
                        fileName: 'mask.pbm',
                        data: new Uint8Array([...new TextEncoder().encode('P4\n8 1\n'), 0x80]),
                    },
                },
            ],
        });
        expect(layeredPageSpec).toMatchObject({
            ok: false,
            error: 'ERR_BROWSER_PDF_COMBINE_WORKER_UNSUPPORTED_IMAGE_RUNTIME',
        });
        expect(layeredFetchMock).not.toHaveBeenCalled();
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
                errorEnvelope: {code: 'native-failure'},
            });
            expect(response).not.toHaveProperty('data');
            expect(fetchMock).toHaveBeenCalledOnce();
        }
    });
});
