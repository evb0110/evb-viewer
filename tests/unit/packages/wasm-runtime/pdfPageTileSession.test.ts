import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFName } from 'pdf-lib';
import { describe, expect, it, vi } from 'vitest';
import { WASM_REQUEST_ALLOCATION_ABI_VERSION } from '@contracts/getCheckedWasmMemoryView';
import type { TPdfPageTileRequest } from '@contracts/pdfPageImage';
import {
    createPdfPageTileRunner,
    decodePdfViewerSliceResponse,
    encodePdfViewerSliceOptions,
    openPdfPageTileSession,
    renderPdfPageTile,
} from '@wasm-runtime/pdfPageTile';

const TILE_WASM_BYTES = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')));
const TILE_MODULE = new WebAssembly.Module(TILE_WASM_BYTES);

function buildSinglePageColoredPdf(): Uint8Array {
    const content = ['0.15 0.35 0.75 rg 0 0 100 100 re f', '0.9 0.2 0.1 rg 10 20 80 30 re f', '0.1 0.8 0.3 rg 40 55 50 35 re f'].join('\n');
    const objects = [
        `<< /Length ${content.length} >>\nstream\n${content}\nendstream`,
        '<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents 1 0 R >>',
        '<< /Type /Pages /Kids [2 0 R] /Count 1 >>',
        '<< /Type /Catalog /Pages 3 0 R >>',
    ];
    let body = '%PDF-1.7\n';
    const offsets = [0];
    for (let index = 0; index < objects.length; index += 1) {
        offsets.push(body.length);
        body += `${index + 1} 0 obj\n${objects[index]}\nendobj\n`;
    }
    const xrefOffset = body.length;
    body += `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        body += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    body += `trailer\n<< /Size ${offsets.length} /Root 4 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return new TextEncoder().encode(body);
}

function makeTileRequest(overrides: Partial<TPdfPageTileRequest> = {}): TPdfPageTileRequest {
    return {
        pageNumber: 1,
        width: 64,
        height: 64,
        matrix: [1, 0, 0, -1, 0, 100],
        opaque: true,
        intent: 'display',
        ...overrides,
    };
}

