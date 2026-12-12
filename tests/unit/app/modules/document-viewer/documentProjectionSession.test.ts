import { readFileSync } from 'node:fs';
// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import type { IPagePreviewSource } from '@app/modules/document-viewer/pagePreviewSource';
import { createDjvuPagePreviewSourceFromPath } from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createDjvuPageSource } from '@app/modules/document-viewer/source/createDjvuPageSource';
import { createDocumentProjectionSession, ensurePdfProjection } from '@app/modules/document-viewer/session/documentProjectionSession';
import { createWorkspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';

const djvuRouteMocks = vi.hoisted(() => ({ createBrowserDjvuWorker: vi.fn() }));

vi.mock(import('@app/platform/browser-api/browserDjvuWorkerClient'), async (importOriginal) => ({
    ...(await importOriginal()),
    createBrowserDjvuWorker: djvuRouteMocks.createBrowserDjvuWorker,
}));

describe('document page sources', () => {
    it('normalizes DjVu pixel geometry to points using each page DPI', async () => {
        const previewSource = {
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 1_200,
                    height: 1_800,
                    dpi: 300,
                },
                {
                    width: 600,
                    height: 900,
                    dpi: 150,
                },
            ]),
            renderPageObjectUrl: vi.fn(),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;
        const source = await createDjvuPageSource(
            requireDocumentRef('/book.djvu'),
            previewSource,
            createWorkspaceSurfaceBudgetController(),
        );

        expect(await source.getPageMetrics(1)).toEqual({
            widthPoints: 288,
            heightPoints: 432,
            rotation: 0,
        });
        expect(await source.getPageMetrics(2)).toEqual({
            widthPoints: 288,
            heightPoints: 432,
            rotation: 0,
        });
        source.dispose();
    });

    it('keeps small DjVu documents native above the browser page limit', async () => {
        let pageCount = 10_000;
        const nativeGetInfo = vi.fn(async () => ({
            pageCount,
            sourceDpi: 300,
            hasBookmarks: false,
            hasText: false,
            metadata: {},
        }));
        const nativeGetPageSourceInfo = vi.fn(async (_path: string, pageNumber: number) => ({
            pageCount,
            pageNumber: requirePageNumber(pageNumber),
            pageSize: {
                width: 600,
                height: 800,
                dpi: 300,
            },
        }));
        const nativeGetPageSizes = vi.fn(async () => []);
        // A small bundled file: the routing reads the native page count, and
        // the DjVu.js route then reads this file's own 501-page table.
        const sourceBytes = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/browser-boundary-501-pages.djvu'));
        const browserGetComponentDirectory = vi.fn(async () => ({
            names: Array.from({ length: 501 }, (_, index) => `page-${index}.djvu`),
            flags: Array.from({ length: 501 }, () => 1),
        }));
        const worker = {
            open: vi.fn(async () => undefined),
            getComponentDirectory: browserGetComponentDirectory,
            getDocInfo: vi.fn(),
            getPageInfo: vi.fn(),
            getOutline: vi.fn(async () => []),
            getMetadata: vi.fn(async () => ({})),
            hasText: vi.fn(async () => false),
            getPageText: vi.fn(),
            renderPageRgba: vi.fn(),
            renderPagePpm: vi.fn(),
            renderPageCompactLayer: vi.fn(),
            terminate: vi.fn(),
        };
        djvuRouteMocks.createBrowserDjvuWorker.mockReturnValue(worker);
        const electronApi = createElectronPlatformApiFixture({
            documentFiles: {
                readFile: vi.fn(async () => sourceBytes),
                readFileRange: vi.fn(async (_path: string, offset: number, length: number) => sourceBytes.slice(offset, offset + length)),
                statFile: vi.fn(async () => ({ size: sourceBytes.byteLength })),
            },
            djvu: {
                getInfo: nativeGetInfo,
                getPageSourceInfo: nativeGetPageSourceInfo,
                getPageSizes: nativeGetPageSizes,
            },
        });
        vi.stubGlobal('window', { electronAPI: electronApi });

        try {
            const browserPreview = await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/small-many-pages.djvu'));
            await expect(browserPreview.getPageSizes()).resolves.toHaveLength(501);
            expect(nativeGetInfo).toHaveBeenCalledOnce();
            expect(browserGetComponentDirectory).toHaveBeenCalledOnce();
            browserPreview.terminate();

            pageCount = 10_001;
            const nativePreview = await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/small-many-pages.djvu'));
            const source = await createDjvuPageSource(
                requireDocumentRef('/tmp/small-many-pages.djvu'),
                nativePreview,
                createWorkspaceSurfaceBudgetController(),
            );

            expect(source.pageCount).toBe(10_001);
            expect(nativeGetInfo).toHaveBeenCalledTimes(2);
            expect(nativeGetPageSourceInfo).toHaveBeenCalledWith('/tmp/small-many-pages.djvu', 1);
            expect(nativeGetPageSizes).not.toHaveBeenCalled();
            expect(djvuRouteMocks.createBrowserDjvuWorker).toHaveBeenCalledOnce();
            source.dispose();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('does not start a full-resolution browser DjVu decode without a transient reservation', async () => {
        const previewSource = {
            fullResolutionDecodeBeforeScale: true,
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 1_200,
                    height: 1_800,
                    dpi: 300,
                },
            ]),
            renderPageObjectUrl: vi.fn().mockResolvedValue({
                objectUrl: 'blob:oversized-page',
                renderedPx: 200,
            }),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;
        const source = await createDjvuPageSource(
            requireDocumentRef('/book.djvu'),
            previewSource,
            createWorkspaceSurfaceBudgetController(100),
        );

        await expect(
            source.renderPage({
                pageNumber: 1,
                widthPx: 200,
                priority: 'prefetch',
                signal: new AbortController().signal,
            }),
        ).rejects.toThrow('DjVu preview exceeds the available raster surface budget');
        expect(previewSource.renderPageObjectUrl).not.toHaveBeenCalled();
        expect(previewSource.revokeObjectURL).not.toHaveBeenCalled();
        source.dispose();
    });

    it('revokes a decoded DjVu surface when its retained reservation is refused', async () => {
        const previewSource = {
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 1_200,
                    height: 1_800,
                    dpi: 300,
                },
            ]),
            renderPageObjectUrl: vi.fn().mockResolvedValue({
                objectUrl: 'blob:retained-budget-refused',
                renderedPx: 200,
            }),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;
        const transientRelease = vi.fn();
        const tryReserve = vi.fn().mockReturnValueOnce({ release: transientRelease }).mockReturnValueOnce(null);
        const source = await createDjvuPageSource(requireDocumentRef('/book.djvu'), previewSource, {
            reserve: vi.fn(),
            tryReserve,
            releaseScope: vi.fn(),
        });

        await expect(
            source.renderPage({
                pageNumber: 1,
                widthPx: 200,
                priority: 'prefetch',
                signal: new AbortController().signal,
            }),
        ).rejects.toThrow('DjVu preview exceeds the available raster surface budget');
        expect(transientRelease).toHaveBeenCalledOnce();
        expect(previewSource.renderPageObjectUrl).toHaveBeenCalledOnce();
        expect(previewSource.revokeObjectURL).toHaveBeenCalledWith('blob:retained-budget-refused');
        source.dispose();
    });

    it('cancels the native preview when its page render leaves the mount window', async () => {
        let rejectRender!: (error: Error) => void;
        const previewSource = {
            cancelPagePreview: vi.fn(() => rejectRender(new Error('canceled'))),
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 1_200,
                    height: 1_800,
                    dpi: 300,
                },
            ]),
            renderPageObjectUrl: vi.fn(
                () =>
                    new Promise<never>((_resolve, reject) => {
                        rejectRender = reject;
                    }),
            ),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;
        const source = await createDjvuPageSource(
            requireDocumentRef('/book.djvu'),
            previewSource,
            createWorkspaceSurfaceBudgetController(),
        );
        const controller = new AbortController();
        const render = source.renderPage({
            pageNumber: 1,
            widthPx: 200,
            priority: 'nearby',
            signal: controller.signal,
        });

        await vi.waitFor(() => expect(previewSource.renderPageObjectUrl).toHaveBeenCalledOnce());
        controller.abort();

        await expect(render).rejects.toThrow('canceled');
        expect(previewSource.cancelPagePreview).toHaveBeenCalledWith(1, expect.stringMatching(/^djvu-page-source:\d+:1:1$/u));
        source.dispose();
    });

    it('holds the transient DjVu reservation across abort until canceled native work settles', async () => {
        let resolveRender!: (value: { objectUrl: string; renderedPx: number }) => void;
        const previewSource = {
            cancelPagePreview: vi.fn(),
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 1_200,
                    height: 1_800,
                    dpi: 300,
                },
            ]),
            renderPageObjectUrl: vi.fn(
                () =>
                    new Promise<{
                        objectUrl: string;
                        renderedPx: number;
                    }>((resolve) => {
                        resolveRender = resolve;
                    }),
            ),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;
        const budget = createWorkspaceSurfaceBudgetController();
        const source = await createDjvuPageSource(requireDocumentRef('/book.djvu'), previewSource, budget);
        const controller = new AbortController();
        const render = source.renderPage({
            pageNumber: 1,
            widthPx: 200,
            priority: 'visible',
            signal: controller.signal,
        });

        await vi.waitFor(() => expect(previewSource.renderPageObjectUrl).toHaveBeenCalledOnce());
        const reservedDuringDecode = budget.getSnapshot().reservedBytesByCategory['djvu-preview'];
        expect(reservedDuringDecode).toBeGreaterThan(0);

        controller.abort();

        expect(previewSource.cancelPagePreview).toHaveBeenCalledWith(1, expect.stringMatching(/^djvu-page-source:\d+:1:1$/u));
        // Transient reservation MUST stay charged while the canceled decode is still in flight.
        expect(budget.getSnapshot().reservedBytesByCategory['djvu-preview']).toBe(reservedDuringDecode);

        resolveRender({
            objectUrl: 'blob:late-canceled-page',
            renderedPx: 200,
        });
        await expect(render).rejects.toThrow();
        expect(budget.getSnapshot().reservedBytesByCategory['djvu-preview']).toBe(0);
        expect(previewSource.revokeObjectURL).toHaveBeenCalledWith('blob:late-canceled-page');
        source.dispose();
    });

    it('keeps a shared browser DjVu worker alive when one pane disposes, skips RGBA copy on abort, and holds transient budget until settlement', async () => {
        const { browserDocumentStore } = await import('@app/platform/browserDocumentStore');
        const sourceBytes = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/photo-art.djvu'));
        const docRef = requireDocumentRef('browser://documents/shared-djvu-panes/photo-art.djvu');
        const statSpy = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: sourceBytes.byteLength,
            modifiedAt: 1234,
        });
        const readRangeSpy = vi
            .spyOn(browserDocumentStore, 'readRange')
            .mockImplementation(async (_ref, offset, length) => sourceBytes.slice(offset, offset + length));

        const pane1Decode = Promise.withResolvers<{ width: number; height: number; bytes: Uint8Array }>();
        let renderCalls = 0;
        const sharedWorker = {
            open: vi.fn(async () => undefined),
            getComponentDirectory: vi.fn(async () => null),
            getDocInfo: vi.fn(),
            getPageInfo: vi.fn(),
            getPageLayerSummary: vi.fn(),
            getOutline: vi.fn(async () => []),
            getMetadata: vi.fn(async () => ({})),
            pageHasText: vi.fn(async () => false),
            getPageText: vi.fn(),
            renderMaskPbm: vi.fn(),
            renderBackgroundRgb: vi.fn(),
            renderPagePpm: vi.fn(),
            getPageNumberByUrl: vi.fn(),
            clearCache: vi.fn(),
            renderPage: vi.fn(async () => {
                renderCalls += 1;
                if (renderCalls === 1) {
                    return pane1Decode.promise;
                }
                return {
                    width: 4,
                    height: 4,
                    bytes: new Uint8Array(4 * 4 * 4),
                };
            }),
            terminate: vi.fn(),
        };
        djvuRouteMocks.createBrowserDjvuWorker.mockReset();
        djvuRouteMocks.createBrowserDjvuWorker.mockReturnValue(sharedWorker);

        const imageDataConstructs = vi.fn();
        class SpyImageData {
            public data: Uint8ClampedArray;
            public width: number;
            public height: number;

            public constructor(data: Uint8ClampedArray, width: number, height: number) {
                this.data = data;
                this.width = width;
                this.height = height;
                imageDataConstructs(width, height);
            }
        }
        vi.stubGlobal('ImageData', SpyImageData);
        vi.stubGlobal(
            'OffscreenCanvas',
            class {
                public width: number;
                public height: number;

                public constructor(width: number, height: number) {
                    this.width = width;
                    this.height = height;
                }
                public getContext() {
                    return { putImageData: vi.fn() };
                }
                public convertToBlob() {
                    return Promise.resolve(new Blob([new Uint8Array([137, 80, 78, 71])], { type: 'image/png' }));
                }
            },
        );
        const createObjectUrlSpy = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:pane-2-ok');
        const revokeObjectUrlSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

        let source1: Awaited<ReturnType<typeof createDjvuPageSource>> | undefined;
        let source2: Awaited<ReturnType<typeof createDjvuPageSource>> | undefined;
        let pane1Render: ReturnType<Awaited<ReturnType<typeof createDjvuPageSource>>['renderPage']> | undefined;
        try {
            const preview1 = await createDjvuPagePreviewSourceFromPath(docRef);
            const preview2 = await createDjvuPagePreviewSourceFromPath(docRef);
            const budget = createWorkspaceSurfaceBudgetController();
            source1 = await createDjvuPageSource(docRef, preview1, budget);
            source2 = await createDjvuPageSource(docRef, preview2, budget);

            pane1Render = source1.renderPage({
                pageNumber: 1,
                widthPx: 200,
                priority: 'visible',
                signal: new AbortController().signal,
            });
            await vi.waitFor(() => expect(sharedWorker.renderPage).toHaveBeenCalledOnce());
            const reservedDuringPane1 = budget.getSnapshot().reservedBytesByCategory['djvu-preview'];
            expect(reservedDuringPane1).toBeGreaterThan(0);

            // Disposing pane 1 while pane 2 shares the worker must NOT kill the worker or drop transient bytes early.
            source1.dispose();
            expect(sharedWorker.terminate).not.toHaveBeenCalled();
            expect(budget.getSnapshot().reservedBytesByCategory['djvu-preview']).toBe(reservedDuringPane1);

            // When pane 1's decode returns from the shared worker, abort signal must stop before ImageData RGBA copy.
            pane1Decode.resolve({
                width: 200,
                height: 150,
                bytes: new Uint8Array(200 * 150 * 4),
            });
            await expect(pane1Render).rejects.toThrow();
            expect(imageDataConstructs).not.toHaveBeenCalled();
            expect(budget.getSnapshot().reservedBytesByCategory['djvu-preview']).toBe(0);

            // Pane 2 still renders cleanly on the same shared worker.
            const pane2Lease = await source2.renderPage({
                pageNumber: 1,
                widthPx: 4,
                priority: 'visible',
                signal: new AbortController().signal,
            });
            expect(pane2Lease.surface).toBe('blob:pane-2-ok');
            expect(imageDataConstructs).toHaveBeenCalledOnce();
            pane2Lease.release();
            source2.dispose();
            await vi.waitFor(() => expect(sharedWorker.terminate).toHaveBeenCalledOnce());
        } finally {
            pane1Decode.resolve({
                width: 4,
                height: 4,
                bytes: new Uint8Array(4 * 4 * 4),
            });
            await pane1Render?.catch(() => undefined);
            source1?.dispose();
            source2?.dispose();
            statSpy.mockRestore();
            readRangeSpy.mockRestore();
            createObjectUrlSpy.mockRestore();
            revokeObjectUrlSpy.mockRestore();
            vi.unstubAllGlobals();
        }
    });

    it('notifies a mounted DjVu surface when later memory pressure invalidates it', async () => {
        const previewSource = {
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 1_200,
                    height: 1_800,
                    dpi: 300,
                },
            ]),
            renderPageObjectUrl: vi.fn().mockResolvedValue({
                objectUrl: 'blob:pressure-page',
                renderedPx: 200,
                renderedHeightPx: 300,
                encodedBytes: 10_000,
            }),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;
        const budget = createWorkspaceSurfaceBudgetController(480_000);
        const source = await createDjvuPageSource(requireDocumentRef('/book.djvu'), previewSource, budget);
        const surface = await source.renderPage({
            pageNumber: 1,
            widthPx: 200,
            priority: 'nearby',
            signal: new AbortController().signal,
        });
        const onInvalidated = vi.fn();
        surface.onInvalidated?.(onInvalidated);

        budget.setPressureLevel('critical');

        expect(onInvalidated).toHaveBeenCalledOnce();
        expect(previewSource.revokeObjectURL).toHaveBeenCalledWith('blob:pressure-page');
        source.dispose();
    });

    it('bounds overlapping visible DjVu replacement under budget pressure and falls back to a smaller grant on allocation failure', async () => {
        const requestedWidths: number[] = [];
        let callIndex = 0;
        const previewSource = {
            getPageSizes: vi.fn().mockResolvedValue([
                {
                    width: 2_000,
                    height: 2_000,
                    dpi: 300,
                },
            ]),
            renderPageObjectUrl: vi.fn(async (_pageNumber: number, options?: { targetWidthPx?: number; targetHeightPx?: number }) => {
                callIndex += 1;
                const width = options?.targetWidthPx ?? 2_000;
                const height = options?.targetHeightPx ?? width;
                requestedWidths.push(width);
                if (callIndex === 2) {
                    throw new DOMException('PNG encoding failed', 'EncodingError');
                }
                return {
                    objectUrl: `blob:page-w${width}-${callIndex}`,
                    renderedPx: width,
                    renderedHeightPx: height,
                    encodedBytes: 12_345,
                };
            }),
            revokeObjectURL: vi.fn(),
            terminate: vi.fn(),
        } satisfies IPagePreviewSource;

        // Budget = 4,000,000 bytes (1,000,000 RGBA px).
        const budget = createWorkspaceSurfaceBudgetController(4_000_000);
        const source = await createDjvuPageSource(requireDocumentRef('/book.djvu'), previewSource, budget, {
            previewCaps: {
                maxOutputPixels: 1_000_000,
                maxDimension: 1_000,
            },
        });

        // Effective render width clamps consecutively higher zoom requests to the exact same 1,000 px ceiling.
        expect(source.resolveEffectiveRenderWidthPx?.(1, 1_200)).toBe(1_000);
        expect(source.resolveEffectiveRenderWidthPx?.(1, 2_000)).toBe(1_000);
        expect(source.resolveEffectiveRenderWidthPx?.(1, 4_000)).toBe(1_000);

        // First visible surface (500x500 = 1,000,000 bytes retained) stays live during replacement.
        const firstLease = await source.renderPage({
            pageNumber: 1,
            widthPx: 500,
            priority: 'visible',
            signal: new AbortController().signal,
        });
        expect(firstLease.widthPx).toBe(500);
        expect(firstLease.downgraded).toBeUndefined();
        expect(budget.getSnapshot().reservedBytes).toBe(1_000_000 + 12_345);

        // Replacement requests 1,000 px (4,000,000 bytes * 2 transient = 8,000,000 > available).
        // Overlap budgeting first bounds the grant to fit available headroom,
        // then EncodingError on attempt 1 falls back to a smaller bounded grant
        // marked downgraded=true while keeping firstLease intact and revoking all blob URLs on release/dispose.
        const replacementLease = await source.renderPage({
            pageNumber: 1,
            widthPx: 1_000,
            priority: 'navigation',
            signal: new AbortController().signal,
        });
        expect(requestedWidths).toHaveLength(3);
        expect(requestedWidths[1]!).toBeLessThan(1_000);
        expect(requestedWidths[2]!).toBeLessThan(requestedWidths[1]!);
        expect(replacementLease.widthPx).toBe(requestedWidths[2]);
        expect(replacementLease.downgraded).toBe(true);
        expect(previewSource.revokeObjectURL).not.toHaveBeenCalled();

        firstLease.release();
        expect(previewSource.revokeObjectURL).toHaveBeenCalledWith(firstLease.surface);
        source.dispose();
        expect(previewSource.revokeObjectURL).toHaveBeenCalledWith(replacementLease.surface);
        expect(budget.getSnapshot().reservedBytes).toBe(0);
    });

    it('atomically swaps a session source after a projection is ready', async () => {
        const oldSource = {
            kind: 'djvu' as const,
            documentRef: requireDocumentRef('/book.djvu'),
            pageCount: 1,
            getPageMetrics: vi.fn(),
            renderPage: vi.fn(),
            dispose: vi.fn(),
        };
        const pdfSource = {
            ...oldSource,
            kind: 'pdf' as const,
            documentRef: requireDocumentRef('/book.pdf'),
        };
        const capabilities = {
            annotations: false,
            directImageExport: true,
            outline: false,
            pageEdits: false,
            search: false,
            text: false,
        };
        const session = createDocumentProjectionSession({
            id: 'session',
            originalRef: requireDocumentRef('/book.djvu'),
            source: oldSource,
            capabilities,
        });

        await ensurePdfProjection(
            session,
            {
                build: vi.fn().mockResolvedValue({
                    documentRef: requireDocumentRef('/book.pdf'),
                    source: pdfSource,
                    capabilities: {
                        ...capabilities,
                        pageEdits: true,
                    },
                }),
            },
            'edit',
            new AbortController().signal,
        );

        expect(session.source).toBe(pdfSource);
        expect(session.capabilities.pageEdits).toBe(true);
        expect(session.projection.status).toBe('ready');
        expect(oldSource.dispose).toHaveBeenCalledOnce();
    });
});
