import { createHash } from 'node:crypto';
import { Window } from 'happy-dom';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requirePdfDateString } from '@contracts/pdfDateString';
import { requireLeaseId } from '@contracts/shared';
import { useWorkspacePrint } from '@app/modules/workspace-shell/composables/useWorkspacePrint';
import {
    appendBrowserPdfMutationsToStoreFile,
    readBrowserPdfPageCropStatuses,
    runBrowserFingerprint,
    runBrowserPdfOperation,
} from '@app/platform/browser-api/browserPdfOperation';
import {
    createOrderedPdfMerge,
    layoutPdfForPrint,
    preparePdfPrintAppearances,
    readPdfPageCount,
    sha256PdfSourceFile,
} from '@app/platform/browser-api/browserPageOpsCore';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { createBrowserPageOpsCapability } from '@app/platform/browser-api/createBrowserPageOpsCapability';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

function createMemoryStoreFile(initial: Uint8Array) {
    let buffer = initial.slice();
    const writes: Array<{ offset: number; length: number }> = [];
    return {
        writes,
        bytes: () => buffer.slice(),
        file: {
            async size() {
                return buffer.byteLength;
            },
            async readAt(offset: number, length: number) {
                return buffer.slice(offset, offset + length);
            },
            async witness(length: number) {
                return createHash('sha256').update(buffer.subarray(0, length)).digest('hex');
            },
            async writeAt(offset: number, bytes: Uint8Array) {
                writes.push({ offset, length: bytes.byteLength });
                if (offset + bytes.byteLength > buffer.byteLength) {
                    const grown = new Uint8Array(offset + bytes.byteLength);
                    grown.set(buffer);
                    buffer = grown;
                }
                buffer.set(bytes, offset);
            },
            async truncate(size: number) {
                buffer = buffer.slice(0, size);
            },
            async flush() {},
            async close() {},
        },
    };
}

