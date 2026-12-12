import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { getDocument, OPS, PDFDataRangeTransport } from 'pdfjs-dist/legacy/build/pdf.mjs';
import type { PDFDocumentProxy } from 'pdfjs-dist/legacy/build/pdf.mjs';

const CHUNK_BYTES = 64 * 1024;
const PAGE_IMAGE_SIDE = 256;
const STANDARD_FONTS_DIR = join(process.cwd(), 'node_modules', 'pdfjs-dist', 'standard_fonts');
const encoder = new TextEncoder();

interface IPdfSegment {
    offset: number;
    bytes: Uint8Array;
}

interface IRenderedPage {
    operators: number[];
    imageHashes: string[];
    text: string;
}

/** Serves byte ranges and records which chunks PDF.js requested. */
class RecordingRangeTransport extends PDFDataRangeTransport {
    private readonly segments: readonly IPdfSegment[];
    private requestedChunks = new Set<number>();
    private heldRequest: { offset: number; requested: () => void; release: Promise<void> } | null = null;
    public requestedBytes = 0;

    constructor(length: number, segments: readonly IPdfSegment[], initialData: Uint8Array | null) {
        super(length, initialData);
        this.segments = segments;
    }

    override requestDataRange(begin: number, end: number) {
        this.requestedBytes += end - begin;
        for (let chunk = Math.floor(begin / CHUNK_BYTES); chunk <= Math.floor((end - 1) / CHUNK_BYTES); chunk += 1) {
            this.requestedChunks.add(chunk);
        }
        const data = new Uint8Array(end - begin);
        for (const segment of this.segments) {
            const from = Math.max(begin, segment.offset);
            const to = Math.min(end, segment.offset + segment.bytes.length);
            if (from < to) {
                data.set(segment.bytes.subarray(from - segment.offset, to - segment.offset), from - begin);
            }
        }
        const held = this.heldRequest;
        if (held && begin <= held.offset && held.offset < end) {
            this.heldRequest = null;
            held.requested();
            void held.release.then(() => this.onDataRange(begin, data));
            return;
        }
        queueMicrotask(() => this.onDataRange(begin, data));
    }

    /** Delays the response to the next request covering `offset` until released. */
    holdRequestAt(offset: number) {
        const requested = Promise.withResolvers<void>();
        const release = Promise.withResolvers<void>();
        this.heldRequest = {
            offset,
            requested: requested.resolve,
            release: release.promise,
        };
        return {
            requested: requested.promise,
            release: release.resolve,
        };
    }

    takeRequestedChunks() {
        const chunks = [...this.requestedChunks].sort((left, right) => left - right);
        this.requestedChunks = new Set();
        return chunks;
    }
}

/** Serves the packaged standard fonts to the PDF.js worker. */
class StandardFontDataFactory {
    async fetch({ filename }: { kind: string; filename: string }) {
        return new Uint8Array(await readFile(join(STANDARD_FONTS_DIR, filename)));
    }
}

/** Lays out PDF objects at explicit offsets and appends a classic xref table. */
class PdfWriter {
    readonly segments: IPdfSegment[] = [];
    readonly offsets = new Map<number, number>();
    length = 0;

    write(bytes: Uint8Array | string) {
        const data = typeof bytes === 'string' ? encoder.encode(bytes) : bytes;
        this.segments.push({
            offset: this.length,
            bytes: data,
        });
        this.length += data.length;
    }

    object(num: number, body: string) {
        this.offsets.set(num, this.length);
        this.write(`${num} 0 obj\n${body}\nendobj\n`);
    }

    stream(num: number, dict: string, data: Uint8Array | string) {
        const bytes = typeof data === 'string' ? encoder.encode(data) : data;
        this.offsets.set(num, this.length);
        this.write(`${num} 0 obj\n<< ${dict} /Length ${bytes.length} >>\nstream\n`);
        this.write(bytes);
        this.write('\nendstream\nendobj\n');
    }

    /** Moves the next object to `offset`, filling the gap with a PDF comment. */
    padTo(offset: number) {
        const gap = offset - this.length;
        if (gap < 2) {
            throw new Error(`Cannot pad ${gap} bytes`);
        }
        this.write(`%${' '.repeat(gap - 2)}\n`);
    }

    /** Writes an unreferenced stream whose zero-filled data stays sparse. */
    fillerStream(num: number, byteLength: number) {
        this.offsets.set(num, this.length);
        this.write(`${num} 0 obj\n<< /Length ${byteLength} >>\nstream\n`);
        this.length += byteLength;
        this.write('\nendstream\nendobj\n');
    }

