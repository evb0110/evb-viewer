import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createOpaqueTraceSourceId, PDF_RENDER_TRACE_VERSION, type IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createPdfDocumentSourceLoader } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import {
    createPdfPageRasterScheduler,
    type IPdfRasterDemand,
    type IPdfRasterDocumentFence,
    type IPdfRasterRenderTarget,
} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import { createWorkspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import type { IPdfDocument, IPdfPage, IPdfRenderTask } from '@app/types/pdfDocument';
import { cast } from '@tests/helpers/cast';

const mocks = vi.hoisted(() => ({
    documentFiles: {
        getPdfViewerData: vi.fn(),
        getPdfPageImage: vi.fn(),
        getDocumentRevision: vi.fn(),
    },
    loadBlob: vi.fn(),
    onRangeReadFailure: vi.fn(),
    browserLogger: { debug: vi.fn(), warn: vi.fn() },
}));

vi.mock('@app/platform/browser-api/public', () => ({ loadBrowserPdfDocument: mocks.loadBlob }));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: mocks.browserLogger }));
vi.mock('@app/utils/platform', async () => {
    const { createElectronPlatformApiFixture } = await import('@tests/helpers/createElectronPlatformApiFixture');
    const platformApi = createElectronPlatformApiFixture({ documentFiles: mocks.documentFiles });
    return { getPlatformAPI: () => platformApi };
});

interface ITestTraceWindow {
    __pdfRenderTrace?: boolean;
    __pdfRenderTraceBuffer?: IPdfRenderTraceEntry[];
    __getPdfRenderTrace?: () => IPdfRenderTraceEntry[];
}

