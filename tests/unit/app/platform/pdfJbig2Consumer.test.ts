import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { DOMMatrix, ImageData, Path2D, createCanvas } from '@napi-rs/canvas';
import type { TPdfViewerQuery } from '@contracts/pdfViewerData';
import type { TPdfPageTileRequest } from '@contracts/pdfPageImage';

const NativeWebAssembly = WebAssembly;

const pageOpsWorkerMock = vi.hoisted(() => ({
    run: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: pageOpsWorkerMock.run,
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

class RangeBlob extends Blob {
    public readonly log: { slices: Array<{ start: number; end: number }>; wholeReads: number };
    private readonly length: number;
    private readonly readAt: (start: number, end: number) => Uint8Array;
    private readonly offset: number;

    public constructor(
        length: number,
        readAt: (start: number, end: number) => Uint8Array,
        log: { slices: Array<{ start: number; end: number }>; wholeReads: number } = { slices: [], wholeReads: 0 },
        offset = 0,
    ) {
        super([]);
        this.length = length;
        this.readAt = readAt;
        this.log = log;
        this.offset = offset;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeBlob(to - from, this.readAt, this.log, this.offset + from);
    }

    public read(): ArrayBuffer {
        return toArrayBuffer(this.readAt(this.offset, this.offset + this.length));
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('JBIG2 consumer must read the PDF by range, never whole'));
    }
}

function decodePbm(bytes: Uint8Array) {
    let offset = 0;
    const tokens: string[] = [];
    while (tokens.length < 3) {
        while (offset < bytes.length && /\s/u.test(String.fromCharCode(bytes[offset]!))) {
            offset += 1;
        }
        if (bytes[offset] === 0x23) {
            while (offset < bytes.length && bytes[offset] !== 0x0a) {
                offset += 1;
            }
            continue;
        }
        const start = offset;
        while (offset < bytes.length && !/\s/u.test(String.fromCharCode(bytes[offset]!))) {
            offset += 1;
        }
        tokens.push(new TextDecoder().decode(bytes.subarray(start, offset)));
    }
    while (offset < bytes.length && /\s/u.test(String.fromCharCode(bytes[offset]!))) {
        offset += 1;
    }
    const [magic, widthText, heightText] = tokens;
    if (magic !== 'P4') {
        throw new Error('Expected a binary PBM fixture');
    }
    const width = Number(widthText);
    const height = Number(heightText);
    const stride = Math.ceil(width / 8);
    const pixels = new Uint8Array(width * height);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            pixels[y * width + x] = (bytes[offset + y * stride + (x >> 3)]! >> (7 - (x & 7))) & 1;
        }
    }
    return {
        height,
        pixels,
        width,
    };
}

describe('Rust PDF JBIG2 consumer compatibility', () => {
    beforeEach(() => {
        vi.resetModules();
        pageOpsWorkerMock.run.mockReset();
        vi.stubGlobal('location', { href: 'https://viewer.test/' });
        vi.stubGlobal('WebAssembly', NativeWebAssembly);
        Object.assign(globalThis, {
            DOMMatrix,
            ImageData,
            Path2D,
        });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('renders the release-combiner JBIG2 mask with the source polarity and exact pixels', async () => {
        const fixtureBytes = new Uint8Array(
            await readFile(resolve(process.cwd(), 'native/jbig2-codec/tests/fixtures/scan-page-000-body.pbm')),
        );
        const [combineWasm, pageOpsWasm, tileWasm] = await Promise.all([
            readFile(resolve(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm')),
            readFile(resolve(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm')),
            readFile(resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')),
        ]);
        vi.stubGlobal(
            'fetch',
            vi.fn(async (input: string | URL | Request) => {
                const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
                const bytes = url.endsWith('/evb-pdf-image-combine-host.wasm')
                    ? combineWasm
                    : url.endsWith('/evb-pdf-tile.wasm')
                      ? tileWasm
                      : pageOpsWasm;
                return new Response(toArrayBuffer(bytes), { status: 200 });
            }),
        );
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (!(blob instanceof RangeBlob)) {
                        throw new TypeError('Expected a RangeBlob slice');
                    }
                    return blob.read();
                }
            },
        );

        const source = decodePbm(fixtureBytes);
        const { tryCombineImageInputsWithWasm } = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
        const combined = await tryCombineImageInputsWithWasm([], {
            pageSpecs: [
                {
                    kind: 'mask',
                    pageSize: {
                        widthPoints: source.width,
                        heightPoints: source.height,
                    },
                    mask: {
                        fileName: 'scan-page-000-body.pbm',
                        data: fixtureBytes,
                    },
                },
            ],
        });
        expect(combined.status).toBe('success');
        if (combined.status !== 'success') {
            throw new Error(`Combiner failed: ${combined.status}`);
        }
        expect(new TextDecoder('latin1').decode(combined.data)).toContain('/JBIG2Decode');

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        pageOpsWorkerMock.run.mockImplementation(
            async (
                type: 'readViewerData' | 'decodePageImage',
                payload: { source: Blob; query?: TPdfViewerQuery; request?: TPdfPageTileRequest },
            ) => {
                if (type === 'readViewerData') {
                    return tryRunBrowserPageOpsWithWasm('readViewerData', { source: payload.source, query: payload.query! });
                }
                return tryRunBrowserPageOpsWithWasm('decodePageImage', { source: payload.source, request: payload.request! });
            },
        );

        const pdfBlob = new RangeBlob(combined.data.byteLength, (start, end) => combined.data.slice(start, end));
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const document = await loadBrowserPdfDocument(pdfBlob);
        try {
            const page = await document.getPage(1);
            const viewport = page.getViewport({ scale: 1 });
            const canvas = createCanvas(Math.ceil(viewport.width), Math.ceil(viewport.height));
            const context = canvas.getContext('2d');
            await page.render({
                canvas: canvas as unknown as HTMLCanvasElement,
                canvasContext: context as unknown as CanvasRenderingContext2D,
                viewport,
            }).promise;
            const rendered = context.getImageData(0, 0, canvas.width, canvas.height).data;
            let sourceInk = 0;
            let renderedInk = 0;
            let mismatches = 0;
            for (let pixel = 0; pixel < source.pixels.length; pixel += 1) {
                const sourceIsInk = source.pixels[pixel] === 1;
                const renderedIsInk = rendered[pixel * 4]! < 128;
                if (sourceIsInk) {
                    sourceInk += 1;
                }
                if (renderedIsInk) {
                    renderedInk += 1;
                }
                if (sourceIsInk !== renderedIsInk) {
                    mismatches += 1;
                }
            }
            expect(canvas.width).toBe(source.width);
            expect(canvas.height).toBe(source.height);
            expect(renderedInk).toBeGreaterThan(0);
            expect(renderedInk / sourceInk).toBeCloseTo(1, 3);
            expect(mismatches).toBe(0);
            expect(pdfBlob.log.wholeReads).toBe(0);
        } finally {
            await document.loadingTask.destroy();
        }
    });
});
