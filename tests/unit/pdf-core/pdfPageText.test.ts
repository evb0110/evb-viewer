import '@tests/helpers/pdfjsNodeOracleDomPolyfill';
import { describe, expect, it, vi } from 'vitest';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { markUnprovenNativeTermination } from '@contracts/nativeErrors';
import { resolve } from 'node:path';
import { selectOcrPagesByExistingText } from '@ocr-core/selectOcrPagesByExistingText';
import { readPdfPageText, resolvePdfPageCropStatus, type IPdfPageTextSource, type IPdfRawTextItem } from '@pdf-core/pdfPageText';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';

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
describe('shared pdfPageText owner', () => {
    it('reads cropped-only authored text in ocr-probe and catalog while keeping visible-search clipped and page.view untouched', async () => {
        const data = buildSyntheticPdf({
            pagesExtra: '/MediaBox [0 0 600 800] /CropBox [100 100 500 700]',
            content: 'BT /F1 12 Tf 15 760 Td (HIDDEN NATIVE) Tj ET',
        });
        const loadingTask = getDocument({ data, useWorkerFetch: false });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const viewBefore = page.view.slice();
            const viewportBefore = page.getViewport({ scale: 1 });

            const [ocrProbe, catalog, visibleSearch] = await Promise.all([
                readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'ocr-probe' }),
                readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' }),
                readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'visible-search' }),
            ]);

            expect(ocrProbe).toEqual({ status: 'available', text: 'HIDDEN NATIVE' });
            expect(catalog).toEqual({ status: 'available', text: 'HIDDEN NATIVE' });
            expect(visibleSearch).toEqual({ status: 'available', text: '' });
            expect(page.view).toEqual(viewBefore);
            expect(page.getViewport({ scale: 1 }).width).toBe(viewportBefore.width);
            expect(page.getViewport({ scale: 1 }).height).toBe(viewportBefore.height);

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
                    pages: [{ pageNumber: 1, languages: ['eng'] }],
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
        const loadingTask = getDocument({ data, useWorkerFetch: false });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);

            const [ocrProbe, visibleSearch] = await Promise.all([
                readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'ocr-probe' }),
                readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'visible-search' }),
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

    it('keeps mapped spans for visible search and catalog while keeping ocr-probe strict on partial unmapped text', async () => {
        const page: IPdfPageTextSource = {
            getTextContent: async () => ({
                items: [{ str: 'legible' }],
                hasUnmappedText: true,
            }),
        };
        for (const purpose of ['visible-search', 'catalog'] as const) {
            await expect(readPdfPageText(page, { purpose })).resolves.toEqual({
                status: 'available',
                text: 'legible',
                incompleteText: true,
            });
        }
        await expect(readPdfPageText(page, { purpose: 'ocr-probe' })).resolves.toMatchObject({
            status: 'unavailable',
            reason: 'unsupported-text',
        });
        const unmapped = { getTextContent: async () => ({ items: [], hasUnmappedText: true }) };
        for (const purpose of ['visible-search', 'catalog', 'ocr-probe'] as const) {
            await expect(readPdfPageText(unmapped, { purpose })).resolves.toMatchObject({
                status: 'unavailable',
                reason: 'unsupported-text',
            });
        }
    });

    it('returns discriminated unavailable status on unsupported ActualText and extraction failures, and propagates abort/stale/unproven errors', async () => {
        const unassociated = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            content: '/Span << /ActualText (VECTOR LOGO) >> BDC 0 0 10 10 re f EMC',
        });
        const loadingTask = getDocument({ data: unassociated, useWorkerFetch: false });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'ocr-probe' });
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
        const literalSentinelPage: IPdfPageTextSource = {
            getTextContent: async () => ({
                items: [{ str: literalSentinel, dir: 'ltr', hasEOL: false }],
            }),
        };
        expect(await readPdfPageText(literalSentinelPage, { purpose: 'ocr-probe' })).toEqual({
            status: 'available',
            text: literalSentinel,
        });

        // Ordinary extraction failure returns status: 'unavailable' (never '').
        const brokenPage: IPdfPageTextSource = {
            getTextContent: async () => {
                throw new Error('corrupt content stream');
            },
        };
        expect(await readPdfPageText(brokenPage, { purpose: 'ocr-probe' })).toEqual({
            status: 'unavailable',
            reason: 'extraction-failed',
            message: 'corrupt content stream',
        });

        // Abort, stale revision, and unproven termination always propagate.
        const controller = new AbortController();
        controller.abort(new DOMException('aborted', 'AbortError'));
        await expect(readPdfPageText(literalSentinelPage, { purpose: 'ocr-probe', signal: controller.signal })).rejects.toMatchObject({
            name: 'AbortError',
        });

        const stalePage: IPdfPageTextSource = {
            getTextContent: async () => {
                throw createStaleRevisionError({ message: 'Document revision changed during read' });
            },
        };
        await expect(readPdfPageText(stalePage, { purpose: 'ocr-probe' })).rejects.toThrow();

        const unprovenPage: IPdfPageTextSource = {
            getTextContent: async () => {
                throw markUnprovenNativeTermination(new Error('process still running'), 'pid alive');
            },
        };
        await expect(readPdfPageText(unprovenPage, { purpose: 'ocr-probe' })).rejects.toThrow('process still running');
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
            const loadingTask = getDocument({ data: fixture.data, useWorkerFetch: false, stopAtErrors: true });
            try {
                const doc = await loadingTask.promise;
                const page = await doc.getPage(1);
                const [ocrProbe, catalog, visibleSearch] = await Promise.all([
                    readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'ocr-probe' }),
                    readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' }),
                    readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'visible-search' }),
                ]);
                expect(ocrProbe, fixture.name).toEqual({ status: 'available', text: 'Author note' });
                expect(catalog, fixture.name).toEqual({ status: 'available', text: 'Author note' });
                expect(visibleSearch, fixture.name).toEqual({ status: 'available', text: '' });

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
                        pages: [{ pageNumber: 1, languages: ['eng'] }],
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

    it('S5: fails closed with status unavailable when stopAtErrors hits a damaged Form dictionary (/Fm Do)', async () => {
        const damagedForm = buildSyntheticPdf({
            pageExtra: '/MediaBox [0 0 600 800]',
            resourcesExtra: '/XObject << /Fm 6 0 R >>',
            content: '/Fm Do',
            // Non-stream dictionary instead of a Form XObject stream triggers FormatError under stopAtErrors: true.
            extraObjects: ['6 0 obj\n<< /Type /XObject /Subtype /Form >>\nendobj\n'],
        });
        const loadingTask = getDocument({ data: damagedForm, useWorkerFetch: false, stopAtErrors: true });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'ocr-probe' });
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
                pages: [{ pageNumber: 1, languages: ['eng'] }],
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
                pages: [{ pageNumber: 1, languages: ['eng'] }],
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
            expect(await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' })).toEqual({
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
            expect(await readPdfPageText(p1 as unknown as IPdfPageTextSource, { purpose: 'catalog' })).toEqual({
                status: 'available',
                text: 'السلام عليكم\nاللغة العربية جميلة',
            });
            expect(await readPdfPageText(p2 as unknown as IPdfPageTextSource, { purpose: 'catalog' })).toEqual({
                status: 'available',
                text: 'הַקְדְשָה וְהַטְהֶרֶה',
            });
        } finally {
            await foreignRtl.destroy();
        }

        // Pure EVB OCR catalog returns decoded text + layout without touching getTextContent.
        const layout = { regions: [{ columns: [['Line one']], direction: 'ltr' as const }] };
        const neverReadPage: IPdfPageTextSource = {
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
            await readPdfPageText(neverReadPage, {
                purpose: 'catalog',
                visibility: pureEvbVisibility,
                evbLayer: { text: 'Line one', layout },
            }),
        ).toEqual({
            status: 'available',
            text: 'Line one',
            layout,
        });

        // Mixed painted + EVB page falls back to PDF.js MediaBox extraction instead of EVB-only override.
        const mixedPage: IPdfPageTextSource = {
            getTextContent: async () => ({ items: [{ str: 'Painted native text', dir: 'ltr', hasEOL: false }] }),
        };
        expect(
            await readPdfPageText(mixedPage, {
                purpose: 'catalog',
                visibility: { ...pureEvbVisibility, paintedText: true },
                evbLayer: { text: 'EVB only', layout },
            }),
        ).toEqual({
            status: 'available',
            text: 'Painted native text',
        });
    });

    it('gates visible-search EVB override strictly on proven uncropped geometry and enforces streaming maxOutputBytes', async () => {
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, null)).toBe('uncropped');
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: -10, y: -10, width: 620, height: 820 })).toBe(
            'uncropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 100.75, height: 200 }, { x: 0, y: 0, width: 100.499, height: 200 })).toBe(
            'cropped',
        );
        // All four fractional edges classify as cropped (exact effective-rectangle equality, D15).
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 0.2, y: 0, width: 599.8, height: 800 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 0, y: 0.2, width: 600, height: 799.8 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 0, y: 0, width: 599.8, height: 800 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 0, y: 0, width: 600, height: 799.8 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 1, y: 0, width: 599, height: 800 })).toBe('cropped');
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 700, y: 0, width: 100, height: 800 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 600, height: 800 }, { x: 0, y: 0, width: 0, height: 800 })).toBe('cropped');
        expect(resolvePdfPageCropStatus(null, null)).toBe('unknown');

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
        const clippedPage: IPdfPageTextSource = {
            view: [0, 0, 200, 200],
            getTextContent: async () => ({
                items: [{ str: 'CLIPPED VISIBLE', dir: 'ltr', hasEOL: false, transform: [12, 0, 0, 12, 10, 100], width: 80, height: 12 }],
                styles: {},
            }),
        };

        // Uncropped -> substitutes EVB layer without calling getTextContent.
        expect(
            await readPdfPageText(clippedPage, {
                purpose: 'visible-search',
                visibility: pureEvbVisibility,
                evbLayer: { text: 'FULL EVB LINES' },
                cropStatus: 'uncropped',
            }),
        ).toEqual({
            status: 'available',
            text: 'FULL EVB LINES',
        });

        // Cropped or unknown -> keeps clipped positioned text even though zero items were rejected.
        for (const cropStatus of ['cropped', 'unknown'] as const) {
            expect(
                await readPdfPageText(clippedPage, {
                    purpose: 'visible-search',
                    visibility: pureEvbVisibility,
                    evbLayer: { text: 'FULL EVB LINES' },
                    cropStatus,
                }),
            ).toEqual({
                status: 'available',
                text: 'CLIPPED VISIBLE',
            });
        }

        // Incremental maxOutputBytes in visible-search stops early without iterating remaining cooperative batches.
        let yieldCount = 0;
        const oversizedItems = Array.from({ length: 300 }, () => ({
            str: 'y'.repeat(1024),
            dir: 'ltr',
            hasEOL: false,
        }));
        const oversizedVisiblePage: IPdfPageTextSource = {
            view: [0, 0, 600, 800],
            getTextContent: async () => ({
                items: oversizedItems,
                styles: {},
            }),
        };
        expect(
            await readPdfPageText(oversizedVisiblePage, {
                purpose: 'visible-search',
                maxOutputBytes: 4096,
                yieldControl: () => {
                    yieldCount += 1;
                },
            }),
        ).toEqual({
            status: 'unavailable',
            reason: 'output-budget-exceeded',
            message: 'Page text output exceeded 4096 bytes',
        });
        expect(yieldCount).toBe(0);
    });

    it('S1: joins touching vertical CJK (ttb) spans in one column without spurious newlines while breaking distinct vertical columns', async () => {
        const singleColumnPage: IPdfPageTextSource = {
            getTextContent: async () => ({
                items: [
                    { str: '日本', dir: 'ttb', transform: [20, 0, 0, 20, 200, 700], width: 20, height: 40, hasEOL: false },
                    { str: '語', dir: 'ttb', transform: [20, 0, 0, 20, 200, 660], width: 20, height: 20, hasEOL: false, actualText: true },
                    { str: '文', dir: 'ttb', transform: [20, 0, 0, 20, 200, 640], width: 20, height: 20, hasEOL: false },
                ],
                styles: {},
            }),
        };
        expect(await readPdfPageText(singleColumnPage, { purpose: 'catalog' })).toEqual({
            status: 'available',
            text: '日本語文',
        });

        const twoColumnPage: IPdfPageTextSource = {
            getTextContent: async () => ({
                items: [
                    { str: '日本', dir: 'ttb', transform: [20, 0, 0, 20, 200, 700], width: 20, height: 40, hasEOL: false },
                    { str: '語', dir: 'ttb', transform: [20, 0, 0, 20, 200, 660], width: 20, height: 20, hasEOL: false, actualText: true },
                    { str: '文', dir: 'ttb', transform: [20, 0, 0, 20, 200, 640], width: 20, height: 20, hasEOL: false },
                    { str: '次列', dir: 'ttb', transform: [20, 0, 0, 20, 160, 700], width: 20, height: 40, hasEOL: false },
                ],
                styles: {},
            }),
        };
        expect(await readPdfPageText(twoColumnPage, { purpose: 'catalog' })).toEqual({
            status: 'available',
            text: '日本語文\n次列',
        });
    });

    it('releases consumer waiters promptly on abort during held extraction or structure reads, removes abort listeners, and yields on 127/128/129 boundaries', async () => {
        // 1. Held getTextContent settles immediately on abort without hanging or leaking listeners.
        const extractionHold = Promise.withResolvers<{ items: []; styles: Record<string, never> }>();
        const extractionController = new AbortController();
        const addSpy = vi.spyOn(extractionController.signal, 'addEventListener');
        const removeSpy = vi.spyOn(extractionController.signal, 'removeEventListener');
        const heldExtractionPage: IPdfPageTextSource = {
            getTextContent: () => extractionHold.promise,
        };
        const pendingExtraction = readPdfPageText(heldExtractionPage, {
            purpose: 'visible-search',
            signal: extractionController.signal,
        });
        extractionController.abort(new DOMException('pane navigated away', 'AbortError'));
        await expect(pendingExtraction).rejects.toMatchObject({ name: 'AbortError' });
        // Resolving or rejecting the underlying extraction late must not cause unhandled errors.
        extractionHold.resolve({ items: [], styles: {} });
        await Promise.resolve();
        expect(addSpy).toHaveBeenCalledTimes(1);
        expect(removeSpy).toHaveBeenCalledTimes(1);

        // 2. Listener removal on normal completion and error.
        const cleanController = new AbortController();
        const cleanAdd = vi.spyOn(cleanController.signal, 'addEventListener');
        const cleanRemove = vi.spyOn(cleanController.signal, 'removeEventListener');
        const queryCount = vi.fn(async () => ({
            items: [{ str: 'Clean', dir: 'ltr', transform: [10, 0, 0, 10, 10, 700], width: 25, height: 10, hasEOL: true }],
            styles: {},
        }));
        const cleanResult = await readPdfPageText({ getTextContent: queryCount }, { purpose: 'catalog', signal: cleanController.signal });
        expect(cleanResult).toEqual({ status: 'available', text: 'Clean' });
        expect(queryCount).toHaveBeenCalledTimes(1);
        expect(cleanRemove).toHaveBeenCalledTimes(cleanAdd.mock.calls.length);

        const errorController = new AbortController();
        const errorAdd = vi.spyOn(errorController.signal, 'addEventListener');
        const errorRemove = vi.spyOn(errorController.signal, 'removeEventListener');
        const failingResult = await readPdfPageText(
            { getTextContent: async () => Promise.reject(new Error('disk read error')) },
            { purpose: 'catalog', signal: errorController.signal },
        );
        expect(failingResult).toEqual({ status: 'unavailable', reason: 'extraction-failed', message: 'disk read error' });
        expect(errorRemove).toHaveBeenCalledTimes(errorAdd.mock.calls.length);

        // 3. Held getStructTree during catalog tagged-table veto settles immediately on abort.
        const structHold = Promise.withResolvers<unknown>();
        const structController = new AbortController();
        const twoColItems: IPdfRawTextItem[] = [];
        for (let row = 0; row < 6; row += 1) {
            const y = 700 - row * 16;
            twoColItems.push(
                {
                    str: `Left column prose sentence ${row} here.`,
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 40, y],
                    width: 210,
                    height: 10,
                    hasEOL: false,
                },
                {
                    str: `Right column prose sentence ${row} here.`,
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 320, y],
                    width: 210,
                    height: 10,
                    hasEOL: true,
                },
            );
        }
        const heldStructPage: IPdfPageTextSource = {
            getTextContent: async () => ({ items: twoColItems, styles: {} }),
            getStructTree: () => {
                structController.abort(new DOMException('aborted during structTree', 'AbortError'));
                return structHold.promise;
            },
        };
        await expect(readPdfPageText(heldStructPage, { purpose: 'catalog', signal: structController.signal })).rejects.toMatchObject({
            name: 'AbortError',
        });
        structHold.resolve(null);
        await Promise.resolve();

        // 4. Cooperative yield counts on exact 127 / 128 / 129 / 257 item boundaries with identical text output.
        for (const [count, expectedYields] of [
            [127, 0],
            [128, 0],
            [129, 1],
            [257, 2],
        ] as const) {
            const items = Array.from({ length: count }, (_, idx) => ({
                str: `w${idx}`,
                dir: 'ltr',
                transform: [10, 0, 0, 10, 20, 780 - idx * 2],
                width: 20,
                height: 10,
                hasEOL: true,
            }));
            const getTextContent = vi.fn(async () => ({ items, styles: {} }));
            const page: IPdfPageTextSource = { getTextContent };
            let yields = 0;
            const [withYield, withoutYield] = await Promise.all([
                readPdfPageText(page, {
                    purpose: 'visible-search',
                    yieldControl: async () => {
                        yields += 1;
                    },
                }),
                readPdfPageText(page, { purpose: 'visible-search' }),
            ]);
            expect(yields, `count=${count}`).toBe(expectedYields);
            expect(withYield).toEqual(withoutYield);
            expect(getTextContent).toHaveBeenCalledTimes(2);
        }
    });
});