describe('pdfPageTile reusable session', () => {
    it('reuses large image memory across translated native-resolution tiles', async () => {
        const pdf = await PDFDocument.create();
        const width = 5000;
        const height = 4000;
        // Each one bit in Group 4 repeats the all-white reference line.
        // Inverting the samples makes a missed image obvious on white.
        const image = pdf.context.stream(new Uint8Array(height / 8).fill(255), {
            Type: 'XObject',
            Subtype: 'Image',
            Width: width,
            Height: height,
            ColorSpace: 'DeviceGray',
            BitsPerComponent: 1,
            Filter: 'CCITTFaxDecode',
            DecodeParms: { K: -1, Columns: width, Rows: height, EndOfBlock: false, BlackIs1: true },
        });
        const sheet = pdf.addPage([width, height]);
        sheet.node.set(PDFName.of('Resources'), pdf.context.obj({ XObject: { Im: pdf.context.register(image) } }));
        sheet.node.set(PDFName.of('Contents'), pdf.context.register(pdf.context.stream(`q ${width} 0 0 ${height} 0 0 cm /Im Do Q`)));
        const session = openPdfPageTileSession(TILE_MODULE, await pdf.save());
        try {
            const sizes = [0, 1500, 3000].map((x) => {
                const pixels = session.render(makeTileRequest({ width: 2000, height: 2000, matrix: [1, 0, 0, -1, -x, height] }));
                expect(Array.from(pixels.subarray(0, 4))).toEqual([0, 0, 0, 255]);
                return session.memory!.buffer.byteLength;
            });
            // Allow allocator overhead but no second 80 MB source pixmap.
            expect(Math.max(...sizes) - sizes[0]!).toBeLessThan(16 * 1024 * 1024);
        } finally {
            session.close();
        }
    });

    it('encodes all slice options independent of matrix, size, and backdrop', () => {
        const base = makeTileRequest({
            box: 'view',
            layerPolicy: 'intent-usage',
            layerIntent: 'print',
            hiddenAnnotationIds: ['a1', 'a2'],
            annotationId: 'a3',
        });
        const sameSliceDifferentRender = makeTileRequest({
            ...base,
            pageNumber: 9,
            width: 1024,
            height: 512,
            matrix: [8.33, 0, 0, -8.33, -1024, 6600],
            opaque: false,
        });
        expect(encodePdfViewerSliceOptions(base)).toEqual(encodePdfViewerSliceOptions(sameSliceDifferentRender));

        const variants: TPdfPageTileRequest[] = [
            { ...base, intent: 'print' },
            { ...base, box: 'media' },
            { ...base, layerPolicy: 'pdf-default' },
            { ...base, layerIntent: 'display' },
            { ...base, hiddenAnnotationIds: ['a1'] },
            { ...base, annotationId: 'a4' },
            makeTileRequest({ intent: 'none', stamp: { num: 7, gen: 0 } }),
            makeTileRequest({
                edits: {
                    documents: ['JVBERi0xLjQK'],
                    entries: [{ action: 'delete', id: 'a1' }],
                },
            }),
        ];
        const baseEncoded = new TextDecoder().decode(encodePdfViewerSliceOptions(base));
        expect(baseEncoded).toContain('"layerPolicy":"intent-usage"');
        expect(baseEncoded).toContain('"layerIntent":"print"');
        for (const variant of variants) {
            expect(new TextDecoder().decode(encodePdfViewerSliceOptions(variant))).not.toBe(baseEncoded);
        }
    });

    it('reuses one open evb-pdf-tile instance across translated, scaled, opaque/transparent, and single and multi-tile renders with exact pixels', () => {
        const slice = buildSinglePageColoredPdf();
        const session = openPdfPageTileSession(TILE_MODULE, slice);
        try {
            expect(session.closed).toBe(false);
            expect(session.memory).toBeInstanceOf(WebAssembly.Memory);

            const requests: TPdfPageTileRequest[] = [
                makeTileRequest({ width: 50, height: 50, matrix: [1, 0, 0, -1, 0, 100], opaque: true }),
                makeTileRequest({ width: 50, height: 50, matrix: [1, 0, 0, -1, -50, 100], opaque: true }),
                makeTileRequest({ width: 50, height: 50, matrix: [1, 0, 0, -1, -50, 50], opaque: false }),
                makeTileRequest({ width: 128, height: 96, matrix: [4, 0, 0, -4, -120, 360], opaque: true }),
                // A Retina viewport fits one tile, the larger sheet crosses a seam.
                makeTileRequest({ width: 2048, height: 2048, matrix: [20.48, 0, 0, -20.48, 0, 2048], opaque: true }),
                makeTileRequest({ width: 3072, height: 3072, matrix: [30.72, 0, 0, -30.72, 0, 3072], opaque: true }),
            ];

            for (const req of requests) {
                const reusedPixels = session.render(req);
                const freshPixels = renderPdfPageTile(TILE_MODULE, slice, req);
                expect(reusedPixels.byteLength).toBe(req.width * req.height * 4);
                expect(Buffer.compare(reusedPixels, freshPixels)).toBe(0);
            }
        } finally {
            session.close();
            session.close(); // idempotent
        }
        expect(session.closed).toBe(true);
        expect(session.memory).toBeNull();
        expect(() => session.render(makeTileRequest())).toThrow('PDF tile session is closed');
    });

    it('fits a 4K viewport into one pass and uses bounded overlapping tiles with exact seam pixels for larger renders', () => {
        const memory = new WebAssembly.Memory({ initial: 520 });
        const renderSizes: Array<[number, number]> = [];
        let lastOutputLength = 0;
        const fakeExports: WebAssembly.Exports = {
            memory,
            evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
            evb_pdf_tile_alloc: (_len: number) => 64,
            evb_pdf_tile_free: (_ptr: number, _len: number) => undefined,
            evb_pdf_tile_run: (ptr: number, _len: number) => {
                const view = new DataView(memory.buffer, ptr, 72);
                const op = view.getUint32(8, true);
                if (op === 2) {
                    const w = view.getUint32(12, true);
                    const h = view.getUint32(16, true);
                    expect(w * h).toBeLessThanOrEqual(8_500_000);
                    renderSizes.push([w, h]);
                    lastOutputLength = w * h * 4;
                } else {
                    lastOutputLength = 0;
                }
                return 0;
            },
            evb_pdf_tile_output_ptr: () => 256,
            evb_pdf_tile_output_len: () => lastOutputLength,
            evb_pdf_tile_error_ptr: () => 0,
            evb_pdf_tile_error_len: () => 0,
        };

        const instanceSpy = vi.spyOn(WebAssembly, 'Instance').mockImplementation(function () {
            return { exports: fakeExports } as unknown as WebAssembly.Instance;
        } as unknown as typeof WebAssembly.Instance);
        try {
            const session = openPdfPageTileSession(TILE_MODULE, new Uint8Array([1, 2, 3, 4]));
            try {
                for (const [width, height, expectedSubtiles] of [
                    [2048, 2048, 1],
                    [3000, 3000, 2],
                    [3840, 2160, 1],
                    [4144, 2000, 1],
                    [4096, 4096, 2],
                    [4096, 1024, 1],
                    [8192, 1024, 1],
                    [32_768, 512, 2],
                ] as const) {
                    renderSizes.length = 0;
                    const pixels = session.render(makeTileRequest({ width, height }));
                    expect(pixels.byteLength).toBe(width * height * 4);
                    expect(renderSizes.length).toBe(expectedSubtiles);
                }
            } finally {
                session.close();
            }
        } finally {
            instanceSpy.mockRestore();
        }

        // Verify bit-exact pixel parity across the horizontal seam on the real WASM module.
        const slice = buildSinglePageColoredPdf();
        const session = openPdfPageTileSession(TILE_MODULE, slice);
        try {
            const full = session.render(
                makeTileRequest({ width: 3072, height: 3072, matrix: [30.72, 0, 0, -30.72, 0, 3072], opaque: true }),
            );
            const seamY = 1536 - 16;
            const seamRef = session.render(
                makeTileRequest({ width: 64, height: 32, matrix: [30.72, 0, 0, -30.72, -512, 3072 - seamY], opaque: true }),
            );
            for (let row = 0; row < 32; row += 1) {
                const fullStart = ((seamY + row) * 3072 + 512) * 4;
                expect(
                    Buffer.compare(full.subarray(fullStart, fullStart + 64 * 4), seamRef.subarray(row * 64 * 4, (row + 1) * 64 * 4)),
                ).toBe(0);
            }
        } finally {
            session.close();
        }
    });

    it('discards the session on render errors without allowing reuse and preserves slice response bounds', () => {
        const slice = buildSinglePageColoredPdf();
        const session = openPdfPageTileSession(TILE_MODULE, slice);
        // Singular matrix rejected by Rust validation must poison/close the session.
        expect(() => session.render(makeTileRequest({ matrix: [0, 0, 0, 0, 0, 0] }))).toThrow();
        expect(session.closed).toBe(true);
        expect(session.memory).toBeNull();
        expect(() => session.render(makeTileRequest())).toThrow('PDF tile session is closed');

        const sessionInvalidDims = openPdfPageTileSession(TILE_MODULE, slice);
        expect(() => sessionInvalidDims.render(makeTileRequest({ width: 0, height: 10 }))).toThrow('Invalid PDF tile dimensions');
        expect(sessionInvalidDims.closed).toBe(true);

        expect(() => decodePdfViewerSliceResponse(new Uint8Array(4))).toThrow();
    });

    it('drops a trapped instance without calling OP_CLOSE or free and propagates WebAssembly.RuntimeError', () => {
        const memory = new WebAssembly.Memory({ initial: 2 });
        const opsSeen: number[] = [];
        let freeCalls = 0;
        const fakeExports: WebAssembly.Exports = {
            memory,
            evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
            evb_pdf_tile_alloc: (_len: number) => 64,
            evb_pdf_tile_free: (_ptr: number, _len: number) => {
                freeCalls += 1;
            },
            evb_pdf_tile_run: (ptr: number, _len: number) => {
                const view = new DataView(memory.buffer, ptr, 12);
                const op = view.getUint32(8, true);
                opsSeen.push(op);
                if (op === 2) {
                    throw new WebAssembly.RuntimeError('synthetic OOM trap');
                }
                return 0;
            },
            evb_pdf_tile_output_ptr: () => 0,
            evb_pdf_tile_output_len: () => 0,
            evb_pdf_tile_error_ptr: () => 0,
            evb_pdf_tile_error_len: () => 0,
        };

        const instanceSpy = vi.spyOn(WebAssembly, 'Instance').mockImplementation(function () {
            return { exports: fakeExports } as unknown as WebAssembly.Instance;
        } as unknown as typeof WebAssembly.Instance);
        try {
            const session = openPdfPageTileSession(TILE_MODULE, new Uint8Array([1, 2, 3, 4]));
            expect(opsSeen).toEqual([1]);
            expect(freeCalls).toBe(1);

            expect(() => session.render(makeTileRequest({ width: 8, height: 8 }))).toThrow(WebAssembly.RuntimeError);
            expect(session.closed).toBe(true);
            expect(session.memory).toBeNull();
            // Trap must skip free and must never invoke OP_CLOSE (op 3) even on subsequent close().
            session.close();
            expect(opsSeen).toEqual([1, 2]);
            expect(freeCalls).toBe(1);
        } finally {
            instanceSpy.mockRestore();
        }
    });

    it('pools one WebAssembly.Instance across sequential pages in createPdfPageTileRunner and checks AbortSignal between subtiles', () => {
        const memory = new WebAssembly.Memory({ initial: 256 });
        const opsSeen: number[] = [];
        let instantiateCount = 0;
        let lastOutputLength = 0;
        const fakeExports: WebAssembly.Exports = {
            memory,
            evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
            evb_pdf_tile_alloc: (_len: number) => 64,
            evb_pdf_tile_free: (_ptr: number, _len: number) => undefined,
            evb_pdf_tile_run: (ptr: number, _len: number) => {
                const view = new DataView(memory.buffer, ptr, 72);
                const op = view.getUint32(8, true);
                opsSeen.push(op);
                if (op === 2) {
                    const w = view.getUint32(12, true);
                    const h = view.getUint32(16, true);
                    lastOutputLength = w * h * 4;
                } else {
                    lastOutputLength = 0;
                }
                return 0;
            },
            evb_pdf_tile_output_ptr: () => 256,
            evb_pdf_tile_output_len: () => lastOutputLength,
            evb_pdf_tile_error_ptr: () => 0,
            evb_pdf_tile_error_len: () => 0,
        };

        const instanceSpy = vi.spyOn(WebAssembly, 'Instance').mockImplementation(function () {
            instantiateCount += 1;
            return { exports: fakeExports } as unknown as WebAssembly.Instance;
        } as unknown as typeof WebAssembly.Instance);
        try {
            const tileRunner = createPdfPageTileRunner(TILE_MODULE, { highWaterBytes: 64 * 1024 * 1024 });
            try {
                const first = tileRunner.openSlice(new Uint8Array([1, 2, 3, 4]));
                first.render(makeTileRequest({ width: 16, height: 16 }));
                first.close();

                const second = tileRunner.openSlice(new Uint8Array([5, 6, 7, 8]));
                second.render(makeTileRequest({ width: 16, height: 16 }));
                expect(instantiateCount).toBe(1);
                expect(opsSeen).toEqual([1, 2, 3, 1, 2]);

                // AbortSignal checked between subtiles stops before rendering the remaining subtiles.
                const abortController = new AbortController();
                abortController.abort(new DOMException('stopped', 'AbortError'));
                expect(() => second.render(makeTileRequest({ width: 3000, height: 3000 }), abortController.signal)).toThrow('stopped');
                // Aborting does not poison or close the pooled session.
                expect(second.closed).toBe(false);
                second.close();
            } finally {
                tileRunner.dispose();
            }
        } finally {
            instanceSpy.mockRestore();
        }
    });
});
