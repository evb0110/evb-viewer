import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { requirePageNumber, requirePageIndex } from '@contracts/pageNumbers';
import type { IPdfAnnotationParseResult } from '@contracts/pdfAnnotationParseTypes';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import { createStaleRevisionError, isStaleRevisionError } from '@contracts/documentMutationErrors';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, nextTick, ref, shallowRef, watch } from 'vue';
import type { IPdfRenderTask } from '@app/types/pdfDocument';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { createMockBrowserPdfLoader, createMockRustPdfDocuments } from './pdfDocumentSessionTestHarness';

const loggerError = vi.fn();
const loggerWarn = vi.fn();
const loggerDebug = vi.fn();
const rangeReadFailureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_RANGE_READ_FAILED',
    occurredAt: 1,
    severity: 'error',
};

vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        diagnostic: vi.fn(),
        diagnosticThrottled: vi.fn(),
        error: loggerError,
        warn: loggerWarn,
        warnThrottled: vi.fn(),
        debug: loggerDebug,
    },
}));

const rustDocuments = createMockRustPdfDocuments();
const browserPdfLoader = createMockBrowserPdfLoader();

vi.mock('@app/platform/browser-api/public', () => ({
    loadBrowserPdfDocument: browserPdfLoader.loadBrowserPdfDocument,
}));

const electronApi = createPlatformApiFixture({
    overrides: {
        documentFiles: {
            getDocumentRevision: rustDocuments.getDocumentRevision,
            getPdfViewerData: rustDocuments.getPdfViewerData,
            getPdfPageImage: rustDocuments.getPdfPageImage,
        },
    },
});

vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => electronApi }));

const { createPdfDocumentSession, PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT } =
    await import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession');
const { createPdfSourceJob } = await import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot');
const { PDF_PAGE_METRICS_DENSE_LIMIT, buildPageLayoutMetrics, isExplicitSparsePageMetrics, normalizePageMetrics } =
    await import('@app/modules/document-viewer/public');
const performanceProfileModule = await import('@app/utils/performanceProfile');
const { runCoordinatedPdfPageOperation } =
    await import('@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender');
const {
    recordPdfDocumentLoadedRevision,
    recordPdfDocumentOriginalAnnotations,
    readPdfDocumentOriginalAnnotationSource,
    readPdfDocumentOriginalAnnotations,
} = await import('@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision');

function originalAnnotations(revision: IPdfAnnotationParseResult['documentRevisionToken']): IPdfAnnotationParseResult {
    return {
        documentRevisionToken: revision,
        pageCount: 1,
        foreign: [],
        entities: [
            {
                kind: 'text-box',
                pageIndex: requirePageIndex(0),
                objectNumber: 6,
                generationNumber: 0,
                name: 'large-original-appearance',
                author: null,
                createdAt: null,
                modifiedAt: null,
                text: 'Original text',
                rect: {
                    left: 0.1,
                    top: 0.2,
                    width: 0.3,
                    height: 0.1,
                },
                rotation: 0,
                fontSize: 12,
                color: '#000000',
            },
        ],
    };
}

