import '@electron/features/search/domPolyfill';
import {describe, expect, it} from 'vitest';
import {getDocument, PDFDataRangeTransport} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {createStaleRevisionError} from '@contracts/documentMutationErrors';
import {markUnprovenNativeTermination} from '@contracts/nativeErrors';
import {resolve} from 'node:path';
import {selectOcrPagesByExistingText} from '@ocr-core/selectOcrPagesByExistingText';
import {readPdfjsPageText, resolvePdfjsPageCropStatus, type IPdfjsPageTextSource} from '@pdf-core/pdfjsPageText';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';

function buildSyntheticPdf({
    pagesExtra = '',
    pageExtra = '',
    content = '',
    resourcesExtra = '',
    extraObjects = [],
}: {
    pagesExtra?: string;
    pageExtra?: string;
    content?: string;
    resourcesExtra?: string;
    extraObjects?: string[];
}) {
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        `2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 ${pagesExtra} >>\nendobj\n`,
        `3 0 obj\n<< /Type /Page /Parent 2 0 R ${pageExtra} /Resources << /Font << /F1 5 0 R >> ${resourcesExtra} >> /Contents 4 0 R >>\nendobj\n`,
        `4 0 obj\n<< /Length ${content.length} >>\nstream\n${content}\nendstream\nendobj\n`,
        '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
        ...extraObjects,
    ];
    let pdf = '%PDF-1.5\n';
    const offsets = [0];
    for (const obj of objects) {
        offsets.push(pdf.length);
        pdf += obj;
    }
    const xrefOffset = pdf.length;
    pdf += `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        pdf += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    pdf += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return new Uint8Array(Array.from(pdf, (ch) => ch.charCodeAt(0) & 0xff));
}

interface ISparseSegment {
    offset: number;
    bytes: Uint8Array;
}

class SparseRangeTransport extends PDFDataRangeTransport {
    private readonly segments: readonly ISparseSegment[];
    public requestCount = 0;
    public requestedBytes = 0;

    constructor(totalLength: number, segments: readonly ISparseSegment[]) {
        super(totalLength, null);
        this.segments = segments;
    }

    override requestDataRange(begin: number, end: number) {
        const clampedBegin = Math.max(0, begin);
        const clampedEnd = Math.min(this.length, end);
        const length = Math.max(0, clampedEnd - clampedBegin);
        this.requestCount += 1;
        this.requestedBytes += length;
        const chunk = new Uint8Array(length);
        for (const segment of this.segments) {
            const segEnd = segment.offset + segment.bytes.length;
            const overlapStart = Math.max(clampedBegin, segment.offset);
            const overlapEnd = Math.min(clampedEnd, segEnd);
            if (overlapStart < overlapEnd) {
                chunk.set(segment.bytes.subarray(overlapStart - segment.offset, overlapEnd - segment.offset), overlapStart - clampedBegin);
            }
        }
        queueMicrotask(() => {
            this.onDataRange(clampedBegin, chunk);
        });
    }
}

function encodeUnsignedBigEndian(value: number, byteWidth: number): Uint8Array {
    const out = new Uint8Array(byteWidth);
    let remaining = BigInt(value);
    for (let index = byteWidth - 1; index >= 0; index -= 1) {
        out[index] = Number(remaining & 0xffn);
        remaining >>= 8n;
    }
    return out;
}

function buildSparseOver4GiBCroppedPdf(content: string) {
    const encoder = new TextEncoder();
    const catalogOffset = 4_500_000_512;
    const segments: ISparseSegment[] = [];
    const header = encoder.encode('%PDF-1.5\n%\xE2\xE3\xCF\xD3\n');
    segments.push({offset: 0, bytes: header});

    const fillerOffset = header.length;
    const fillerFooter = encoder.encode('\nendstream\nendobj\n');
    let fillerLength = catalogOffset - fillerOffset - fillerFooter.length - 64;
    let fillerHeader = new Uint8Array(0);
    for (let i = 0; i < 16; i += 1) {
        fillerHeader = encoder.encode(`6 0 obj\n<< /Length ${fillerLength} >>\nstream\n`);
        const nextLength = catalogOffset - fillerOffset - fillerHeader.length - fillerFooter.length;
        if (nextLength === fillerLength) {
            break;
        }
        fillerLength = nextLength;
    }
    segments.push({offset: fillerOffset, bytes: fillerHeader});
    segments.push({offset: catalogOffset - fillerFooter.length, bytes: fillerFooter});

    let cursor = catalogOffset;
    const pushSegment = (text: string) => {
        const offset = cursor;
        const bytes = encoder.encode(text);
        segments.push({offset, bytes});
        cursor += bytes.length;
        return offset;
    };

    const obj1Offset = pushSegment('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
    const obj2Offset = pushSegment(
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 600 800] /CropBox [100 100 500 700] >>\nendobj\n',
    );
    const obj3Offset = pushSegment(
        '3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n',
    );
    const obj4Offset = pushSegment(`4 0 obj\n<< /Length ${content.length} >>\nstream\n${content}\nendstream\nendobj\n`);
    const obj5Offset = pushSegment('5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n');

    const xrefOffset = cursor;
    const offsetWidth = 5;
    const entries: Array<[number, number, number]> = [
        [0, 0, 65535],
        [1, obj1Offset, 0],
        [1, obj2Offset, 0],
        [1, obj3Offset, 0],
        [1, obj4Offset, 0],
        [1, obj5Offset, 0],
        [1, fillerOffset, 0],
        [1, xrefOffset, 0],
    ];
    const rowWidth = 1 + offsetWidth + 2;
    const xrefStream = new Uint8Array(entries.length * rowWidth);
    for (let i = 0; i < entries.length; i += 1) {
        const [type, offset, gen] = entries[i]!;
        const start = i * rowWidth;
        xrefStream[start] = type;
        xrefStream.set(encodeUnsignedBigEndian(offset, offsetWidth), start + 1);
        xrefStream.set(encodeUnsignedBigEndian(gen, 2), start + 1 + offsetWidth);
    }

    const xrefHeader = encoder.encode(
        `7 0 obj\n<< /Type /XRef /W [1 ${offsetWidth} 2] /Size ${entries.length} /Root 1 0 R /Length ${xrefStream.length} >>\nstream\n`,
    );
    const xrefFooter = encoder.encode(`\nendstream\nendobj\nstartxref\n${xrefOffset}\n%%EOF\n`);
    segments.push({offset: cursor, bytes: xrefHeader});
    cursor += xrefHeader.length;
    segments.push({offset: cursor, bytes: xrefStream});
    cursor += xrefStream.length;
    segments.push({offset: cursor, bytes: xrefFooter});
    cursor += xrefFooter.length;
    return {segments, totalLength: cursor};
}

describe('shared pdfjsPageText owner', () => {
    it('reads cropped-only authored text in ocr-probe and catalog while keeping visible-search clipped and page.view untouched', async () => {
        const data = buildSyntheticPdf({
            pagesExtra: '/MediaBox [0 0 600 800] /CropBox [100 100 500 700]',
            content: 'BT /F1 12 Tf 15 760 Td (HIDDEN NATIVE) Tj ET',
        });
        const loadingTask = getDocument({data, useWorkerFetch: false});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const viewBefore = page.view.slice();
            const viewportBefore = page.getViewport({scale: 1});

            const [ocrProbe, catalog, visibleSearch] = await Promise.all([
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'}),
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'}),
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'}),
            ]);

            expect(ocrProbe).toEqual({status: 'available', text: 'HIDDEN NATIVE'});
            expect(catalog).toEqual({status: 'available', text: 'HIDDEN NATIVE'});
            expect(visibleSearch).toEqual({status: 'available', text: ''});
            expect(page.view).toEqual(viewBefore);
            expect(page.getViewport({scale: 1}).width).toBe(viewportBefore.width);
            expect(page.getViewport({scale: 1}).height).toBe(viewportBefore.height);

            // Cropped-only authored text keeps the page out of OCR across all 3 policies.
            const visibility = new Map([
                [
                    1,
                    {
                        pageNumber: 1,
                        evbOcrLayer: false,
                        paintedText: true,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: null,
                        imageCoverage: 0,
                        bitonalImageCoverage: 0,
                        rotation: 0 as const,
                    },
                ],
            ]);
            for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
                const texts = new Map<number, string>();
                if (ocrProbe.status === 'available') {
                    texts.set(1, ocrProbe.text);
                }
                const selected = selectOcrPagesByExistingText({
                    pages: [{pageNumber: 1, languages: ['eng']}],
                    supersessionPolicy: policy,
                    visibility,
                    texts,
                });
                expect(selected.pages).toEqual([]);
            }
        } finally {
            await loadingTask.destroy();
        }
    });

    it('honors opt-in ActualText in ocr-probe and catalog while leaving visible-search and default view unchanged', async () => {
        const data = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            resourcesExtra: '/Properties << /MC0 6 0 R >>',
            content: [
                'BT /F1 12 Tf 50 700 Td',
                '/Span << /ActualText (LOGICAL REPLACEMENT) >> BDC (PAINTED GLYPHS) Tj EMC',
                '0 -20 Td /Span /MC0 BDC (RAW) Tj EMC',
                '0 -20 Td (o) Tj /Span << /ActualText (ffi) >> BDC (X) Tj EMC (ce) Tj',
                '0 -20 Td /Span << /ActualText () >> BDC (DROP) Tj EMC',
                '0 -20 Td /Span << /ActualText <FEFF00480065006C006C006F002005E905DC05D505DD> >> BDC (BIDI) Tj EMC',
                'ET',
            ].join(' '),
            extraObjects: ['6 0 obj\n<< /ActualText (NAMED PROP) >>\nendobj\n'],
        });
        const loadingTask = getDocument({data, useWorkerFetch: false});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);

            const [ocrProbe, visibleSearch] = await Promise.all([
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'}),
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'}),
            ]);

            expect(ocrProbe.status).toBe('available');
            if (ocrProbe.status === 'available') {
                expect(ocrProbe.text).toContain('LOGICAL REPLACEMENT');
                expect(ocrProbe.text).toContain('NAMED PROP');
                expect(ocrProbe.text).toContain('office');
                expect(ocrProbe.text).toContain('Hello \u05E9\u05DC\u05D5\u05DD');
                expect(ocrProbe.text).not.toContain('PAINTED GLYPHS');
                expect(ocrProbe.text).not.toContain('DROP');
            }

            expect(visibleSearch.status).toBe('available');
            if (visibleSearch.status === 'available') {
                expect(visibleSearch.text).toContain('PAINTED GLYPHS');
                expect(visibleSearch.text).not.toContain('LOGICAL REPLACEMENT');
            }
        } finally {
            await loadingTask.destroy();
        }
    });

    it('returns discriminated unavailable status on unsupported ActualText and extraction failures, and propagates abort/stale/unproven errors', async () => {
        const unassociated = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            content: '/Span << /ActualText (VECTOR LOGO) >> BDC 0 0 10 10 re f EMC',
        });
        const loadingTask = getDocument({data: unassociated, useWorkerFetch: false});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'});
            expect(result).toEqual({
                status: 'unavailable',
                reason: 'unsupported-actual-text',
                message: expect.stringContaining('/ActualText'),
            });
        } finally {
            await loadingTask.destroy();
        }

        // Literal text equal to the legacy sentinel is still status: 'available'.
        const literalSentinel = '[text-probe-unavailable]';
        const literalSentinelPage: IPdfjsPageTextSource = {
            getTextContent: async () => ({
                items: [{str: literalSentinel, dir: 'ltr', hasEOL: false}],
            }),
        };
        expect(await readPdfjsPageText(literalSentinelPage, {purpose: 'ocr-probe'})).toEqual({
            status: 'available',
            text: literalSentinel,
        });

        // Ordinary extraction failure returns status: 'unavailable' (never '').
        const brokenPage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw new Error('corrupt content stream');
            },
        };
        expect(await readPdfjsPageText(brokenPage, {purpose: 'ocr-probe'})).toEqual({
            status: 'unavailable',
            reason: 'extraction-failed',
            message: 'corrupt content stream',
        });

        // Abort, stale revision, and unproven termination always propagate.
        const controller = new AbortController();
        controller.abort(new DOMException('aborted', 'AbortError'));
        await expect(readPdfjsPageText(literalSentinelPage, {purpose: 'ocr-probe', signal: controller.signal})).rejects.toMatchObject({
            name: 'AbortError',
        });

        const stalePage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw createStaleRevisionError({message: 'Document revision changed during read'});
            },
        };
        await expect(readPdfjsPageText(stalePage, {purpose: 'ocr-probe'})).rejects.toThrow();

        const unprovenPage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw markUnprovenNativeTermination(new Error('process still running'), 'pid alive');
            },
        };
        await expect(readPdfjsPageText(unprovenPage, {purpose: 'ocr-probe'})).rejects.toThrow('process still running');
    });

    it('reads cropped-only and ActualText content from a >4 GiB sparse wide-xref PDF via bounded ranges', async () => {
        const {segments, totalLength} = buildSparseOver4GiBCroppedPdf(
            'BT /F1 12 Tf 15 760 Td /Span << /ActualText (SPARSE MEDIA ACTUALTEXT) >> BDC (CROPPED GLYPHS) Tj EMC ET',
        );
        const range = new SparseRangeTransport(totalLength, segments);
        const loadingTask = getDocument({
            range,
            rangeChunkSize: 65_536,
            disableAutoFetch: true,
            disableStream: true,
            useWorkerFetch: false,
        });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const [viewResult, mediaResult] = await Promise.all([
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'}),
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'}),
            ]);
            expect(viewResult).toEqual({status: 'available', text: ''});
            expect(mediaResult).toEqual({status: 'available', text: 'SPARSE MEDIA ACTUALTEXT'});
            expect(range.requestedBytes).toBeLessThanOrEqual(2 * 1024 * 1024);
        } finally {
            await loadingTask.destroy();
        }
    });

    it('S1: extracts visible/printable Stamp and text-widget appearance text in ocr-probe and skips page 1 under all policies', async () => {
        const apStream = 'BT /F1 12 Tf 10 15 Td (Author note) Tj ET';
        const hiddenStream = 'BT /F1 12 Tf 10 15 Td (Hidden note) Tj ET';
        const noViewStream = 'BT /F1 12 Tf 10 15 Td (NoView note) Tj ET';

        const fixtures = [
            {
                name: 'printable Stamp',
                data: buildSyntheticPdf({
                    pageExtra: '/MediaBox [0 0 600 800] /Annots [6 0 R 8 0 R 10 0 R]',
                    content: '',
                    extraObjects: [
                        '6 0 obj\n<< /Type /Annot /Subtype /Stamp /F 4 /Rect [50 700 250 740] /AP << /N 7 0 R >> >>\nendobj\n',
                        `7 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${apStream.length} >>\nstream\n${apStream}\nendstream\nendobj\n`,
                        '8 0 obj\n<< /Type /Annot /Subtype /Stamp /F 6 /Rect [50 640 250 680] /AP << /N 9 0 R >> >>\nendobj\n',
                        `9 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${hiddenStream.length} >>\nstream\n${hiddenStream}\nendstream\nendobj\n`,
                        '10 0 obj\n<< /Type /Annot /Subtype /Stamp /F 36 /Rect [50 580 250 620] /AP << /N 11 0 R >> >>\nendobj\n',
                        `11 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${noViewStream.length} >>\nstream\n${noViewStream}\nendstream\nendobj\n`,
                    ],
                }),
            },
            {
                name: 'text-widget appearance',
                data: buildSyntheticPdf({
                    pageExtra: '/MediaBox [0 0 600 800] /Annots [6 0 R]',
                    content: '',
                    extraObjects: [
                        '6 0 obj\n<< /Type /Annot /Subtype /Widget /FT /Tx /T (NoteField) /V (Author note) /F 4 /Rect [50 700 250 740] /AP << /N 7 0 R >> >>\nendobj\n',
                        `7 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${apStream.length} >>\nstream\n${apStream}\nendstream\nendobj\n`,
                    ],
                }),
            },
        ];

        for (const fixture of fixtures) {
            const loadingTask = getDocument({data: fixture.data, useWorkerFetch: false, stopAtErrors: true});
            try {
                const doc = await loadingTask.promise;
                const page = await doc.getPage(1);
                const [ocrProbe, catalog, visibleSearch] = await Promise.all([
                    readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'}),
                    readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'}),
                    readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'}),
                ]);
                expect(ocrProbe, fixture.name).toEqual({status: 'available', text: 'Author note'});
                expect(catalog, fixture.name).toEqual({status: 'available', text: 'Author note'});
                expect(visibleSearch, fixture.name).toEqual({status: 'available', text: ''});

                const visibility = new Map([
                    [
                        1,
                        {
                            pageNumber: 1,
                            evbOcrLayer: false,
                            paintedText: false,
                            hiddenText: false,
                            uncertain: null,
                            unsupported: null,
                            evbOcrLines: null,
                            imageCoverage: 0,
                            bitonalImageCoverage: 0,
                            rotation: 0 as const,
                        },
                    ],
                ]);
                for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
                    const selected = selectOcrPagesByExistingText({
                        pages: [{pageNumber: 1, languages: ['eng']}],
                        supersessionPolicy: policy,
                        visibility,
                        texts: new Map([[1, ocrProbe.status === 'available' ? ocrProbe.text : '']]),
                    });
                    expect(selected.pages, `${fixture.name} under ${policy}`).toEqual([]);
                }
            } finally {
                await loadingTask.destroy();
            }
        }
    });

    it('S2: extracts reused off-page-then-on-page Form and reused space-glyph ActualText Form', async () => {
        const invoiceForm = 'BT /F1 12 Tf 10 10 Td (Invoice) Tj ET';
        const offThenOn = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            resourcesExtra: '/XObject << /Fm1 6 0 R >>',
            content: 'q 1 0 0 1 -500 0 cm /Fm1 Do Q q 1 0 0 1 50 700 cm /Fm1 Do Q',
            extraObjects: [
                `6 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${invoiceForm.length} >>\nstream\n${invoiceForm}\nendstream\nendobj\n`,
            ],
        });
        let loadingTask = getDocument({data: offThenOn, useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'})).toEqual({
                status: 'available',
                text: 'Invoice',
            });
        } finally {
            await loadingTask.destroy();
        }

        const spaceForm = 'BT /F1 12 Tf 50 700 Td ( ) Tj ET';
        const spaceActualText = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            resourcesExtra: '/XObject << /FmSpace 6 0 R >>',
            content: '/FmSpace Do /Span << /ActualText (Payment) >> BDC /FmSpace Do EMC',
            extraObjects: [
                `6 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 600 800] /Resources << /Font << /F1 5 0 R >> >> /Length ${spaceForm.length} >>\nstream\n${spaceForm}\nendstream\nendobj\n`,
            ],
        });
        loadingTask = getDocument({data: spaceActualText, useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'})).toEqual({
                status: 'available',
                text: 'Payment',
            });
        } finally {
            await loadingTask.destroy();
        }
    });

    it('S4: stops streaming and cancels reader immediately when a single oversized page crosses maxOutputBytes', async () => {
        let chunksProduced = 0;
        let cancelled = false;
        const oversizedStreamingPage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw new Error('should use streamTextContent instead of buffering getTextContent');
            },
            streamTextContent: () =>
                new ReadableStream({
                    pull(controller) {
                        chunksProduced += 1;
                        if (chunksProduced > 100) {
                            controller.close();
                            return;
                        }
                        controller.enqueue({
                            items: [{str: 'x'.repeat(1024), dir: 'ltr', hasEOL: false}],
                        });
                    },
                    cancel() {
                        cancelled = true;
                    },
                }),
        };

        const result = await readPdfjsPageText(oversizedStreamingPage, {
            purpose: 'ocr-probe',
            maxOutputBytes: 4096,
        });

        expect(result).toEqual({
            status: 'unavailable',
            reason: 'output-budget-exceeded',
            message: 'Existing-text probe output exceeded 4096 bytes',
        });
        expect(cancelled).toBe(true);
        // Should stop at chunk 5 (5120 > 4096) without pulling anywhere near all 100 chunks.
        expect(chunksProduced).toBeLessThanOrEqual(6);
    });

    it('S5: fails closed with status unavailable when stopAtErrors hits a damaged Form dictionary (/Fm Do)', async () => {
        const damagedForm = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            resourcesExtra: '/XObject << /Fm 6 0 R >>',
            content: '/Fm Do',
            // Non-stream dictionary instead of a Form XObject stream triggers FormatError under stopAtErrors: true.
            extraObjects: ['6 0 obj\n<< /Type /XObject /Subtype /Form >>\nendobj\n'],
        });
        const loadingTask = getDocument({data: damagedForm, useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'ocr-probe'});
            expect(result.status).toBe('unavailable');
            if (result.status === 'unavailable') {
                expect(result.reason).toBe('extraction-failed');
            }

            // K8 unavailable-probe path: absent map entry skips page 1 under missing-only and replace-evb.
            const texts = new Map<number, string>();
            if (result.status === 'available') {
                texts.set(1, result.text);
            }
            const selected = selectOcrPagesByExistingText({
                pages: [{pageNumber: 1, languages: ['eng']}],
                supersessionPolicy: 'missing-only',
                visibility: new Map(),
                texts,
            });
            expect(selected.pages).toEqual([]);
            expect(selected.diagnostics).toEqual([
                expect.objectContaining({
                    pageNumber: 1,
                    severity: 'warning',
                    code: 'OCR_EXISTING_TEXT_SKIPPED',
                }),
            ]);
        } finally {
            await loadingTask.destroy();
        }
    });

    it('S6: treats a hidden-only page literally containing [text-probe-unavailable] as available text under all three policies', () => {
        const visibility = new Map([
            [
                1,
                {
                    pageNumber: 1,
                    evbOcrLayer: false,
                    paintedText: false,
                    hiddenText: true,
                    uncertain: null,
                    unsupported: null,
                    evbOcrLines: null,
                    imageCoverage: 0,
                    bitonalImageCoverage: 0,
                    rotation: 0 as const,
                },
            ],
        ]);
        const texts = new Map([[1, '[text-probe-unavailable]']]);
        for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            const selected = selectOcrPagesByExistingText({
                pages: [{pageNumber: 1, languages: ['eng']}],
                supersessionPolicy: policy,
                visibility,
                texts,
            });
            expect(
                selected.pages.map((page) => page.pageNumber),
                policy,
            ).toEqual([1]);
            expect(selected.warnings, policy).toEqual([]);
        }
    });

    it('catalog projection preserves mixed vertical/horizontal breaks, foreign RTL word boundaries, and pure EVB layout without invoking PDF.js', async () => {
        const mixedVertical = getDocument({
            url: resolve('tests/fixtures/browser/search/mixed-vertical.pdf'),
            disableAutoFetch: true,
            disableStream: true,
            ...createPdfjsNodeDocumentOptions(),
        });
        try {
            const doc = await mixedVertical.promise;
            const page = await doc.getPage(1);
            expect(await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'})).toEqual({
                status: 'available',
                text: '日本語文\nhorizontal',
            });
        } finally {
            await mixedVertical.destroy();
        }

        const foreignRtl = getDocument({
            url: resolve('tests/fixtures/browser/search/foreign-rtl.pdf'),
            disableAutoFetch: true,
            disableStream: true,
            ...createPdfjsNodeDocumentOptions(),
        });
        try {
            const doc = await foreignRtl.promise;
            const p1 = await doc.getPage(1);
            const p2 = await doc.getPage(2);
            expect(await readPdfjsPageText(p1 as unknown as IPdfjsPageTextSource, {purpose: 'catalog'})).toEqual({
                status: 'available',
                text: 'السلام عليكم\nاللغة\nالعربية\nجميلة',
            });
            expect(await readPdfjsPageText(p2 as unknown as IPdfjsPageTextSource, {purpose: 'catalog'})).toEqual({
                status: 'available',
                text: 'הַקְדְשָה\nוְהַטְהֶרֶה',
            });
        } finally {
            await foreignRtl.destroy();
        }

        // Pure EVB OCR catalog returns decoded text + layout without touching getTextContent.
        const layout = {regions: [{columns: [['Line one']], direction: 'ltr' as const}]};
        const neverReadPage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw new Error('should not call getTextContent for pure EVB catalog page');
            },
        };
        const pureEvbVisibility = {
            pageNumber: 1,
            evbOcrLayer: true,
            paintedText: false,
            hiddenText: false,
            uncertain: null,
            unsupported: null,
            evbOcrLines: null,
            imageCoverage: 0,
            bitonalImageCoverage: 0,
            rotation: 0 as const,
        };
        expect(
            await readPdfjsPageText(neverReadPage, {
                purpose: 'catalog',
                visibility: pureEvbVisibility,
                evbLayer: {text: 'Line one', layout},
            }),
        ).toEqual({
            status: 'available',
            text: 'Line one',
            layout,
        });

        // Mixed painted + EVB page falls back to PDF.js MediaBox extraction instead of EVB-only override.
        const mixedPage: IPdfjsPageTextSource = {
            getTextContent: async () => ({items: [{str: 'Painted native text', dir: 'ltr', hasEOL: false}]}),
        };
        expect(
            await readPdfjsPageText(mixedPage, {
                purpose: 'catalog',
                visibility: {...pureEvbVisibility, paintedText: true},
                evbLayer: {text: 'EVB only', layout},
            }),
        ).toEqual({
            status: 'available',
            text: 'Painted native text',
        });
    });

    it('gates visible-search EVB override strictly on proven uncropped geometry and enforces streaming maxOutputBytes', async () => {
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, null)).toBe('uncropped');
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: -10, y: -10, width: 620, height: 820})).toBe(
            'uncropped',
        );
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 100.75, height: 200}, {x: 0, y: 0, width: 100.499, height: 200})).toBe(
            'cropped',
        );
        // All four fractional edges classify as cropped (exact effective-rectangle equality, D15).
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 0.2, y: 0, width: 599.8, height: 800})).toBe(
            'cropped',
        );
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 0, y: 0.2, width: 600, height: 799.8})).toBe(
            'cropped',
        );
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 0, y: 0, width: 599.8, height: 800})).toBe('cropped');
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 0, y: 0, width: 600, height: 799.8})).toBe('cropped');
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 1, y: 0, width: 599, height: 800})).toBe('cropped');
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 700, y: 0, width: 100, height: 800})).toBe('cropped');
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 600, height: 800}, {x: 0, y: 0, width: 0, height: 800})).toBe('cropped');
        expect(resolvePdfjsPageCropStatus(null, null)).toBe('unknown');

        const pureEvbVisibility = {
            pageNumber: 1,
            evbOcrLayer: true,
            paintedText: false,
            hiddenText: false,
            uncertain: null,
            unsupported: null,
            evbOcrLines: null,
            imageCoverage: 0,
            bitonalImageCoverage: 0,
            rotation: 0 as const,
        };
        const clippedPage: IPdfjsPageTextSource = {
            view: [0, 0, 200, 200],
            getTextContent: async () => ({
                items: [{str: 'CLIPPED VISIBLE', dir: 'ltr', hasEOL: false, transform: [12, 0, 0, 12, 10, 100], width: 80, height: 12}],
                styles: {},
            }),
        };

        // Uncropped -> substitutes EVB layer without calling getTextContent.
        expect(
            await readPdfjsPageText(clippedPage, {
                purpose: 'visible-search',
                visibility: pureEvbVisibility,
                evbLayer: {text: 'FULL EVB LINES'},
                cropStatus: 'uncropped',
            }),
        ).toEqual({
            status: 'available',
            text: 'FULL EVB LINES',
        });

        // Cropped or unknown -> keeps clipped positioned text even though zero items were rejected.
        for (const cropStatus of ['cropped', 'unknown'] as const) {
            expect(
                await readPdfjsPageText(clippedPage, {
                    purpose: 'visible-search',
                    visibility: pureEvbVisibility,
                    evbLayer: {text: 'FULL EVB LINES'},
                    cropStatus,
                }),
            ).toEqual({
                status: 'available',
                text: 'CLIPPED VISIBLE',
            });
        }

        // Streaming maxOutputBytes in visible-search cancels immediately on overflow.
        let chunksProduced = 0;
        let cancelled = false;
        const oversizedVisiblePage: IPdfjsPageTextSource = {
            view: [0, 0, 600, 800],
            getTextContent: async () => {
                throw new Error('should use streamTextContent');
            },
            streamTextContent: () =>
                new ReadableStream({
                    pull(controller) {
                        chunksProduced += 1;
                        if (chunksProduced > 50) {
                            controller.close();
                            return;
                        }
                        controller.enqueue({
                            items: [{str: 'y'.repeat(1024), dir: 'ltr', hasEOL: false}],
                            styles: {},
                        });
                    },
                    cancel() {
                        cancelled = true;
                    },
                }),
        };
        expect(
            await readPdfjsPageText(oversizedVisiblePage, {
                purpose: 'visible-search',
                maxOutputBytes: 4096,
            }),
        ).toEqual({
            status: 'unavailable',
            reason: 'output-budget-exceeded',
            message: 'Page text output exceeded 4096 bytes',
        });
        expect(cancelled).toBe(true);
        expect(chunksProduced).toBeLessThanOrEqual(6);
    });

    it('S1: joins touching vertical CJK (ttb) spans in one column without spurious newlines while breaking distinct vertical columns', async () => {
        const singleColumnPage: IPdfjsPageTextSource = {
            getTextContent: async () => ({
                items: [
                    {str: '日本', dir: 'ttb', transform: [20, 0, 0, 20, 200, 700], width: 20, height: 40, hasEOL: false},
                    {str: '語', dir: 'ttb', transform: [20, 0, 0, 20, 200, 660], width: 20, height: 20, hasEOL: false, actualText: true},
                    {str: '文', dir: 'ttb', transform: [20, 0, 0, 20, 200, 640], width: 20, height: 20, hasEOL: false},
                ],
                styles: {},
            }),
        };
        expect(await readPdfjsPageText(singleColumnPage, {purpose: 'catalog'})).toEqual({
            status: 'available',
            text: '日本語文',
        });

        const twoColumnPage: IPdfjsPageTextSource = {
            getTextContent: async () => ({
                items: [
                    {str: '日本', dir: 'ttb', transform: [20, 0, 0, 20, 200, 700], width: 20, height: 40, hasEOL: false},
                    {str: '語', dir: 'ttb', transform: [20, 0, 0, 20, 200, 660], width: 20, height: 20, hasEOL: false, actualText: true},
                    {str: '文', dir: 'ttb', transform: [20, 0, 0, 20, 200, 640], width: 20, height: 20, hasEOL: false},
                    {str: '次列', dir: 'ttb', transform: [20, 0, 0, 20, 160, 700], width: 20, height: 40, hasEOL: false},
                ],
                styles: {},
            }),
        };
        expect(await readPdfjsPageText(twoColumnPage, {purpose: 'catalog'})).toEqual({
            status: 'available',
            text: '日本語文\n次列',
        });
    });

    it('S4: propagates AbortError when aborted during a pending reader.read() instead of returning partial streamed text', async () => {
        for (const purpose of ['visible-search', 'catalog', 'ocr-probe'] as const) {
            const controller = new AbortController();
            const secondReadStarted = Promise.withResolvers<void>();
            let pulls = 0;
            const streamingPage: IPdfjsPageTextSource = {
                view: [0, 0, 600, 800],
                getTextContent: async () => {
                    throw new Error('should use streamTextContent');
                },
                streamTextContent: () =>
                    new ReadableStream({
                        pull(streamController) {
                            pulls += 1;
                            if (pulls === 1) {
                                streamController.enqueue({
                                    items: [{str: 'first chunk', dir: 'ltr', hasEOL: false}],
                                    styles: {},
                                });
                                return;
                            }
                            secondReadStarted.resolve();
                            // Keep second pull pending until reader.cancel() resolves reader.read() with {done: true}.
                            return new Promise<void>(() => undefined);
                        },
                    }),
            };

            const pending = readPdfjsPageText(streamingPage, {
                purpose,
                maxOutputBytes: 4096,
                signal: controller.signal,
            });
            await secondReadStarted.promise;
            controller.abort(new DOMException('aborted mid-stream', 'AbortError'));
            await expect(pending, purpose).rejects.toMatchObject({name: 'AbortError'});
        }
    });
});