describe('browserPdfOperation, browserPageOpsCore, and workspace print', () => {
    beforeEach(() => {
        vi.unstubAllGlobals();
        engineRun.mockReset();
    });

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('rejects malformed catalog bookmark fields through the shared codec', async () => {
        const { decodeBrowserPdfCatalog } = await import('@contracts/browserPdfCatalog');
        const baseBookmark = {
            title: 'Chapter',
            pageIndex: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        };
        const missingPageIndex = Object.fromEntries(Object.entries(baseBookmark).filter(([key]) => key !== 'pageIndex'));
        const malformedCatalogs = [
            { bookmarks: [missingPageIndex], pageLabels: [] },
            { bookmarks: [{ ...baseBookmark, pageYRatio: 'bad' }], pageLabels: [] },
            { bookmarks: [{ ...baseBookmark, pageYRatio: Number.NaN }], pageLabels: [] },
            { bookmarks: [{ ...baseBookmark, pageYRatio: Number.POSITIVE_INFINITY }], pageLabels: [] },
            { bookmarks: [{ ...baseBookmark, items: [{ ...baseBookmark, pageIndex: undefined }] }], pageLabels: [] },
        ];
        for (const malformed of malformedCatalogs) {
            expect(decodeBrowserPdfCatalog(malformed)).toBeNull();
        }
        expect(
            decodeBrowserPdfCatalog({
                bookmarks: [{ ...baseBookmark, pageYRatio: 0.25 }],
                pageLabels: [{ pageIndex: 0, prefix: 'Page ' }],
            }),
        ).toEqual({
            bookmarks: [{ ...baseBookmark, pageYRatio: 0.25 }],
            pageLabels: [{ pageIndex: 0, prefix: 'Page ' }],
        });
    });

    it('runs pdf-operation and fingerprint through evb-engine and parses sidecar crop statuses', async () => {
        const source = new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]);
        const sha = createHash('sha256')
            .update(new Uint8Array([0x25, 0x50, 0x44, 0x46]))
            .digest('hex');
        engineRun.mockResolvedValueOnce({ output: null, report: { bytes: 4, sha256: sha } });

        await expect(runBrowserFingerprint(source)).resolves.toEqual({ sha256: sha, byteLength: 4 });
        expect(engineRun).toHaveBeenCalledWith({ kind: 'fingerprint' }, [source], {});

        const sidecar = [
            JSON.stringify({ format: 'evb-pdf-page-sizes', version: 1 }),
            JSON.stringify({
                pages: [
                    {
                        pageNumber: 1,
                        mediaXPoints: 0,
                        mediaYPoints: 0,
                        mediaWidthPoints: 612,
                        mediaHeightPoints: 792,
                        cropXPoints: 0,
                        cropYPoints: 0,
                        cropWidthPoints: 612,
                        cropHeightPoints: 792,
                    },
                    {
                        pageNumber: 2,
                        mediaXPoints: 0,
                        mediaYPoints: 0,
                        mediaWidthPoints: 612,
                        mediaHeightPoints: 792,
                        cropXPoints: 20,
                        cropYPoints: 20,
                        cropWidthPoints: 500,
                        cropHeightPoints: 700,
                    },
                ],
            }),
        ].join('\n');
        const sidecarBytes = new TextEncoder().encode(`${sidecar}\n`);
        engineRun.mockResolvedValueOnce({
            output: new Blob([sidecarBytes]),
            report: { pageCount: 2, bytes: sidecarBytes.byteLength, data: null, appended: false },
        });

        await expect(readBrowserPdfPageCropStatuses(source, [1, 2, 3])).resolves.toEqual({
            pages: [
                { pageNumber: 1, cropStatus: 'uncropped' },
                { pageNumber: 2, cropStatus: 'cropped' },
                { pageNumber: 3, cropStatus: 'unknown' },
            ],
        });
    });

    it('rejects pre-aborted PDF operations without interrupting the open prefetch or starting a worker', async () => {
        const source = new Blob(['%PDF']);
        const fetch = vi.fn(async (_path: string, _init: RequestInit) => new Response(null));
        vi.stubGlobal('fetch', fetch);
        const { warmBrowserPdfOpenEngines } = await import('@app/platform/browser-api/warmBrowserPdfOpenEngines');
        warmBrowserPdfOpenEngines();
        const prefetch = fetch.mock.calls[0]?.[1].signal;
        expect(prefetch?.aborted).toBe(false);
        const { runBrowserEngine } = await vi.importActual<typeof import('@app/platform/browser-api/runBrowserEngine')>(
            '@app/platform/browser-api/runBrowserEngine',
        );
        engineRun.mockImplementationOnce(runBrowserEngine);
        const worker = vi.fn();
        vi.stubGlobal('Worker', worker);
        const aborted = new AbortController();
        aborted.abort(new DOMException('canceled', 'AbortError'));
        await expect(runBrowserPdfOperation({ operation: 'readCatalog' }, [source], { signal: aborted.signal })).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(worker).not.toHaveBeenCalled();
        expect(prefetch?.aborted).toBe(false);
    });

    it('stages incremental mutations, handles no-op appends, appearance sources, placed images, and engine errors', async () => {
        const baseBytes = new TextEncoder().encode('%PDF-1.7\n%base\n%%EOF\n');
        const tailBytes = new TextEncoder().encode('%incremental-tail\n%%EOF\n');
        const combined = new Uint8Array([...baseBytes, ...tailBytes]);
        const modifiedAt = requirePdfDateString('D:20260401000000Z');

        // 1. Standard append with { identityBindings } report object.
        const store1 = createMemoryStoreFile(baseBytes);
        engineRun.mockResolvedValueOnce({
            output: new Blob([combined], { type: 'application/pdf' }),
            report: {
                pageCount: 2,
                bytes: combined.byteLength,
                data: { identityBindings: [{ annotationId: 'note-1', pdfRef: '42 0 R' }] },
                appended: true,
            },
        });
        const appended = await appendBrowserPdfMutationsToStoreFile(store1.file, baseBytes.byteLength, {
            mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
            modifiedAt,
        });
        expect(appended).toEqual({
            pageCount: 2,
            length: combined.byteLength,
            identityBindings: [{ annotationId: 'note-1', pdfRef: '42 0 R' }],
            sha256: createHash('sha256').update(tailBytes).digest('hex'),
        });
        expect(store1.bytes()).toEqual(combined);
        expect(engineRun.mock.calls[0]![0]).toEqual({
            kind: 'pdf-operation',
            options: {
                operation: 'saveMutationsReported',
                afterPage: 0,
                payload: {
                    pageRotations: [{ pageIndex: 0, angle: 90 }],
                    modifiedAt,
                },
            },
        });

        // 2. No-op append (output: null, bytes: 0, appended: false) leaves file untouched.
        const store2 = createMemoryStoreFile(baseBytes);
        engineRun.mockResolvedValueOnce({
            output: null,
            report: { pageCount: 2, bytes: 0, data: [], appended: false },
        });
        const noop = await appendBrowserPdfMutationsToStoreFile(store2.file, baseBytes.byteLength, {
            mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
            modifiedAt,
        });
        expect(noop).toEqual({
            pageCount: 2,
            length: baseBytes.byteLength,
            identityBindings: [],
            sha256: createHash('sha256').update(new Uint8Array(0)).digest('hex'),
        });
        expect(store2.writes).toEqual([]);

        // 3. Placed image with browser ref resolves to bytesSourceIndex and appends image Blob to inputs.
        const store3 = createMemoryStoreFile(baseBytes);
        const imageBlob = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' });
        const readableBlobSpy = vi.spyOn(browserDocumentStore, 'readableBlob').mockResolvedValueOnce(imageBlob);
        engineRun.mockResolvedValueOnce({
            output: new Blob([combined], { type: 'application/pdf' }),
            report: { pageCount: 1, bytes: combined.byteLength, data: [], appended: true },
        });
        const placedResult = await appendBrowserPdfMutationsToStoreFile(store3.file, baseBytes.byteLength, {
            mutations: {
                placedImages: [
                    {
                        stableKey: 'img-1',
                        pageIndex: requirePageIndex(0),
                        x: 0.1,
                        y: 0.1,
                        width: 0.2,
                        height: 0.2,
                        mimeType: 'image/png',
                        source: {
                            path: requireDocumentRef('browser://documents/img-1/photo.png'),
                            size: 4,
                            sha256: createHash('sha256')
                                .update(new Uint8Array([0x89, 0x50, 0x4e, 0x47]))
                                .digest('hex'),
                            leaseId: requireLeaseId('lease-img-1'),
                            revision: null,
                        },
                    },
                ],
            },
            modifiedAt,
        });
        expect(placedResult).not.toHaveProperty('status', 'failed');
        expect(readableBlobSpy).toHaveBeenCalledWith('browser://documents/img-1/photo.png');
        const placedCall = engineRun.mock.calls.at(-1)!;
        expect(placedCall[0]).toMatchObject({
            kind: 'pdf-operation',
            options: {
                operation: 'saveMutationsReported',
                afterPage: 0,
                payload: {
                    placedImages: [expect.objectContaining({ stableKey: 'img-1', bytesSourceIndex: 1 })],
                    modifiedAt,
                },
            },
        });
        expect((placedCall[1] as Blob[])[1]).toBe(imageBlob);

        // 4. Engine domain error returns structured failure.
        const store4 = createMemoryStoreFile(baseBytes);
        engineRun.mockRejectedValueOnce(Object.assign(new Error('corrupt xref'), { code: 'corrupt-xref' }));
        await expect(
            appendBrowserPdfMutationsToStoreFile(store4.file, baseBytes.byteLength, {
                mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
                modifiedAt,
            }),
        ).resolves.toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'corrupt xref' },
        });
    });

    it('routes core PDF helpers and page-ops capability reads through evb-engine', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n%%EOF\n');
        const outBytes = new TextEncoder().encode('%PDF-1.7\n%out\n%%EOF\n');
        const sha = createHash('sha256').update(pdfBytes).digest('hex');

        engineRun.mockResolvedValueOnce({
            output: null,
            report: {
                pageCount: 3,
                bytes: 0,
                data: {
                    pageCount: 3,
                    pages: [
                        { pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0, userUnit: 1 },
                        { pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0, userUnit: 1 },
                        { pageNumber: 3, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0, userUnit: 1 },
                    ],
                },
                appended: false,
            },
        });
        await expect(readPdfPageCount(new Blob([pdfBytes]))).resolves.toBe(3);

        engineRun.mockResolvedValueOnce({ output: null, report: { bytes: pdfBytes.byteLength, sha256: sha } });
        await expect(sha256PdfSourceFile(new Blob([pdfBytes]))).resolves.toEqual({
            sha256: sha,
            byteLength: pdfBytes.byteLength,
        });

        engineRun.mockResolvedValueOnce({
            output: new Blob([outBytes], { type: 'application/pdf' }),
            report: { pageCount: 1, bytes: outBytes.byteLength, data: { omittedAnnotationCount: 0, warnings: [] }, appended: false },
        });
        await expect(layoutPdfForPrint(pdfBytes, { pageNumbers: [1], viewMode: 'single', orientation: 'portrait' })).resolves.toEqual({
            data: outBytes,
            pageCount: 1,
            report: { omittedAnnotationCount: 0, warnings: [] },
        });

        engineRun.mockResolvedValueOnce({
            output: new Blob([outBytes], { type: 'application/pdf' }),
            report: { pageCount: 1, bytes: outBytes.byteLength, data: { omittedAnnotationCount: 0, warnings: [] }, appended: false },
        });
        const preparedAppearances = await preparePdfPrintAppearances(new Blob([pdfBytes]));
        expect(preparedAppearances).toMatchObject({
            changed: true,
            pageCount: 1,
            report: { omittedAnnotationCount: 0, warnings: [] },
        });
        expect(new Uint8Array(await preparedAppearances.blob.arrayBuffer())).toEqual(outBytes);

        engineRun.mockResolvedValueOnce({
            output: new Blob([outBytes], { type: 'application/pdf' }),
            report: { pageCount: 2, bytes: outBytes.byteLength, data: null, appended: false },
        });
        const merger = createOrderedPdfMerge({
            signal: new AbortController().signal,
            createError: (reason) => new Error(reason),
        });
        merger.append(pdfBytes);
        merger.append(pdfBytes);
        await expect(merger.merge()).resolves.toEqual(outBytes);

        // textBoxAppearance passes [] inputs and object payload.
        const pageOps = createBrowserPageOpsCapability({
            clearSearchCaches: vi.fn(),
            openInputAccept: '.pdf',
            pickFiles: vi.fn(async () => []),
            buildOpenPdfPickerTypes: () => [],
            createCombinedPdfFromPaths: vi.fn(async () => ''),
            pickSaveTarget: vi.fn(async () => ({ canceled: true, fileName: '' })),
            saveBytesToPickerOrDownload: vi.fn(async () => ({ canceled: true, fileName: '' })),
            writeBytesToHandle: vi.fn(async () => undefined),
            repairWorkingCopy: vi.fn(async () => false),
        });
        engineRun.mockResolvedValueOnce({
            output: new Blob([outBytes], { type: 'application/pdf' }),
            report: {
                pageCount: 1,
                bytes: outBytes.byteLength,
                data: {
                    textBoxes: [
                        {
                            stableKey: 'tb-1',
                            annotationId: '12 0 R',
                            rect: [72, 700, 220, 740],
                            fittedFontSize: 12,
                            lineCount: 1,
                            textBounds: [74, 710, 120, 730],
                        },
                    ],
                },
                appended: false,
            },
        });
        const appearance = await pageOps.renderTextBoxAppearance!(null, {
            page: { view: [0, 0, 612, 792], rotation: 0, userUnit: 1 },
            textBoxes: [
                {
                    textBox: {
                        stableKey: 'tb-1',
                        pageIndex: requirePageIndex(0),
                        text: 'Hello',
                        rect: [72, 700, 220, 740],
                        rotation: 0,
                        fontSize: 12,
                        color: [0, 0, 0],
                    },
                },
            ],
        });
        expect(appearance.data).toEqual(outBytes);
        expect(appearance.textBoxes).toHaveLength(1);
        expect(engineRun.mock.calls.at(-1)?.slice(0, 2)).toEqual([
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'textBoxAppearance',
                    payload: expect.objectContaining({
                        page: { view: [0, 0, 612, 792], rotation: 0, userUnit: 1 },
                    }),
                },
            },
            [],
        ]);

        // Compatibility wrapper forwards cancellation cleanly.
        const controller = new AbortController();
        controller.abort(new DOMException('aborted', 'AbortError'));
        await expect(
            runBrowserPageOpsWorkerRequest('readCatalog', { source: new Blob([pdfBytes]) }, { signal: controller.signal }),
        ).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('removes the hidden print document when rendering prepared content fails before printing', async () => {
        engineRun.mockResolvedValueOnce({
            output: null,
            report: { pageCount: 1, bytes: 0, data: { omittedAnnotationCount: 0, warnings: [] }, appended: false },
        });
        const browserWindow = new Window({ settings: { disableIframePageLoading: true } });
        vi.stubGlobal('window', browserWindow);
        vi.stubGlobal('document', browserWindow.document);
        const printHandoff = vi.fn();
        Reflect.set(browserWindow, 'print', printHandoff);
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return { id: 'print-notice' };
            },
            remove: () => undefined,
        }));
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const append = browserWindow.document.body.append.bind(browserWindow.document.body);
        vi.spyOn(browserWindow.document.body, 'append').mockImplementation((...nodes) => {
            append(...nodes);
            queueMicrotask(() => {
                const frame = browserWindow.document.querySelector('iframe');
                if (frame?.contentWindow) {
                    Reflect.set(frame.contentWindow, 'print', printHandoff);
                }
                frame?.dispatchEvent(new browserWindow.Event('load'));
            });
        });
        let rendered = false;
        let disposed = false;
        vi.doMock('@app/utils/pdfPrint', async (original) => ({
            ...(await original<typeof import('@app/utils/pdfPrint')>()),
            renderPdfPagesForBrowserPrint: async (targetDocument: Document) => {
                rendered = true;
                expect(browserWindow.document.querySelectorAll('iframe[aria-hidden="true"]')).toHaveLength(1);
                const section = targetDocument.createElement('section');
                section.append(targetDocument.createElement('img'));
                targetDocument.querySelector('[data-browser-print-root]')?.append(section);
                throw new Error('The PDF page could not be rendered for print');
            },
        }));
        const scope = effectScope();
        try {
            const print = scope.run(() =>
                useWorkspacePrint({
                    totalPages: ref(1),
                    sourcePdf: ref(null),
                    workingCopyPath: ref(null),
                    fileName: ref('failed-print.pdf'),
                    hasPendingUnsavedChanges: ref(false),
                    getPrintableSourceData: async () => null,
                    createPrintableSourceBlob: async () => ({
                        blob: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)], { type: 'application/pdf' }),
                        dispose: async () => {
                            disposed = true;
                        },
                    }),
                }),
            );
            if (!print) {
                throw new Error('Missing print owner');
            }
            await print.handlePrintDialogSubmit({
                pageNumbers: [1],
                viewMode: 'single',
                orientation: 'auto',
            });
            expect(rendered).toBe(true);
            expect(disposed).toBe(true);
            expect(printHandoff).not.toHaveBeenCalled();
            expect(print.isPreparingPrint.value).toBe(false);
            expect(notices).not.toEqual([]);
            expect(browserWindow.document.querySelectorAll('iframe')).toHaveLength(0);
        } finally {
            vi.doUnmock('@app/utils/pdfPrint');
            scope.stop();
            await browserWindow.happyDOM.close();
        }
    });

    it('stops and releases a prepared print PDF when the dialog closes while it opens', async () => {
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return { id: 'print-notice' };
            },
            remove: () => undefined,
        }));
        const opening = Promise.withResolvers<undefined>();
        const continueOpen = Promise.withResolvers<undefined>();
        const render = vi.fn();
        let released = false;
        vi.doMock('@app/platform/browser-api/public', () => ({
            openBrowserPrintableRevision: async () => {
                opening.resolve(undefined);
                await continueOpen.promise;
                return { blob: new Blob([Uint8Array.of(0x25, 0x50, 0x44, 0x46)]), assertCurrent: async () => undefined };
            },
        }));
        vi.doMock('@app/utils/pdfPrint', async (original) => ({
            ...(await original<typeof import('@app/utils/pdfPrint')>()),
            renderPdfPagesForBrowserPrint: render,
        }));
        const scope = effectScope();
        const print = scope.run(() =>
            useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref(null),
                workingCopyPath: ref(null),
                fileName: ref('cancel-prepared.djvu'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: async () => null,
                preparePrintSource: async () => ({
                    status: 'printable-pdf',
                    documentRef: requireDocumentRef('browser://documents/prepared-print.pdf'),
                    release: async () => {
                        released = true;
                    },
                }),
            }),
        );
        if (!print) {
            throw new Error('Missing print owner');
        }
        print.handlePrintDialogOpenChange(true);
        const preparation = print.handlePrintDialogSubmit({
            viewMode: 'single',
            orientation: 'auto',
        });
        try {
            await opening.promise;
            print.handlePrintDialogOpenChange(false);
            continueOpen.resolve(undefined);
            await preparation;
            expect(render).not.toHaveBeenCalled();
            expect(released).toBe(true);
            expect(print.isPreparingPrint.value).toBe(false);
            expect(notices).toEqual([]);
        } finally {
            continueOpen.resolve(undefined);
            await preparation;
            vi.doUnmock('@app/platform/browser-api/public');
            vi.doUnmock('@app/utils/pdfPrint');
            scope.stop();
        }
    });

    it('cancels the in-flight engine layout job when the workspace print dialog closes', async () => {
        const notices: unknown[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: unknown) => {
                notices.push(notice);
                return { id: 'print-notice' };
            },
            remove: () => undefined,
        }));
        const layoutStarted = Promise.withResolvers<AbortSignal | undefined>();
        engineRun.mockImplementationOnce((_job: unknown, _inputs: unknown, options?: { signal?: AbortSignal }) => {
            layoutStarted.resolve(options?.signal);
            return new Promise<never>((_resolve, reject) => {
                options?.signal?.addEventListener(
                    'abort',
                    () => reject(options.signal?.reason ?? new DOMException('canceled', 'AbortError')),
                    { once: true },
                );
            });
        });
        const scope = effectScope();
        const input = new Uint8Array([1, 2, 3]);
        const print = scope.run(() =>
            useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref(null),
                workingCopyPath: ref(null),
                fileName: ref('cancel-print.pdf'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: async () => input,
            }),
        );
        if (!print) {
            throw new Error('Missing print owner');
        }
        print.handlePrintDialogOpenChange(true);
        const preparation = print.handlePrintDialogSubmit({
            viewMode: 'facing',
            orientation: 'landscape',
        });
        try {
            const signal = await layoutStarted.promise;
            expect(signal?.aborted).toBe(false);
            print.handlePrintDialogOpenChange(false);
            expect(signal?.aborted).toBe(true);
            await preparation;
            expect(print.isPreparingPrint.value).toBe(false);
            expect(notices).toEqual([]);
            expect(input).toEqual(new Uint8Array([1, 2, 3]));
        } finally {
            scope.stop();
        }
    });
});