describe('PdfDocumentSession document loading', () => {
    const sparsePageCount = PDF_PAGE_METRICS_DENSE_LIMIT + 1;

    beforeEach(() => {
        vi.clearAllMocks();
        loggerError.mockReturnValue(rangeReadFailureReceipt);
        rustDocuments.reset();
        browserPdfLoader.reset();
    });

    it('waits for reading admission before exposing the accepted document and geometry', async () => {
        const countSeen = Promise.withResolvers<number | null>();
        const admitted = Promise.withResolvers<undefined>();
        const documentState = createPdfDocumentSession({
            workingCopyPath: ref(requireDocumentRef('/tmp/admitted-count.pdf')),
            admitOpeningSource: async (_source, readCount) => {
                countSeen.resolve(await readCount());
                await admitted.promise;
            },
        });
        const loading = documentState.loadPdf(new Blob(['pdf']));
        try {
            expect(await countSeen.promise).toBe(1);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
            expect(documentState.numPages.value).toBe(0);
            expect(documentState.pageMetrics.value).toEqual([]);
            admitted.resolve(undefined);
            await expect(loading).resolves.not.toBeNull();
            expect(documentState.pageMetrics.value).toEqual([
                {
                    width: 100,
                    height: 200,
                    rotation: 0,
                    userUnit: 1,
                },
            ]);
        } finally {
            admitted.resolve(undefined);
            await loading;
            await documentState.dispose();
        }
    });

    it('keeps a replacement when an older reading admission finishes late', async () => {
        const oldPath = requireDocumentRef('/tmp/older-count.pdf');
        const path = ref(oldPath);
        const reached = Promise.withResolvers<undefined>();
        const release = Promise.withResolvers<undefined>();
        const retired = Promise.withResolvers<undefined>();
        browserPdfLoader.enqueueOpen({
            onDestroy: async (originalDestroy) => {
                await originalDestroy();
                retired.resolve(undefined);
            },
        });
        browserPdfLoader.enqueueOpen();
        const documentState = createPdfDocumentSession({
            workingCopyPath: path,
            admitOpeningSource: async (source, readCount) => {
                await readCount();
                if (source === oldPath) {
                    reached.resolve(undefined);
                    await release.promise;
                }
            },
        });
        const older = documentState.loadPdf(new Blob(['old']));
        try {
            await reached.promise;
            path.value = requireDocumentRef('/tmp/replacement-count.pdf');
            const replacement = new Blob(['new']);
            await expect(documentState.loadPdf(replacement)).resolves.not.toBeNull();
            release.resolve(undefined);
            await expect(older).resolves.toBeNull();
            await retired.promise;
            expect(documentState.acceptedSource.value).toBe(replacement);
            expect(documentState.loadError.value).toBeNull();
            expect(documentState.pageMetrics.value).toEqual([
                {
                    width: 100,
                    height: 200,
                    rotation: 0,
                    userUnit: 1,
                },
            ]);
        } finally {
            release.resolve(undefined);
            await older;
            await documentState.dispose();
        }
    });

    it.each([90, 45])('accepts readonly surface page tables only for right-angle rotation %s', (rotation) => {
        const documentState = createPdfDocumentSession();
        const pages = Object.freeze([
            Object.freeze({
                widthPoints: 600,
                heightPoints: 780,
                rotation,
                userUnit: 1,
            }),
        ]);

        expect(
            documentState.seedTrustedPageGeometry({
                pageNumber: requirePageNumber(1),
                pageCount: 1,
                pages,
            }),
        ).toBe(rotation !== 45);
        expect(documentState.pageMetrics.value).toEqual(
            rotation === 45
                ? []
                : [
                      {
                          width: rotation === 90 || rotation === 270 ? 780 : 600,
                          height: rotation === 90 || rotation === 270 ? 600 : 780,
                          rotation,
                          userUnit: 1,
                      },
                  ],
        );
        documentState.cleanup();
    });

    it('stages the full opening table but replaces it with the admitted revision and later rewrites', async () => {
        const path = requireDocumentRef('/tmp/seeded-native-geometry.pdf');
        const revision = requireDocumentRevisionToken('rev-admitted');
        const rewrittenRevision = requireDocumentRevisionToken('rev-rewritten');
        const documentState = createPdfDocumentSession();
        expect(
            documentState.seedTrustedPageGeometry({
                pageNumber: requirePageNumber(1),
                pageCount: 2,
                pages: [
                    {
                        widthPoints: 600,
                        heightPoints: 780,
                        rotation: 0,
                        userUnit: 1,
                    },
                    {
                        widthPoints: 880,
                        heightPoints: 580,
                        rotation: 90,
                        userUnit: 1.25,
                    },
                ],
            }),
        ).toBe(true);
        expect(documentState.pageMetrics.value).toEqual([
            {
                width: 600,
                height: 780,
                rotation: 0,
                userUnit: 1,
            },
            {
                width: 725,
                height: 1100,
                rotation: 90,
                userUnit: 1.25,
            },
        ]);
        expect(documentState.basePageWidth.value).toBe(725);
        let currentWidth = 620;
        rustDocuments.setDocument(path, {
            revision,
            pageCount: 2,
            page: () => ({ width: currentWidth, height: 800 }),
        });
        Reflect.set(
            electronApi.documentFiles,
            'getPdfNativePageSizes',
            async (_path: string, options: { expectedDocumentRevisionToken: string }) => ({
                kind: 'exact',
                documentRef: path,
                documentRevisionToken: options.expectedDocumentRevisionToken,
                pageCount: 2,
                pages: Array.from({ length: 2 }, (_, index) => ({
                    pageNumber: requirePageNumber(index + 1),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: currentWidth,
                    heightPoints: 800,
                    rotation: 0,
                    userUnit: 1,
                })),
            }),
        );
        try {
            const source = {
                kind: 'path' as const,
                path,
                size: 2048,
                revision,
            };
            await expect(documentState.loadPdf(source)).resolves.not.toBeNull();
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual([620, 620]);
            expect(documentState.basePageWidth.value).toBe(620);

            currentWidth = 700;
            rustDocuments.advanceRevision(path, rewrittenRevision, {
                page: () => ({ width: currentWidth, height: 800 }),
            });
            await expect(
                documentState.loadPdf({
                    ...source,
                    revision: rewrittenRevision,
                }),
            ).resolves.not.toBeNull();
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual([700, 700]);
            expect(documentState.basePageWidth.value).toBe(700);
        } finally {
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('keeps original annotation bytes until the last linked view and its PDF teardown settle', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'pdf-original-source-'));
        const snapshot = requireDocumentRef(join(directory, 'original.pdf'));
        const bytes = Buffer.from('immutable original annotation appearance');
        await writeFile(snapshot, bytes);
        const revision = requireDocumentRevisionToken('drt1:original-source');
        const destroyStarted = Promise.withResolvers<undefined>();
        const destruction = Promise.withResolvers<undefined>();
        browserPdfLoader.enqueueOpen({
            onDestroy: async (originalDestroy) => {
                destroyStarted.resolve(undefined);
                await destruction.promise;
                await originalDestroy();
            },
        });
        const documentState = createPdfDocumentSession();
        const left = documentState.attachView();
        const right = documentState.attachView();
        try {
            await documentState.loadPdf(new Blob(['pdf']));
            const document = documentState.pdfDocument.value!;
            recordPdfDocumentLoadedRevision(document, revision);
            await recordPdfDocumentOriginalAnnotations(document, originalAnnotations(revision), async () => ({
                ref: snapshot,
                release: () => rm(snapshot),
            }));
            await left.dispose();
            expect(await readFile(snapshot)).toEqual(bytes);
            expect(documentState.pdfDocument.value).toBe(document);
            await right.dispose();
            await destroyStarted.promise;
            expect(await readFile(snapshot)).toEqual(bytes);
            destruction.resolve(undefined);
            await vi.waitFor(() => expect(existsSync(snapshot), 'retired PDF source no longer occupies disk').toBe(false));
        } finally {
            destruction.resolve(undefined);
            await documentState.dispose();
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('keeps the original appearance pin through saved path replacements and releases it on a new open', async () => {
        const path = requireDocumentRef('/managed/annotations.pdf');
        const pinned = requireDocumentRef('/managed/original-annotations.pdf');
        const release = vi.fn(async () => {});
        const revision = ref(requireDocumentRevisionToken('opened'));
        const src = computed(() => ({ kind: 'path' as const, path, size: 2048, revision: revision.value }));
        const session = createPdfDocumentSession({ src, documentRevisionToken: revision });
        session.attachView();
        rustDocuments.setDocument(path, { revision: revision.value, pageCount: 1 });
        try {
            await session.loadPublishedSource()?.finished;
            await recordPdfDocumentOriginalAnnotations(session.pdfDocument.value!, originalAnnotations(revision.value), async () => ({
                ref: pinned,
                release,
            }));
            for (const token of ['saved-ink', 'saved-edit']) {
                revision.value = requireDocumentRevisionToken(token);
                rustDocuments.advanceRevision(path, revision.value);
                await expect(session.admit(createPdfSourceJob('adopt-preserved', { src })).finished).resolves.toEqual({
                    status: 'presented',
                });
                const current = session.pdfDocument.value!;
                expect(readPdfDocumentOriginalAnnotations(current)).toBeNull();
                await recordPdfDocumentOriginalAnnotations(current, originalAnnotations(revision.value));
                expect(readPdfDocumentOriginalAnnotations(current)?.documentRevisionToken).toBe(revision.value);
                expect(await readPdfDocumentOriginalAnnotationSource(current)).toBe(pinned);
                expect(release).not.toHaveBeenCalled();
            }
            await expect(session.admit(createPdfSourceJob('open', { src })).finished).resolves.toEqual({ status: 'presented' });
            expect(await readPdfDocumentOriginalAnnotationSource(session.pdfDocument.value!)).toBeNull();
            expect(release).toHaveBeenCalledOnce();
        } finally {
            await session.dispose();
        }
    });

    it('uses authoritative engine geometry after declining a provisional baseline', async () => {
        const documentState = createPdfDocumentSession();
        expect(
            documentState.seedTrustedPageGeometry({
                pageNumber: requirePageNumber(1),
                pageCount: 1,
            }),
        ).toBe(false);

        const result = await documentState.loadPdf(new Blob(['pdf'], { type: 'application/pdf' }));

        expect(result).not.toBeNull();
        expect(documentState.pageMetrics.value).toEqual([
            {
                width: 100,
                height: 200,
                rotation: 0,
                userUnit: 1,
            },
        ]);
        expect(documentState.basePageWidth.value).toBe(100);
        expect(documentState.basePageHeight.value).toBe(200);
        expect(documentState.hasExactPageGeometry(requirePageNumber(1))).toBe(true);
        await documentState.dispose();
    });

    it('publishes exact opening geometry before the document loads and keeps it final', async () => {
        const pageCount = 6;
        const revision = requireDocumentRevisionToken('rev-native-geometry');
        const path = requireDocumentRef('/tmp/native-geometry.pdf');
        const ready = Promise.withResolvers<undefined>();
        rustDocuments.setDocument(path, {
            revision,
            pageCount,
            page: () => ({ width: 600, height: 792 }),
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    await ready.promise;
                    return defaultResolve();
                }
                if (query.kind === 'page' && query.pageNumber > 1) {
                    // The document worker is still busy rasterizing another page.
                    return new Promise(() => {});
                }
                return defaultResolve();
            },
        });
        const getPdfNativePageSizes = vi.fn(async () => ({
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount,
            pages: Array.from({ length: pageCount }, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0 as const,
                userUnit: 1,
            })),
        }));
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', getPdfNativePageSizes);
        const documentState = createPdfDocumentSession();
        try {
            const loading = documentState.loadPdf({
                kind: 'path',
                path,
                size: 2048,
                revision,
            });
            try {
                await vi.waitFor(() =>
                    expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual(Array(pageCount).fill(612)),
                );
                expect(documentState.pdfDocument.value).toBeNull();
                expect(documentState.acceptedSource.value).toBeNull();
            } finally {
                ready.resolve(undefined);
            }
            const result = await loading;
            expect(result).not.toBeNull();
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual(Array(pageCount).fill(612));
            expect(loggerWarn).toHaveBeenCalledWith(
                'pdf-document',
                expect.stringContaining('Bulk page geometry disagrees with the viewer page'),
                expect.anything(),
            );
            // A range request needs no worker page query while another page renders.
            await expect(documentState.ensurePageMetricsInRange(4, 5)).resolves.toBe(false);
            expect(rustDocuments.countQueries('page')).toBe(1);
        } finally {
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('discards native geometry while the invalidated view is still cancelling', async () => {
        const path = requireDocumentRef('/tmp/invalidated-native-geometry.pdf');
        const revision = requireDocumentRevisionToken('rev-invalidated-native-geometry');
        const geometry = {
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount: 1,
            pages: [
                {
                    pageNumber: requirePageNumber(1),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0 as const,
                    userUnit: 1,
                },
            ],
        };
        const nativeStarted = Promise.withResolvers<undefined>();
        const nativeResult = Promise.withResolvers<typeof geometry>();
        const cancellation = Promise.withResolvers<undefined>();
        const cancelling = Promise.withResolvers<undefined>();
        const ready = Promise.withResolvers<undefined>();
        rustDocuments.setDocument(path, {
            revision,
            pageCount: 1,
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    await ready.promise;
                }
                return defaultResolve();
            },
        });
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', async () => {
            nativeStarted.resolve(undefined);
            return nativeResult.promise;
        });
        const documentState = createPdfDocumentSession();
        const view = documentState.attachView();
        view.subscribe((transition) => {
            if (transition.phase !== 'invalidated') {
                return;
            }
            cancelling.resolve(undefined);
            return cancellation.promise;
        });
        let invalidating: Promise<void> | null = null;
        try {
            const loading = documentState.loadPdf({
                kind: 'path',
                path,
                size: 2048,
                revision,
            });
            await nativeStarted.promise;
            invalidating = documentState.invalidate('source-replaced');
            await cancelling.promise;
            nativeResult.resolve(geometry);
            ready.resolve(undefined);
            await expect(loading).resolves.toBeNull();
            expect(documentState.pageMetrics.value).toEqual([]);
            expect(documentState.numPages.value).toBe(0);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
        } finally {
            cancellation.resolve(undefined);
            nativeResult.resolve(geometry);
            ready.resolve(undefined);
            await invalidating;
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('rejects a native page-count mismatch before publishing or admitting the document', async () => {
        const path = requireDocumentRef('/tmp/mismatched-native-count.pdf');
        const revision = requireDocumentRevisionToken('rev-mismatched-native-count');
        const pageCount = 2;
        const countSeen = Promise.withResolvers<number | null>();
        const ready = Promise.withResolvers<undefined>();
        rustDocuments.setDocument(path, {
            revision,
            pageCount: 1,
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    await ready.promise;
                }
                return defaultResolve();
            },
        });
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', async () => ({
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount,
            pages: Array.from({ length: pageCount }, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0 as const,
                userUnit: 1,
            })),
        }));
        const documentState = createPdfDocumentSession({
            workingCopyPath: ref(path),
            admitOpeningSource: async (_source, readCount) => {
                countSeen.resolve(await readCount());
            },
        });
        const publications: Array<{
            hasDocument: boolean;
            hasSource: boolean;
        }> = [];
        const stopWatching = watch(
            [documentState.pdfDocument, documentState.acceptedSource],
            ([publishedDocument, publishedSource]) => {
                if (publishedDocument || publishedSource) {
                    publications.push({
                        hasDocument: publishedDocument !== null,
                        hasSource: publishedSource !== null,
                    });
                }
            },
            { flush: 'sync' },
        );
        try {
            const loading = documentState.loadPdf({
                kind: 'path',
                path,
                size: 2048,
                revision,
            });
            await vi.waitFor(() => expect(documentState.pageMetrics.value).toHaveLength(pageCount));
            ready.resolve(undefined);
            await expect(loading).resolves.toBeNull();
            await expect(countSeen.promise).resolves.toBeNull();
            expect(publications).toEqual([]);
            expect(documentState.loadError.value).toBeInstanceOf(RangeError);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
            expect(documentState.pageMetrics.value).toEqual([]);
            expect(documentState.numPages.value).toBe(0);
        } finally {
            ready.resolve(undefined);
            stopWatching();
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it.each(['matching', 'stale-revision'])('keeps Blob reading and admits only matching native geometry: %s', async (witness) => {
        const path = requireDocumentRef('/tmp/blob-native-geometry.pdf');
        const revision = requireDocumentRevisionToken('rev-blob-native');
        const workingCopyPath = ref(path);
        const documentRevisionToken = ref(revision);
        const pageCount = 1_001;
        const source = new Blob(['pdf'], { type: 'application/pdf' });
        browserPdfLoader.enqueueOpen({ pageCount });
        rustDocuments.setDocument(path, {
            revision,
            pageCount,
            page: () => ({ width: 100, height: 200 }),
        });
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', async () => {
            if (witness === 'stale-revision') {
                documentRevisionToken.value = requireDocumentRevisionToken('rev-newer');
                rustDocuments.advanceRevision(path, documentRevisionToken.value, { pageCount: 1 });
            }
            return {
                kind: 'exact',
                documentRef: path,
                documentRevisionToken: revision,
                pageCount,
                pages: Array.from({ length: pageCount }, (_, index) => ({
                    pageNumber: requirePageNumber(index + 1),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: index === 1 ? 400 : 100,
                    heightPoints: 200,
                    rotation: 0,
                    userUnit: 1,
                })),
            };
        });
        const documentState = createPdfDocumentSession({
            workingCopyPath,
            documentRevisionToken,
        });
        try {
            await expect(documentState.loadPdf(source)).resolves.not.toBeNull();
            expect(documentState.acceptedSource.value).toBe(source);
            const page = await documentState.pdfDocument.value!.getPage(pageCount);
            await expect(page.getTextContent()).resolves.toMatchObject({ items: [] });
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual(
                Array.from({ length: pageCount }, (_, index) => (witness === 'matching' && index === 1 ? 400 : 100)),
            );
        } finally {
            documentState.cleanup();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('keeps million-page metric hydration sparse and cancels a far scroll', async () => {
        const pageCount = 1_000_000;
        const path = requireDocumentRef('/tmp/million-pages.pdf');
        const farPageReady = Promise.withResolvers<undefined>();
        const farSignals: Array<AbortSignal | undefined> = [];
        rustDocuments.setDocument(path, {
            pageCount,
            page: (pageNumber) => (pageNumber === 1 ? { width: 300, height: 500 } : { width: 320, height: 520 }),
            onQuery: async (query, { signal, defaultResolve }) => {
                if (query.kind === 'page' && query.pageNumber > 1) {
                    farSignals.push(signal);
                    await farPageReady.promise;
                }
                return defaultResolve();
            },
        });

        const documentState = createPdfDocumentSession();
        const result = await documentState.loadPdf({
            kind: 'path',
            path,
            size: 2048,
        });

        expect(result).not.toBeNull();
        expect(documentState.numPages.value).toBe(pageCount);
        expect(documentState.pageMetrics.value.length).toBe(1);
        expect(Object.keys(documentState.pageMetrics.value)).toEqual(['0']);

        const farScroll = documentState.ensurePageMetricsInRange(pageCount - 1, pageCount);
        await vi.waitFor(() => {
            expect(rustDocuments.countQueries('page')).toBe(3);
        });

        documentState.cleanup();
        await vi.waitFor(() => {
            expect(farSignals).toHaveLength(2);
            expect(farSignals.every((signal) => signal?.aborted === true)).toBe(true);
        });
        farPageReady.resolve(undefined);

        await expect(farScroll).resolves.toBe(false);
        expect(documentState.pageMetrics.value).toEqual([]);
        expect(documentState.numPages.value).toBe(0);
    });

    it('settles metric hydration when the document aborts during cleanup', async () => {
        const path = requireDocumentRef('/tmp/transport-destroyed.pdf');
        const pendingPage = Promise.withResolvers<never>();
        rustDocuments.setDocument(path, {
            pageCount: sparsePageCount,
            page: () => ({ width: 300, height: 500 }),
            onQuery: (query, { defaultResolve }) => {
                if (query.kind === 'page' && query.pageNumber > 1) {
                    return pendingPage.promise;
                }
                return defaultResolve();
            },
        });

        const documentState = createPdfDocumentSession();
        await documentState.loadPdf({
            kind: 'path',
            path,
            size: 2048,
        });

        const hydration = documentState.ensurePageMetricsInRange(2, 3);
        await vi.waitFor(() => {
            expect(rustDocuments.countQueries('page')).toBe(3);
        });

        documentState.cleanup();
        pendingPage.reject(new Error('Transport destroyed'));

        await expect(hydration).resolves.toBe(false);
    });

    it('uses the largest measured page as the fit baseline when page sizes differ', async () => {
        const path = requireDocumentRef('/tmp/mixed-sizes.pdf');
        const metrics = [
            { width: 180, height: 240 },
            { width: 612, height: 792 },
            { width: 320, height: 640 },
        ];
        rustDocuments.setDocument(path, {
            pageCount: 3,
            page: (pageNumber) => metrics[pageNumber - 1]!,
        });

        const documentState = createPdfDocumentSession();
        const result = await documentState.loadPdf({
            kind: 'path',
            path,
            size: 1024,
        });

        expect(result).not.toBeNull();
        expect(documentState.basePageWidth.value).toBe(612);
        expect(documentState.basePageHeight.value).toBe(792);
        expect(documentState.pageMetrics.value).toEqual([
            {
                width: 180,
                height: 240,
                rotation: 0,
                userUnit: 1,
            },
            {
                width: 612,
                height: 792,
                rotation: 0,
                userUnit: 1,
            },
            {
                width: 320,
                height: 640,
                rotation: 0,
                userUnit: 1,
            },
        ]);
        expect(rustDocuments.countQueries('page')).toBe(3);
        await expect(documentState.ensurePageMetricsInRange(2, 3)).resolves.toBe(false);
        expect(rustDocuments.countQueries('page')).toBe(3);
        await documentState.dispose();
    });

    it.each(['getDocumentRevision', 'getPdfViewerData', 'blob-open'] as const)(
        'returns null and clears loading when initial read fails (%s)',
        async (stage) => {
            const readError = new Error('read failed');
            const path = requireDocumentRef(`/tmp/initial-fail-${stage}.pdf`);
            if (stage === 'getDocumentRevision') {
                rustDocuments.getDocumentRevision.mockRejectedValueOnce(readError);
            } else if (stage === 'getPdfViewerData') {
                rustDocuments.setDocument(path, {
                    onQuery: () => Promise.reject(readError),
                });
            } else {
                browserPdfLoader.enqueueRejectedOpen(readError);
            }

            const documentState = createPdfDocumentSession();
            const result = await documentState.loadPdf(
                stage === 'blob-open'
                    ? new Blob(['pdf'], { type: 'application/pdf' })
                    : {
                          kind: 'path',
                          path,
                          size: 7,
                      },
            );

            expect(result).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
            expect(documentState.isLoading.value).toBe(false);
            expect(documentState.loadState.value.status).toBe('failed');
            expect(documentState.loadError.value).toBe(readError);
            expect(loggerError).toHaveBeenCalledWith('pdf-document', 'Failed to load PDF', readError, {
                code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED',
            });
            await documentState.dispose();
        },
    );

    it.each(['path', 'blob'] as const)(
        'fails the load instead of hanging when a stale revision rejects during document open (%s)',
        async (sourceKind) => {
            const path = requireDocumentRef(`/tmp/late-failure-${sourceKind}.pdf`);
            const initialRevision = requireDocumentRevisionToken(`rev-open-1-${sourceKind}`);
            const newerRevision = requireDocumentRevisionToken(`rev-open-2-${sourceKind}`);
            if (sourceKind === 'path') {
                rustDocuments.setDocument(path, {
                    revision: initialRevision,
                    pageCount: 1,
                });
                rustDocuments.getDocumentRevision.mockImplementationOnce(async (targetPath) => {
                    const info = {
                        version: 1 as const,
                        token: initialRevision,
                        documentRef: targetPath,
                        authority: 'electron-working-copy' as const,
                        contentRevision: 1,
                        mintedAt: requireEpochMs(1_700_000_000_001),
                    };
                    // Working copy advances before the document query runs, so getPdfViewerData rejects with STALE_REVISION.
                    rustDocuments.advanceRevision(path, newerRevision);
                    return info;
                });
            } else {
                browserPdfLoader.enqueueRejectedOpen(
                    createStaleRevisionError({
                        documentRef: path,
                        expectedRevision: initialRevision,
                        actualRevision: newerRevision,
                    }),
                    { triggerRangeReadFailure: true },
                );
            }

            const documentState = createPdfDocumentSession();
            const result = await documentState.loadPdf(
                sourceKind === 'blob'
                    ? new Blob(['pdf'], { type: 'application/pdf' })
                    : {
                          kind: 'path',
                          path,
                          size: 1024 * 1024 + 512,
                      },
            );

            expect(result).toBeNull();
            expect(documentState.isLoading.value).toBe(false);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.loadState.value.status).toBe('failed');
            expect(isStaleRevisionError(documentState.loadError.value)).toBe(true);
            expect(loggerError).toHaveBeenNthCalledWith(1, 'pdf-document', 'Failed to read PDF range chunk', expect.any(Error), {
                code: 'RENDERER_PDF_RANGE_READ_FAILED',
            });
            expect(loggerError).toHaveBeenNthCalledWith(
                2,
                'pdf-document',
                'Failed to load PDF',
                expect.any(Error),
                rangeReadFailureReceipt,
            );
            await documentState.dispose();
        },
    );

    it('fails the load when a stale revision rejects during initial page geometry read', async () => {
        const path = requireDocumentRef('/tmp/late-page-failure.pdf');
        const initialRevision = requireDocumentRevisionToken('rev-page-open-1');
        const newerRevision = requireDocumentRevisionToken('rev-page-open-2');
        rustDocuments.setDocument(path, {
            revision: initialRevision,
            pageCount: 2,
            onQuery: (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    const info = defaultResolve();
                    rustDocuments.advanceRevision(path, newerRevision);
                    return info;
                }
                return defaultResolve();
            },
        });

        const documentState = createPdfDocumentSession();
        const result = await documentState.loadPdf({
            kind: 'path',
            path,
            size: 1024 * 1024 + 512,
        });

        expect(result).toBeNull();
        expect(documentState.isLoading.value).toBe(false);
        expect(documentState.pdfDocument.value).toBeNull();
        expect(documentState.acceptedSource.value).toBeNull();
        expect(documentState.loadState.value.status).toBe('failed');
        expect(isStaleRevisionError(documentState.loadError.value)).toBe(true);
        expect(loggerError).toHaveBeenCalledWith('pdf-document', 'Failed to read PDF range chunk', expect.any(Error), {
            code: 'RENDERER_PDF_RANGE_READ_FAILED',
        });
        await documentState.dispose();
    });

    it.each([{ staleReadOutcome: 'resolves' }, { staleReadOutcome: 'rejects' }] as const)(
        'lets load B finish before stale load A $staleReadOutcome its pending document query',
        async ({ staleReadOutcome }) => {
            const pathA = requireDocumentRef('/tmp/range-session-a.pdf');
            const pathB = requireDocumentRef('/tmp/range-session-b.pdf');
            const revisionA = requireDocumentRevisionToken('rev-session-a');
            const revisionB = requireDocumentRevisionToken('rev-session-b');
            const staleQueryStarted = Promise.withResolvers<undefined>();
            const staleRead = Promise.withResolvers<undefined>();
            const stalePlatformReadSettled = Promise.withResolvers<undefined>();
            let staleSignal: AbortSignal | undefined;

            rustDocuments.setDocument(pathA, {
                revision: revisionA,
                pageCount: 1,
                onQuery: async (query, { signal, defaultResolve }) => {
                    if (query.kind === 'text') {
                        staleSignal = signal;
                        staleQueryStarted.resolve(undefined);
                        try {
                            await staleRead.promise;
                            stalePlatformReadSettled.resolve(undefined);
                            return defaultResolve();
                        } catch (error) {
                            stalePlatformReadSettled.resolve(undefined);
                            throw error;
                        }
                    }
                    return defaultResolve();
                },
            });
            const loadBReady = Promise.withResolvers<undefined>();
            rustDocuments.setDocument(pathB, {
                revision: revisionB,
                pageCount: 2,
                onQuery: async (query, { defaultResolve }) => {
                    if (query.kind === 'document') {
                        await loadBReady.promise;
                    }
                    return defaultResolve();
                },
            });

            const documentState = createPdfDocumentSession();
            const sourceA = {
                kind: 'path' as const,
                path: pathA,
                size: 4 * 1024 * 1024,
                revision: revisionA,
            };
            const sourceB = {
                kind: 'path' as const,
                path: pathB,
                size: 4 * 1024 * 1024,
                revision: revisionB,
            };

            const loadedA = await documentState.loadPdf(sourceA);
            expect(loadedA).not.toBeNull();
            const documentA = loadedA!.document;
            const pageA = await documentState.getPage(requirePageNumber(1, 1));
            const pendingTextRead = pageA.getTextContent().catch(() => null);
            await staleQueryStarted.promise;

            const loadB = documentState.loadPdf(sourceB);
            await vi.waitFor(() => {
                expect(staleSignal?.aborted).toBe(true);
                expect(documentA.destroyed).toBe(true);
            });

            loadBReady.resolve(undefined);
            const loadedB = await loadB;
            expect(loadedB).not.toBeNull();
            const documentB = loadedB!.document;
            expect(documentState.pdfDocument.value).toBe(documentB);
            expect(documentState.acceptedSource.value).toBe(sourceB);

            if (staleReadOutcome === 'resolves') {
                staleRead.resolve(undefined);
            } else {
                staleRead.reject(
                    createStaleRevisionError({
                        documentRef: pathA,
                        expectedRevision: revisionA,
                        actualRevision: requireDocumentRevisionToken('rev-session-a-newer'),
                    }),
                );
            }
            await stalePlatformReadSettled.promise;
            await pendingTextRead;
            await new Promise<void>((resolve) => {
                setTimeout(resolve, 0);
            });

            expect(documentB.destroyed).toBe(false);
            expect(documentState.pdfDocument.value).toBe(documentB);
            expect(documentState.acceptedSource.value).toBe(sourceB);
            expect(documentState.loadError.value).toBeNull();
            expect(loggerError).not.toHaveBeenCalledWith(
                'pdf-document',
                'Failed to read PDF range chunk',
                expect.anything(),
                expect.anything(),
            );
            await documentState.dispose();
        },
    );

    it('pins the fetched revision across viewer-data and page-image reads when a path source omits its revision', async () => {
        const path = requireDocumentRef('/tmp/revision-pinned-reads.pdf');
        const revision = requireDocumentRevisionToken('rev-pinned-auto');
        rustDocuments.setDocument(path, {
            revision,
            pageCount: 1,
            page: () => ({
                width: 100,
                height: 200,
                stampSize: { width: 4, height: 3 },
            }),
        });

        const documentState = createPdfDocumentSession();
        const loaded = await documentState.loadPdf({
            kind: 'path',
            path,
            size: 20 * 1024 * 1024,
        });

        expect(loaded).not.toBeNull();
        expect(rustDocuments.getDocumentRevision).toHaveBeenCalledExactlyOnceWith(path);
        const page = await documentState.getPage(requirePageNumber(1, 1));
        await page.getTextContent();
        const stamp = await page.getStampImage({ num: 7, gen: 0 }, new AbortController().signal);

        expect(stamp).toEqual({
            width: 4,
            height: 3,
            pixels: expect.any(Uint8Array),
        });
        expect(stamp?.pixels).toHaveLength(4 * 3 * 4);
        expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(
            path,
            expect.objectContaining({
                query: { kind: 'document' },
                expectedDocumentRevisionToken: revision,
            }),
        );
        expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(
            path,
            expect.objectContaining({
                query: { kind: 'text', pageNumber: 1, options: {} },
                expectedDocumentRevisionToken: revision,
            }),
        );
        expect(rustDocuments.getPdfPageImage).toHaveBeenCalledWith(
            path,
            expect.objectContaining({
                expectedDocumentRevisionToken: revision,
                request: expect.objectContaining({
                    pageNumber: 1,
                    width: 4,
                    height: 3,
                    stamp: { num: 7, gen: 0 },
                }),
            }),
        );
        await documentState.dispose();
    });

    it.each(['queued', 'in flight'] as const)('cancels an old tile (%s) while Save adopts the new path revision', async (timing) => {
        const path = requireDocumentRef('/tmp/saved-path.pdf');
        const revision = requireDocumentRevisionToken('before-save');
        const saved = requireDocumentRevisionToken('after-save');
        const documentRevisionToken = ref(revision);
        const isAnySaving = ref(false);
        const session = createPdfDocumentSession({ workingCopyPath: ref(path), documentRevisionToken, isAnySaving });
        const source = { kind: 'path' as const, path, revision, size: 17 * 1024 * 1024 };
        const started = Promise.withResolvers<void>();
        const result = Promise.withResolvers<never>();
        rustDocuments.setDocument(path, {
            revision,
            pageCount: 1,
            onPageImage: () => {
                started.resolve();
                return result.promise;
            },
        });
        const write = vi.fn();
        const paint = async () => {
            const page = await session.getPage(requirePageNumber(1, 1));
            return page.render({
                canvas: null,
                viewport: page.getViewport({ scale: 1 }),
                rasterTarget: { width: 2, height: 2, write },
            }).promise;
        };
        try {
            const opened = await session.loadPdf(source);
            isAnySaving.value = true;
            const pending = timing === 'in flight' ? paint() : null;
            if (pending) {
                await started.promise;
            }
            // The store announces the committed bytes before Save publishes the replacement reader.
            rustDocuments.setDocument(path, { revision: saved, pageCount: 1 });
            documentRevisionToken.value = saved;
            if (pending) {
                result.reject(createStaleRevisionError({ documentRef: path, expectedRevision: revision, actualRevision: saved }));
            }
            await expect(pending ?? paint()).rejects.toMatchObject({ name: 'RenderingCancelledException' });
            expect(write).not.toHaveBeenCalled();
            expect(session.pdfDocument.value).toBe(opened!.document);
            expect(session.rasterScheduler?.snapshot().accepting).toBe(false);
            expect(session.loadError.value).toBeNull();
            expect(loggerError).not.toHaveBeenCalled();

            await session.loadPdf({ ...source, revision: saved });
            isAnySaving.value = false;
            await paint();
            expect(write).toHaveBeenCalledOnce();
        } finally {
            await session.dispose();
        }
    });

    it('still fails a path read during Save if the store reports an unexpected revision', async () => {
        const path = requireDocumentRef('/tmp/save-conflict.pdf');
        const revision = rustDocuments.setDocument(path, { pageCount: 1 });
        const isAnySaving = ref(false);
        const session = createPdfDocumentSession({ workingCopyPath: ref(path), documentRevisionToken: ref(revision), isAnySaving });
        try {
            await session.loadPdf({ kind: 'path', path, revision, size: 17 * 1024 * 1024 });
            const page = await session.getPage(requirePageNumber(1, 1));
            isAnySaving.value = true;
            rustDocuments.advanceRevision(path, requireDocumentRevisionToken('unacknowledged'));
            await expect(page.getTextContent()).rejects.toSatisfy(isStaleRevisionError);
            expect(session.pdfDocument.value).toBeNull();
            expect(isStaleRevisionError(session.loadError.value)).toBe(true);
        } finally {
            await session.dispose();
        }
    });

    it.each(['viewer-data', 'page-image', 'blob-reader'] as const)(
        'invalidates an accepted document when a later read hits a stale revision (%s)',
        async (channel) => {
            const path = requireDocumentRef(`/tmp/post-load-stale-${channel}.pdf`);
            const initialRevision = requireDocumentRevisionToken(`rev-initial-${channel}`);
            const nextRevision = requireDocumentRevisionToken(`rev-next-${channel}`);
            const documentState = createPdfDocumentSession();

            let blobHandle: ReturnType<typeof browserPdfLoader.enqueueOpen> | null = null;
            if (channel === 'blob-reader') {
                blobHandle = browserPdfLoader.enqueueOpen();
                await expect(documentState.loadPdf(new Blob(['pdf'], { type: 'application/pdf' }))).resolves.not.toBeNull();
            } else {
                rustDocuments.setDocument(path, {
                    revision: initialRevision,
                    pageCount: 1,
                    page: () => ({
                        width: 100,
                        height: 200,
                        stampSize: { width: 2, height: 2 },
                    }),
                    onQuery: (query, { defaultResolve }) => {
                        if (channel === 'page-image' && query.kind === 'stampSize') {
                            const size = defaultResolve();
                            // Advance revision right before getPdfPageImage runs.
                            rustDocuments.advanceRevision(path, nextRevision);
                            return size;
                        }
                        return defaultResolve();
                    },
                });
                await expect(
                    documentState.loadPdf({
                        kind: 'path',
                        path,
                        size: 1024 * 1024 * 2 + 512,
                        revision: initialRevision,
                    }),
                ).resolves.not.toBeNull();
            }

            const acceptedDocument = documentState.pdfDocument.value!;
            expect(acceptedDocument).not.toBeNull();
            const page = await documentState.getPage(requirePageNumber(1, 1));

            const postLoadStaleError = createStaleRevisionError({
                documentRef: path,
                expectedRevision: initialRevision,
                actualRevision: nextRevision,
            });
            if (channel === 'viewer-data') {
                rustDocuments.advanceRevision(path, nextRevision);
                await expect(page.getTextContent()).rejects.toSatisfy(isStaleRevisionError);
            } else if (channel === 'page-image') {
                await expect(page.getStampImage({ num: 9, gen: 0 }, new AbortController().signal)).rejects.toSatisfy(isStaleRevisionError);
            } else {
                blobHandle!.triggerRangeReadFailure(postLoadStaleError);
            }

            await vi.waitFor(() => {
                expect(documentState.pdfDocument.value).toBeNull();
                expect(documentState.loadState.value.status).toBe('failed');
            });

            if (channel === 'blob-reader') {
                expect(documentState.loadError.value).toBe(postLoadStaleError);
                await vi.waitFor(() => expect(blobHandle!.destroySpy).toHaveBeenCalledOnce());
            } else {
                expect(isStaleRevisionError(documentState.loadError.value)).toBe(true);
            }
            expect(documentState.acceptedSource.value).toBeNull();
            expect(documentState.isLoading.value).toBe(false);
            expect(documentState.numPages.value).toBe(0);
            expect(acceptedDocument.destroyed).toBe(true);
            await documentState.dispose();
        },
    );

    it('keeps the accepted source bound to load B when stale load A resolves afterward', async () => {
        const staleLoad = browserPdfLoader.enqueueDeferredOpen({
            ignoreAbort: true,
            page: () => ({ width: 100, height: 200 }),
        });
        const currentLoad = browserPdfLoader.enqueueOpen({
            page: () => ({ width: 300, height: 400 }),
        });

        const documentState = createPdfDocumentSession();
        const sourceA = new Blob([Uint8Array.of(1)]);
        const sourceB = new Blob([Uint8Array.of(2)]);
        const loadA = documentState.loadPdf(sourceA);
        await vi.waitFor(() => {
            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        });

        const loadedB = await documentState.loadPdf(sourceB);
        expect(currentLoad.document).not.toBeNull();
        expect(loadedB).toEqual(expect.objectContaining({ document: currentLoad.document }));
        expect(documentState.pdfDocument.value).toBe(currentLoad.document);
        expect(documentState.acceptedSource.value).toBe(sourceB);

        staleLoad.settle();
        await expect(loadA).resolves.toBeNull();

        expect(documentState.pdfDocument.value).toBe(currentLoad.document);
        expect(documentState.acceptedSource.value).toBe(sourceB);
        expect(staleLoad.destroySpy).toHaveBeenCalledOnce();
        await documentState.dispose();
    });

    it('reclaims nothing of an inactive document while a save runs', async () => {
        const pageCleanup = vi.fn();
        const documentCleanup = vi.fn();
        browserPdfLoader.enqueueOpen({
            onPageCleanup: (_pageNumber, originalCleanup) => {
                pageCleanup();
                originalCleanup();
            },
            onDocumentCleanup: async (originalCleanup) => {
                documentCleanup();
                await originalCleanup();
            },
        });
        const active = ref(true);
        const isAnySaving = ref(false);
        const documentState = createPdfDocumentSession({ isAnySaving });
        const invalidation = vi.fn(async () => undefined);
        documentState
            .attachView({ isActive: computed(() => active.value) })
            .subscribe((transition) => (transition.phase === 'invalidated' ? invalidation() : undefined));
        // Lets the deactivation finish its queued cleanup step. The same
        // flush must reclaim once the save is over, below, so it is long enough.
        const settleDeactivation = async (deactivations: number) => {
            active.value = false;
            await nextTick();
            await vi.waitFor(() => expect(invalidation).toHaveBeenCalledTimes(deactivations));
            for (let turn = 0; turn < 20; turn += 1) {
                await Promise.resolve();
            }
        };

        await documentState.loadPdf(new Blob([Uint8Array.of(1)]));
        await documentState.getPage(requirePageNumber(1, 1));
        isAnySaving.value = true;
        await settleDeactivation(1);

        expect(pageCleanup).not.toHaveBeenCalled();
        expect(documentCleanup).not.toHaveBeenCalled();

        isAnySaving.value = false;
        active.value = true;
        await nextTick();
        await documentState.getPage(requirePageNumber(1, 1));
        await settleDeactivation(2);

        expect(pageCleanup).toHaveBeenCalled();
        expect(documentCleanup).toHaveBeenCalledOnce();
        await documentState.dispose();
    });

    it('finishes accepted document teardown before submitting the next document load', async () => {
        const firstPath = requireDocumentRef('/tmp/first.pdf');
        const secondPath = requireDocumentRef('/tmp/second.pdf');
        rustDocuments.setDocument(firstPath, { pageCount: 1 });
        rustDocuments.setDocument(secondPath, { pageCount: 1 });

        const documentState = createPdfDocumentSession();
        const firstLoaded = await documentState.loadPdf({
            kind: 'path',
            path: firstPath,
            size: 2048,
        });
        expect(firstLoaded).not.toBeNull();

        const firstDestroy = Promise.withResolvers<undefined>();
        const originalDestroy = firstLoaded!.document.loadingTask.destroy.bind(firstLoaded!.document.loadingTask);
        const firstDocumentDestroy = vi.spyOn(firstLoaded!.document.loadingTask, 'destroy').mockImplementation(async () => {
            await firstDestroy.promise;
            await originalDestroy();
        });

        documentState.cleanup();
        await vi.waitFor(() => {
            expect(firstDocumentDestroy).toHaveBeenCalledOnce();
        });

        rustDocuments.getDocumentRevision.mockClear();
        rustDocuments.getPdfViewerData.mockClear();
        const secondLoad = documentState.loadPdf({
            kind: 'path',
            path: secondPath,
            size: 2048,
        });
        await Promise.resolve();
        await Promise.resolve();

        expect(rustDocuments.getDocumentRevision).not.toHaveBeenCalled();
        expect(rustDocuments.getPdfViewerData).not.toHaveBeenCalled();

        firstDestroy.resolve(undefined);

        await expect(secondLoad).resolves.not.toBeNull();
        expect(rustDocuments.getDocumentRevision).toHaveBeenCalledWith(secondPath);
        expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(secondPath, expect.objectContaining({ query: { kind: 'document' } }));
        await documentState.dispose();
    });

    it('settles invalidation cancellation and its page lease before destroying the document', async () => {
        const events: string[] = [];
        const render = Promise.withResolvers<undefined>();
        const opened = browserPdfLoader.enqueueOpen({
            onPageCleanup: (_pageNumber, originalCleanup) => {
                events.push('page-cleanup');
                originalCleanup();
            },
            onDestroy: async (originalDestroy) => {
                events.push('document-destroy');
                await originalDestroy();
            },
        });
        const source = shallowRef<Blob | null>(new Blob([Uint8Array.of(1)]));
        const documentState = createPdfDocumentSession({ src: computed(() => source.value) });
        const view = documentState.attachView();
        await documentState.loadPdf(source.value!);
        const scheduler = documentState.rasterScheduler!;
        const demand = {
            consumerGeneration: 1,
            documentFence: scheduler.documentFence,
            estimatedPixels: 100,
            lane: 'viewport-visible',
            ordinal: 1,
            pageNumber: requirePageNumber(1),
            renderKey: 'initial',
            retention: 'render-cache',
        } as const;
        const cancel = vi.fn(() => {
            events.push('render-cancel');
        });
        const renderTask: IPdfRenderTask = {
            cancel,
            onContinue: vi.fn(),
            promise: render.promise,
        };
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [demand],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'viewport',
                prepare: async () => ({}),
                start: () => renderTask,
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(scheduler.snapshot().inFlightPages).toHaveLength(1));
        view.subscribe(async (transition) => {
            if (transition.phase !== 'invalidated') {
                return;
            }
            await scheduler.cancelSource('viewport');
            events.push('invalidation-settled');
        });

        source.value = null;
        documentState.admit(createPdfSourceJob('clear', { src: source }));
        await vi.waitFor(() => expect(cancel).toHaveBeenCalledOnce());

        expect(opened.destroySpy).not.toHaveBeenCalled();
        expect(opened.pageCleanupSpies.get(1)).not.toHaveBeenCalled();

        render.resolve(undefined);
        await vi.waitFor(() => expect(opened.destroySpy).toHaveBeenCalledOnce());

        expect(events).toEqual(['render-cancel', 'invalidation-settled', 'page-cleanup', 'document-destroy']);
        await documentState.dispose();
    });

    it('does not destroy the document while cancelled page preparation is still running', async () => {
        const events: string[] = [];
        const textReady = Promise.withResolvers<undefined>();
        const prepareStarted = vi.fn();
        const startCalled = vi.fn();
        const opened = browserPdfLoader.enqueueOpen({
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'text') {
                    await textReady.promise;
                }
                return defaultResolve();
            },
            onPageCleanup: (_pageNumber, originalCleanup) => {
                events.push('page-cleanup');
                originalCleanup();
            },
            onDestroy: async (originalDestroy) => {
                events.push('document-destroy');
                await originalDestroy();
            },
        });
        const source = new Blob([Uint8Array.of(1)]);
        const documentState = createPdfDocumentSession({ src: computed(() => source) });
        await documentState.loadPdf(source);
        const scheduler = documentState.rasterScheduler!;
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [
                {
                    consumerGeneration: 1,
                    documentFence: scheduler.documentFence,
                    estimatedPixels: 100,
                    lane: 'viewport-visible',
                    ordinal: 1,
                    pageNumber: requirePageNumber(1),
                    renderKey: 'preparing',
                    retention: 'render-cache',
                } as const,
            ],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'viewport',
                prepare: async (_demand, leasedPage, signal, captureSettlement) =>
                    runCoordinatedPdfPageOperation({
                        owner: 'viewport',
                        pageNumber: requirePageNumber(leasedPage.pageNumber),
                        pdfPage: leasedPage,
                        priority: 100,
                        signal,
                        captureSettlement,
                        operation: async () => {
                            prepareStarted();
                            events.push('preparation-start');
                            const result = await leasedPage.getTextContent();
                            events.push('preparation-settled');
                            return result;
                        },
                    }).then(
                        () => (signal.aborted ? null : {}),
                        () => null,
                    ),
                start: () => {
                    startCalled();
                    throw new Error('Cancelled preparation must not start a render');
                },
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(prepareStarted).toHaveBeenCalledOnce());

        documentState.cleanup();
        expect(scheduler.snapshot().accepting).toBe(false);

        expect(opened.destroySpy).not.toHaveBeenCalled();
        expect(opened.pageCleanupSpies.get(1)).not.toHaveBeenCalled();
        expect(startCalled).not.toHaveBeenCalled();

        textReady.resolve(undefined);
        await vi.waitFor(() => expect(opened.destroySpy).toHaveBeenCalledOnce());

        expect(startCalled).not.toHaveBeenCalled();
        expect(events).toEqual(['preparation-start', 'preparation-settled', 'page-cleanup', 'document-destroy']);
        await documentState.dispose();
    });

    it('defers cache cleanup for active page leases until release', async () => {
        const path = requireDocumentRef('/tmp/deferred-lease-cleanup.pdf');
        rustDocuments.setDocument(path, {
            pageCount: 2,
            page: () => ({ width: 200, height: 400 }),
        });

        const active = ref(true);
        const documentState = createPdfDocumentSession();
        documentState.attachView({ isActive: computed(() => active.value) });
        await documentState.loadPdf({
            kind: 'path',
            path,
            size: 2048,
        });
        const page1 = await documentState.getPage(requirePageNumber(1, 2));
        const page2 = await documentState.getPage(requirePageNumber(2, 2));
        const page1Cleanup = vi.spyOn(page1, 'cleanup');
        const page2Cleanup = vi.spyOn(page2, 'cleanup');
        rustDocuments.getPdfViewerData.mockClear();

        const pageLease = await documentState.leasePage(requirePageNumber(1, 2));
        // No view shows the document any more, so its page cache is reclaimed.
        active.value = false;
        await vi.waitFor(() => expect(page2Cleanup).toHaveBeenCalledOnce());

        expect(page1Cleanup).not.toHaveBeenCalled();

        pageLease.release();

        expect(page1Cleanup).toHaveBeenCalledTimes(1);

        const reloadedPage1 = await documentState.getPage(requirePageNumber(1, 2));

        expect(rustDocuments.countQueries('page')).toBe(1);
        expect(reloadedPage1).not.toBe(page1);
        await documentState.dispose();
    });

    it('switches low-tier fallback opens above the low-tier cutoff directly to explicit sparse layout and hydrates on demand', async () => {
        const pageCount = PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT + 372;
        const path = requireDocumentRef('/tmp/low-tier-fallback-500.pdf');
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        rustDocuments.setDocument(path, {
            pageCount,
            page: (pageNumber) =>
                pageNumber === 250
                    ? { width: 842, height: 595, rotation: 90, userUnit: 2 }
                    : { width: 612, height: 792, rotation: 0, userUnit: 1 },
        });

        const documentState = createPdfDocumentSession();
        try {
            const result = await documentState.loadPdf({
                kind: 'path',
                path,
                size: 4096,
            });

            expect(result).not.toBeNull();
            expect(pageCount).toBeLessThan(PDF_PAGE_METRICS_DENSE_LIMIT);
            expect(documentState.numPages.value).toBe(pageCount);
            expect(rustDocuments.countQueries('page')).toBe(1);
            expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(
                path,
                expect.objectContaining({ query: { kind: 'page', pageNumber: 1 } }),
            );
            expect(isExplicitSparsePageMetrics(documentState.pageMetrics.value)).toBe(true);

            const normalized = normalizePageMetrics({
                pageMetrics: documentState.pageMetrics.value,
                totalPages: pageCount,
                fallbackWidth: documentState.basePageWidth.value,
                fallbackHeight: documentState.basePageHeight.value,
            });
            const layout = buildPageLayoutMetrics({
                pageMetrics: normalized,
                pageMetricsVersion: documentState.pageMetricsVersion.value,
                totalPages: pageCount,
                viewMode: 'facing',
                scale: 1,
                gap: 16,
                paddingTop: 16,
            });
            expect(layout?.base.isSparse).toBe(true);

            await expect(documentState.ensurePageMetricsInRange(249, 250)).resolves.toBe(true);
            expect(rustDocuments.countQueries('page')).toBe(3);
            expect(documentState.pageMetrics.value[249]).toEqual({
                width: 842,
                height: 595,
                rotation: 90,
                userUnit: 2,
            });
            expect(documentState.basePageWidth.value).toBe(842);
        } finally {
            documentState.cleanup();
            profileSpy.mockRestore();
        }
    });

    it('bounds low-tier fallback scan concurrency to at most 4 while keeping high-tier eager fallback untouched', async () => {
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const highProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'high',
            hardwareConcurrency: 12,
            totalMemoryBytes: 32 * 1024 ** 3,
        });

        async function measureConcurrencyAndScan(
            pageCount: number,
            profile: ReturnType<typeof performanceProfileModule.resolvePerformanceProfile>,
        ) {
            const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(profile);
            const path = requireDocumentRef(`/tmp/fallback-${profile.tier}-${pageCount}.pdf`);
            let inFlight = 0;
            let peakInFlight = 0;
            let pageQueries = 0;
            rustDocuments.setDocument(path, {
                pageCount,
                page: () => ({ width: 612, height: 792, rotation: 0, userUnit: 1 }),
                onQuery: async (query, { defaultResolve }) => {
                    if (query.kind === 'page') {
                        pageQueries += 1;
                        inFlight += 1;
                        peakInFlight = Math.max(peakInFlight, inFlight);
                        await Promise.resolve();
                        inFlight -= 1;
                    }
                    return defaultResolve();
                },
            });
            const session = createPdfDocumentSession();
            try {
                await session.loadPdf({
                    kind: 'path',
                    path,
                    size: 2048,
                });
                return {
                    peakInFlight,
                    getPageCalls: pageQueries,
                    isSparse: isExplicitSparsePageMetrics(session.pageMetrics.value),
                };
            } finally {
                session.cleanup();
                profileSpy.mockRestore();
            }
        }

        const lowSmall = await measureConcurrencyAndScan(24, lowProfile);
        expect(lowSmall.getPageCalls).toBe(24);
        expect(lowSmall.peakInFlight).toBeGreaterThanOrEqual(2);
        expect(lowSmall.peakInFlight).toBeLessThanOrEqual(4);
        expect(lowSmall.isSparse).toBe(false);

        const highLarge = await measureConcurrencyAndScan(PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT + 32, highProfile);
        expect(highLarge.getPageCalls).toBe(PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT + 32);
        expect(highLarge.peakInFlight).toBeGreaterThan(4);
        expect(highLarge.isSparse).toBe(false);
    });

    it('preserves revision-verified Blob bulk native geometry eligibility up to PDF_PAGE_METRICS_DENSE_LIMIT on low-tier hosts', async () => {
        const pageCount = 1_500;
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        const path = requireDocumentRef('/tmp/blob-bulk-low-tier.pdf');
        const revision = requireDocumentRevisionToken('rev-blob-1500');
        const getPdfNativePageSizes = vi.fn(async () => ({
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount,
            pages: Array.from({ length: pageCount }, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0 as const,
                userUnit: 1,
            })),
        }));
        electronApi.documentFiles.getPdfNativePageSizes = getPdfNativePageSizes;
        const reader = browserPdfLoader.enqueueOpen({
            pageCount,
            page: () => ({ width: 612, height: 792, rotation: 0, userUnit: 1 }),
        });

        const session = createPdfDocumentSession({
            workingCopyPath: ref(path),
            documentRevisionToken: ref(revision),
        });
        try {
            const loaded = await session.loadPdf(new Blob(['%PDF-1.7']));
            expect(loaded).not.toBeNull();
            expect(getPdfNativePageSizes).toHaveBeenCalledOnce();
            expect(session.pageMetrics.value).toHaveLength(pageCount);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(false);
            // Page 1 verification only; no fallback scan.
            expect(reader.getPageSpy).toHaveBeenCalledExactlyOnceWith(1);
        } finally {
            session.cleanup();
            profileSpy.mockRestore();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('keeps sparse mode across numPages publish, page rotation, snapshot isolation, Fit Width spreads, and transient sampling', async () => {
        const { normalizePageMetrics, resolvePdfFitWidthRowWidths } = await import('@app/modules/document-viewer/public');
        const pageCount = 500;
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        browserPdfLoader.enqueueOpen({
            pageCount,
            page: (pageNumber) => ({
                width: pageNumber === 250 ? 1000 : 612,
                height: 792,
                rotation: 0,
                userUnit: 1,
            }),
        });

        const session = createPdfDocumentSession();
        let sparseWhenNumPagesPublished: boolean | null = null;
        const stopWatch = watch(
            session.numPages,
            (nextCount) => {
                if (nextCount === pageCount && sparseWhenNumPagesPublished === null) {
                    sparseWhenNumPagesPublished = isExplicitSparsePageMetrics(session.pageMetrics.value);
                }
            },
            { flush: 'sync' },
        );
        try {
            await session.loadPdf(new Blob(['%PDF-1.7']));
            // Fix 4: sparse mode is active synchronously before numPages triggers layout watchers.
            expect(sparseWhenNumPagesPublished).toBe(true);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(true);

            // Fix 1: Fit Width row-width scan includes interior two-page rows in even-length facing-first-single spreads.
            const snapshotBefore = normalizePageMetrics({
                pageMetrics: session.pageMetrics.value,
                totalPages: pageCount,
                fallbackWidth: 612,
                fallbackHeight: 792,
                viewRotation: 0,
            });
            const widthRows = resolvePdfFitWidthRowWidths({
                metrics: snapshotBefore,
                viewMode: 'facing-first-single',
                totalPages: pageCount,
            });
            expect(widthRows.get(1)).toBe(612);
            expect(widthRows.get(2)).toBe(612 * 2);

            // Fix 3: hydrating a later page does NOT mutate an earlier sparse snapshot's indexed reads.
            await session.ensurePageMetricsInRange(250, 250, { retention: 'transient-background' });
            expect(snapshotBefore[249]?.width).toBe(612);
            const snapshotAfter = normalizePageMetrics({
                pageMetrics: session.pageMetrics.value,
                totalPages: pageCount,
                fallbackWidth: 612,
                fallbackHeight: 792,
                viewRotation: 0,
            });
            expect(snapshotAfter[249]?.width).toBe(1000);

            // Fix 2: rotation preview and rollback preserve the explicit sparse marker.
            expect(session.beginPageMutationRotationPreview([1], 90)).toBe(true);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(true);
            expect(session.cancelPageMutationRotationPreview()).toBe(true);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(true);
        } finally {
            stopWatch();
            session.cleanup();
            profileSpy.mockRestore();
        }
    });
});