describe('PDF open-lifecycle trace producers', () => {
    let traceWindow: ITestTraceWindow;

    beforeEach(() => {
        vi.resetAllMocks();
        traceWindow = { __pdfRenderTrace: true, __pdfRenderTraceBuffer: [] };
        vi.stubGlobal('window', traceWindow);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('stays opt-in when window.__pdfRenderTrace is disabled', async () => {
        traceWindow.__pdfRenderTrace = false;
        const revision = requireDocumentRevisionToken('rev-opt-in');
        mocks.documentFiles.getPdfViewerData.mockResolvedValue({
            kind: 'document',
            pageCount: 3,
            hasLabels: false,
            hasDestinations: false,
        });
        const loader = createPdfDocumentSourceLoader({
            getRenderVersion: () => 1,
            onRangeReadFailure: mocks.onRangeReadFailure,
        });

        const doc = await loader.open(
            { kind: 'path', path: requireDocumentRef('/Users/example/private-name.pdf'), size: 600_000_000 },
            1,
            revision,
        );
        expect(doc?.numPages).toBe(3);
        expect(traceWindow.__pdfRenderTraceBuffer).toEqual([]);
    });

    it('emits versioned opaque submit, open, abort, and failure marks from createPdfDocumentSourceLoader without leaking paths', async () => {
        const secretPath = '/Users/example/secret-folder/sensitive-title.pdf';
        const expectedSourceId = createOpaqueTraceSourceId(secretPath);
        const revision = requireDocumentRevisionToken('rev-open-1');
        let renderVersion = 1;

        mocks.documentFiles.getPdfViewerData.mockResolvedValue({
            kind: 'document',
            pageCount: 12,
            hasLabels: false,
            hasDestinations: false,
        });

        const loader = createPdfDocumentSourceLoader({
            getRenderVersion: () => renderVersion,
            onRangeReadFailure: mocks.onRangeReadFailure,
        });

        const accepted = await loader.open({ kind: 'path', path: requireDocumentRef(secretPath), size: 650_000_000 }, 1, revision);
        expect(accepted?.numPages).toBe(12);

        // Superseded open emits pdf-document-engine-open-aborted
        renderVersion = 2;
        const superseded = await loader.open({ kind: 'path', path: requireDocumentRef(secretPath), size: 650_000_000 }, 1, revision);
        expect(superseded).toBeNull();

        // Blob open emits opaque blob sourceId
        const blob = new Blob([new Uint8Array(64)], { type: 'application/pdf' });
        const expectedBlobId = createOpaqueTraceSourceId(blob);
        mocks.loadBlob.mockResolvedValue(
            cast<IPdfDocument>({
                numPages: 2,
                loadingTask: { destroy: vi.fn().mockResolvedValue(undefined) },
            }),
        );
        const blobDoc = await loader.open(blob, 2, null);
        expect(blobDoc?.numPages).toBe(2);

        // Failed open emits pdf-document-engine-open-failed
        mocks.documentFiles.getPdfViewerData.mockRejectedValueOnce(new Error('corrupt xref'));
        await expect(loader.open({ kind: 'path', path: requireDocumentRef(secretPath), size: 650_000_000 }, 2, revision)).rejects.toThrow(
            'corrupt xref',
        );

        const trace = traceWindow.__getPdfRenderTrace?.() ?? [];
        const serialized = JSON.stringify(trace);
        expect(serialized).not.toContain('secret-folder');
        expect(serialized).not.toContain('sensitive-title');

        expect(trace).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    event: 'pdf-document-engine-submit',
                    payload: expect.objectContaining({
                        traceVersion: PDF_RENDER_TRACE_VERSION,
                        version: 1,
                        sourceKind: 'path',
                        sourceId: expectedSourceId,
                        revision,
                        declaredSizeBytes: 650_000_000,
                    }),
                }),
                expect.objectContaining({
                    event: 'pdf-document-engine-open',
                    payload: expect.objectContaining({
                        traceVersion: PDF_RENDER_TRACE_VERSION,
                        version: 1,
                        numPages: 12,
                        sourceKind: 'path',
                        sourceId: expectedSourceId,
                        revision,
                    }),
                }),
                expect.objectContaining({
                    event: 'pdf-document-engine-open-aborted',
                    payload: expect.objectContaining({
                        version: 1,
                        sourceId: expectedSourceId,
                        reason: 'superseded',
                    }),
                }),
                expect.objectContaining({
                    event: 'pdf-document-engine-open',
                    payload: expect.objectContaining({
                        version: 2,
                        numPages: 2,
                        sourceKind: 'blob',
                        sourceId: expectedBlobId,
                    }),
                }),
                expect.objectContaining({
                    event: 'pdf-document-engine-open-failed',
                    payload: expect.objectContaining({
                        version: 2,
                        sourceKind: 'path',
                        sourceId: expectedSourceId,
                        stale: false,
                    }),
                }),
            ]),
        );
    });

    it('emits pdf-raster-job-superseded and pdf-raster-job-committed so a superseded render cannot win', async () => {
        const fence: IPdfRasterDocumentFence = {
            loadToken: 4,
            documentVersion: 1,
            documentRevision: 'rev-raster-1',
        };
        const firstRenderDeferred = Promise.withResolvers<void>();
        const committedKeys: string[] = [];

        const startedKeys: string[] = [];
        const target: IPdfRasterRenderTarget<{ renderKey: string }> = {
            id: 'primary-viewer',
            prepare: async (demand) => ({ renderKey: demand.renderKey }),
            start: (prepared) => {
                startedKeys.push(prepared.renderKey);
                if (prepared.renderKey === '1:1') {
                    return cast<IPdfRenderTask>({
                        cancel: () => firstRenderDeferred.reject(new DOMException('cancelled', 'AbortError')),
                        promise: firstRenderDeferred.promise,
                    });
                }
                return cast<IPdfRenderTask>({
                    cancel: vi.fn(),
                    promise: Promise.resolve(),
                });
            },
            commit: (prepared, _demand, commitRaster) => {
                if (!commitRaster()) {
                    return false;
                }
                committedKeys.push(prepared.renderKey);
                return true;
            },
            discard: vi.fn(),
            release: vi.fn(),
        };

        const scheduler = createPdfPageRasterScheduler({
            documentFence: fence,
            leasePage: async (pageNumber) => ({
                page: cast<IPdfPage>({ pageNumber }),
                release: vi.fn(),
            }),
            maxConcurrency: 1,
            surfaceBudget: createWorkspaceSurfaceBudgetController(1_000_000),
        });

        const makeDemand = (generation: number): IPdfRasterDemand => ({
            consumerGeneration: generation,
            documentFence: fence,
            estimatedPixels: 100,
            lane: 'viewport-visible',
            ordinal: 1,
            pageNumber: requirePageNumber(1),
            renderKey: `${generation}:1`,
            retention: 'render-cache',
        });

        const policy = {
            expand: (demands: IPdfRasterDemand[]) => demands,
            compareWithinLane: () => 0,
        };

        scheduler.setDemand({ sourceId: 'viewport', input: [makeDemand(1)], policy, target });
        await vi.waitFor(() => expect(startedKeys).toEqual(['1:1']));

        // Supersede the in-flight render with a newer generation before it finishes.
        scheduler.setDemand({ sourceId: 'viewport', input: [makeDemand(2)], policy, target });
        await vi.waitFor(() => expect(committedKeys).toEqual(['2:1']));
        await scheduler.dispose();

        expect(committedKeys).toEqual(['2:1']);

        const trace = traceWindow.__getPdfRenderTrace?.() ?? [];
        const superseded = trace.filter((item) => item.event === 'pdf-raster-job-superseded');
        const committed = trace.filter((item) => item.event === 'pdf-raster-job-committed');

        expect(superseded).toHaveLength(1);
        expect(superseded[0]?.payload).toMatchObject({
            traceVersion: PDF_RENDER_TRACE_VERSION,
            loadToken: 4,
            version: 1,
            revision: 'rev-raster-1',
            pageNumber: 1,
            renderKey: '1:1',
        });
        expect(committed).toHaveLength(1);
        expect(committed[0]?.payload).toMatchObject({
            traceVersion: PDF_RENDER_TRACE_VERSION,
            loadToken: 4,
            version: 1,
            revision: 'rev-raster-1',
            pageNumber: 1,
            renderKey: '2:1',
        });
    });
});