    finish(objectOffsets: ReadonlyMap<number, number> = this.offsets) {
        const size = Math.max(...objectOffsets.keys()) + 1;
        const xrefOffset = this.length;
        let xref = `xref\n0 ${size}\n0000000000 65535 f \n`;
        for (let num = 1; num < size; num += 1) {
            const offset = objectOffsets.get(num);
            xref += offset === undefined ? '0000000000 65535 f \n' : `${String(offset).padStart(10, '0')} 00000 n \n`;
        }
        this.write(`${xref}trailer\n<< /Size ${size} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
        const bytes = new Uint8Array(this.length);
        for (const segment of this.segments) {
            bytes.set(segment.bytes, segment.offset);
        }
        return bytes;
    }
}

function pageImage(seed: number, side: number) {
    const pixels = new Uint8Array(side * side);
    for (let index = 0; index < pixels.length; index += 1) {
        pixels[index] = (index * (seed + 3) + Math.floor(index / side) * seed) & 0xff;
    }
    return pixels;
}

/**
 * Four pages, each painting its own grayscale image and a text label. Page 1's
 * image sits in the progressive prefix; the other images and page 1's Square
 * annotation appearance fill the middle chunks; every dictionary, content
 * stream and the xref table share the last chunk.
 */
function buildScanPdf() {
    const writer = new PdfWriter();
    const imageOffsets = new Map<number, number>();
    writer.write('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n');
    writer.stream(10, `/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8`, pageImage(1, 64));
    for (let page = 2; page <= 4; page += 1) {
        imageOffsets.set(page, writer.length);
        writer.stream(
            9 + page,
            `/Type /XObject /Subtype /Image /Width ${PAGE_IMAGE_SIDE} /Height ${PAGE_IMAGE_SIDE} /ColorSpace /DeviceGray /BitsPerComponent 8`,
            pageImage(page, PAGE_IMAGE_SIDE),
        );
    }
    // An unfiltered appearance is read straight from its chunk at render time.
    writer.stream(40, '/Type /XObject /Subtype /Form /BBox [0 0 40 40]', '0 0 1 rg 0 0 40 40 re f');
    const tailOffset = Math.ceil((writer.length + 1) / CHUNK_BYTES) * CHUNK_BYTES;
    writer.padTo(tailOffset);
    writer.object(1, '<< /Type /Catalog /Pages 2 0 R >>');
    writer.object(2, '<< /Type /Pages /Kids [20 0 R 21 0 R 22 0 R 23 0 R] /Count 4 >>');
    writer.object(3, '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>');
    writer.object(41, '<< /Type /Annot /Subtype /Square /Rect [200 200 240 240] /AP << /N 40 0 R >> >>');
    for (let page = 1; page <= 4; page += 1) {
        const annots = page === 1 ? ' /Annots [41 0 R]' : '';
        writer.object(
            19 + page,
            `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> /XObject << /Im 1${page - 1} 0 R >> >> /Contents 3${page - 1} 0 R${annots} >>`,
        );
        writer.stream(29 + page, '', `BT /F1 18 Tf 20 20 Td (Scan page ${page}) Tj ET q 180 0 0 180 60 60 cm /Im Do Q`);
    }
    const bytes = writer.finish();
    if (Math.floor(bytes.length / CHUNK_BYTES) !== tailOffset / CHUNK_BYTES) {
        throw new Error('The fixture tail must fit in the last chunk');
    }
    return {
        bytes,
        imageOffsets,
    };
}

async function openRangeDocument(transport: RecordingRangeTransport) {
    return getDocument({
        range: transport,
        rangeChunkSize: CHUNK_BYTES,
        disableAutoFetch: true,
        disableStream: true,
        standardFontDataUrl: 'standard_fonts/',
        useSystemFonts: false,
        useWorkerFetch: false,
        BinaryDataFactory: StandardFontDataFactory,
        verbosity: 0,
    }).promise;
}

function openSampleDocument(bytes: Uint8Array) {
    const transport = new RecordingRangeTransport(
        bytes.length,
        [
            {
                offset: 0,
                bytes,
            },
        ],
        bytes.slice(0, CHUNK_BYTES),
    );
    return {
        transport,
        document: openRangeDocument(transport),
    };
}

async function renderPage(document: PDFDocumentProxy, pageNumber: number): Promise<IRenderedPage> {
    const page = await document.getPage(pageNumber);
    const operatorList = await page.getOperatorList();
    const imageHashes = await Promise.all(
        operatorList.fnArray.flatMap((fn, index) => {
            if (fn !== OPS.paintImageXObject) {
                return [];
            }
            const objId = operatorList.argsArray[index][0] as string;
            return [
                new Promise<string>((resolve) => {
                    page.objs.get(objId, (image: { data: Uint8Array | Uint8ClampedArray } | null) => {
                        resolve(image ? createHash('sha256').update(image.data).digest('hex') : 'missing');
                    });
                }),
            ];
        }),
    );
    const textContent = await page.getTextContent();
    return {
        operators: operatorList.fnArray,
        imageHashes,
        text: textContent.items.map((item) => ('str' in item ? item.str : '')).join(''),
    };
}

async function renderPages(document: PDFDocumentProxy, pageNumbers: readonly number[]) {
    const pages = new Map<number, IRenderedPage>();
    for (const pageNumber of pageNumbers) {
        pages.set(pageNumber, await renderPage(document, pageNumber));
    }
    return pages;
}

describe('PDF.js idle range chunk release', () => {
    it('returns a range-backed document to its post-open chunks at each idle cleanup', async () => {
        const { bytes } = buildScanPdf();
        const lastChunk = Math.floor((bytes.length - 1) / CHUNK_BYTES);
        const { transport, document: documentPromise } = openSampleDocument(bytes);
        const document = await documentPromise;
        try {
            // Opening reads the xref and page tree from the last chunk only.
            expect(transport.takeRequestedChunks()).toEqual([lastChunk]);

            const reference = await renderPages(document, [1, 2, 3, 4]);
            const middleChunks = Array.from({ length: lastChunk - 1 }, (_, index) => index + 1);
            expect(transport.takeRequestedChunks()).toEqual(middleChunks);
            expect(reference.get(1)?.operators).toContain(OPS.beginAnnotation);
            expect(reference.get(3)?.text).toBe('Scan page 3');
            expect([...reference.values()].flatMap((page) => page.imageHashes)).not.toContain('missing');

            // Warm rereads stay resident until a cleanup releases them.
            expect(await renderPages(document, [4, 2])).toEqual(new Map([4, 2].map((page) => [page, reference.get(page)])));
            expect(transport.takeRequestedChunks()).toEqual([]);

            for (const order of [
                [1, 2, 3, 4],
                [3, 1, 4, 2],
                [2, 4, 1, 3],
            ]) {
                await document.cleanup();
                // Only the progressive prefix and the xref chunk stayed resident.
                const pages = await renderPages(document, order);
                expect(transport.takeRequestedChunks()).toEqual(middleChunks);
                for (const pageNumber of order) {
                    expect(pages.get(pageNumber)).toEqual(reference.get(pageNumber));
                }
            }
        } finally {
            await document.loadingTask.destroy();
        }
    });

    it('keeps the chunks of a running page evaluation until an idle cleanup', async () => {
        const { bytes, imageOffsets } = buildScanPdf();
        const reference = await (async () => {
            const { document: documentPromise } = openSampleDocument(bytes);
            const document = await documentPromise;
            try {
                return await renderPage(document, 3);
            } finally {
                await document.loadingTask.destroy();
            }
        })();

        const { transport, document: documentPromise } = openSampleDocument(bytes);
        const document = await documentPromise;
        let held: ReturnType<RecordingRangeTransport['holdRequestAt']> | null = null;
        try {
            await renderPage(document, 2);
            held = transport.holdRequestAt((imageOffsets.get(3) ?? 0) + PAGE_IMAGE_SIDE * PAGE_IMAGE_SIDE);
            // Page 3's evaluation waits in the worker for the rest of its image.
            const page = await document.getPage(3);
            const evaluation = page.getOperatorList();
            await held.requested;
            const cleanupError = await document.cleanup().then(
                () => null,
                (error: unknown) => String(error),
            );
            // The worker cleaned up its caches; the display layer defers the page.
            expect(cleanupError).toContain('Page 3 is currently rendering');
            held.release();
            expect((await evaluation).fnArray).toEqual(reference.operators);
            expect(await renderPage(document, 3)).toEqual(reference);

            transport.takeRequestedChunks();
            await document.cleanup();
            expect(await renderPage(document, 3)).toEqual(reference);
            expect(transport.takeRequestedChunks().length).toBeGreaterThan(0);
        } finally {
            held?.release();
            await document.loadingTask.destroy();
        }
    });

    it('skips an unreadable object instead of loading a whole large range-backed file', async () => {
        const writer = new PdfWriter();
        writer.write('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n');
        writer.stream(
            5,
            '/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8',
            new Uint8Array([0, 85, 170, 255]),
        );
        // Zero bytes are PDF whitespace, so the gap must sit inside a stream.
        writer.fillerStream(7, 40 * 1024 * 1024);
        writer.object(1, '<< /Type /Catalog /Pages 2 0 R >>');
        writer.object(2, '<< /Type /Pages /Kids [3 0 R] /Count 1 >>');
        writer.object(
            3,
            '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Bad 6 0 R /Good 5 0 R >> >> /Contents 4 0 R >>',
        );
        writer.stream(4, '', 'q 50 0 0 50 0 0 cm /Bad Do Q q 50 0 0 50 50 50 cm /Good Do Q');
        // Object 6's xref entry points at object 5, so fetching it fails.
        const objectOffsets = new Map(writer.offsets);
        objectOffsets.set(6, writer.offsets.get(5) ?? 0);
        const bytes = writer.finish(objectOffsets);
        const transport = new RecordingRangeTransport(
            bytes.length,
            [
                {
                    offset: 0,
                    bytes,
                },
            ],
            bytes.slice(0, CHUNK_BYTES),
        );
        const document = await openRangeDocument(transport);
        try {
            expect(bytes.length).toBeGreaterThan(32 * 1024 * 1024);
            const page = await renderPage(document, 1);
            expect(page.imageHashes).toHaveLength(1);
            expect(page.imageHashes).not.toContain('missing');
            expect(transport.requestedBytes).toBeLessThan(2 * 1024 * 1024);
        } finally {
            await document.loadingTask.destroy();
        }
    });
});
