import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import { requireJobId } from '@contracts/shared';
import type * as TViMockOriginalModule from '@app/modules/document-viewer/public/projection';
import type * as TDjvuConversionPipelineModule from '@app/platform/browser-api/browserDjvuConversionPipeline';
import type * as TPageOpsWorkerClientModule from '@app/platform/browser-api/browserPageOpsWorkerClient';

import { computed, ref } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IDjvuPrintOptions } from '@contracts/electronApiDjvu';
import { DETACHED_ZOOM_ACCESS, type TJobId } from '@contracts/shared';
import type { TPdfSource } from '@app/types/pdfUi';
import { createDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import {
    useWorkspaceDocumentDriver,
    useWorkspaceDocumentDriverBinding,
} from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createPdfSourceJob } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';

const driverMocks = vi.hoisted(() => ({
    runBrowserDjvuConversion: vi.fn(async (_source: TDocumentRef, _output: TDocumentRef) => ({ success: true })),
    // The page-ops worker's composed print layout (operation 40) in bounded memory, as a store without files takes it.
    layoutPrintFile: vi.fn(async () => ({
        status: 'written' as const,
        data: new Uint8Array(),
        length: 0,
        pageCount: 1,
        report: {
            omittedAnnotationCount: 0,
            warnings: [],
        },
    })),
    cancel: vi.fn(async (_jobId: TJobId) => true),
    cleanupTemp: vi.fn(async (_path: TDocumentRef) => undefined),
    createDocumentProjectionSession: vi.fn((options: unknown) => options),
    ensurePdfProjection: vi.fn(async (_session: unknown, projection: { build: () => Promise<unknown> }) => projection.build()),
    getJobState: vi.fn(async () => ({
        operation: 'djvu-print',
        status: 'handoff',
        artifactPath: '/managed/print.pdf',
    })),
    printDjvuPath: vi.fn(async (_path: TDocumentRef, _options: IDjvuPrintOptions) => ({
        success: true,
        canceled: false,
        jobId: 'djvu-print-job',
    })),
    nativePrintDialogOpenedListener: null as ((event: { requestId: string }) => void) | null,
}));

const platformApi = createElectronPlatformApiFixture({
    djvu: {
        cancel: driverMocks.cancel as never,
        cleanupTemp: driverMocks.cleanupTemp as never,
        getJobState: driverMocks.getJobState as never,
        printDjvuPath: driverMocks.printDjvuPath as never,
    },
    documentPdf: {
        onNativePrintDialogOpened: vi.fn((callback: (event: { requestId: string }) => void) => {
            driverMocks.nativePrintDialogOpenedListener = callback;
            return () => {
                if (driverMocks.nativePrintDialogOpenedListener === callback) {
                    driverMocks.nativePrintDialogOpenedListener = null;
                }
            };
        }) as never,
    },
});
vi.mock('@app/platform/browser-api/browserDjvuConversionPipeline', async (importOriginal) => ({
    ...(await importOriginal<typeof TDjvuConversionPipelineModule>()),
    runBrowserDjvuConversion: driverMocks.runBrowserDjvuConversion,
}));
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', async (importOriginal) => {
    const original = await importOriginal<typeof TPageOpsWorkerClientModule>();
    return {
        ...original,
        runBrowserPageOpsWorkerRequest: ((type, payload, options) =>
            type === 'printLayoutFile'
                ? driverMocks.layoutPrintFile()
                : original.runBrowserPageOpsWorkerRequest(type, payload, options)) as typeof original.runBrowserPageOpsWorkerRequest,
    };
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));
vi.mock('@app/modules/document-viewer/public/projection', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    createDocumentProjectionSession: driverMocks.createDocumentProjectionSession,
    ensurePdfProjection: driverMocks.ensurePdfProjection,
}));

describe('WorkspaceDocumentDriver', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        driverMocks.nativePrintDialogOpenedListener = null;
    });

    it('uses the source filename when a PDF has a generic managed working copy', () => {
        const state = createDocumentSessionState({
            isDesktopRuntime: ref(true),
            document: createWorkspaceDocumentController({ tabId: 'tab-1' }),
            admitPdfSource: (intent) => createPdfSourceJob(intent, {}),
        });
        state.workingCopyPath.value = requireDocumentRef('/tmp/pdf-work-123/document.pdf');
        state.originalPath.value = requireDocumentRef('/Users/evb/Desktop/pdf/Haspelmath_Sims (2010) - Understanding Morphology.pdf');

        expect(state.fileName.value).toBe('Haspelmath_Sims (2010) - Understanding Morphology.pdf');
    });

    it('routes DjVu print through its projection and waits for output handoff', async () => {
        const driver = useWorkspaceDocumentDriver({
            djvuSourcePath: ref<TDocumentRef | null>(requireDocumentRef('/managed/source.djvu')),
            isDjvuMode: ref(true),
            pdfSrc: ref<TPdfSource | null>(null),
            workingCopyPath: ref<TDocumentRef | null>(null),
        }).activeDocumentDriver.value!;
        const onNativePrintHandoffStart = vi.fn();
        const signal = new AbortController().signal;

        await expect(
            driver.run({
                kind: 'prepare-print',
                request: {
                    orientation: 'portrait',
                    viewMode: 'single',
                },
                fileName: 'source.djvu',
                sourceCapabilities: {
                    annotations: false,
                    directImageExport: true,
                    outline: false,
                    pageEdits: false,
                    search: false,
                    text: false,
                },
                onNativePrintHandoffStart,
                signal,
            }),
        ).resolves.toEqual({ status: 'completed' });

        expect(driverMocks.ensurePdfProjection).toHaveBeenCalledWith(
            expect.anything(),
            expect.objectContaining({ build: expect.any(Function) }),
            'print',
            signal,
        );
        expect(driverMocks.printDjvuPath).toHaveBeenCalledWith(
            '/managed/source.djvu',
            expect.objectContaining({
                fileName: 'source.djvu',
                orientation: 'portrait',
                pdfStrategy: 'compact-djvu-aware',
                viewMode: 'single',
            }),
        );
        expect(driverMocks.getJobState).toHaveBeenCalledWith('djvu-print-job');
        expect(driverMocks.getJobState.mock.invocationCallOrder[0]).toBeLessThan(onNativePrintHandoffStart.mock.invocationCallOrder[0]!);
    });

    it('invokes onNativePrintHandoffStart immediately when native print dialog opens for the DjVu print request', async () => {
        const pendingPrint = Promise.withResolvers<{ success: boolean; canceled: boolean; jobId: string }>();
        let observedRequestId: string | undefined;
        driverMocks.printDjvuPath.mockImplementationOnce(async (_path, options) => {
            observedRequestId = options.requestId;
            return pendingPrint.promise;
        });
        const driver = useWorkspaceDocumentDriver({
            djvuSourcePath: ref<TDocumentRef | null>(requireDocumentRef('/managed/source.djvu')),
            isDjvuMode: ref(true),
            pdfSrc: ref<TPdfSource | null>(null),
            workingCopyPath: ref<TDocumentRef | null>(null),
        }).activeDocumentDriver.value!;
        const onNativePrintHandoffStart = vi.fn();
        const runPromise = driver.run({
            kind: 'prepare-print',
            request: {
                pageNumbers: [1],
                orientation: 'auto',
                viewMode: 'single',
            },
            fileName: 'source.djvu',
            sourceCapabilities: {
                annotations: false,
                directImageExport: true,
                outline: false,
                pageEdits: false,
                search: false,
                text: false,
            },
            onNativePrintHandoffStart,
        });

        await vi.waitFor(() => {
            expect(observedRequestId).toBeDefined();
            expect(driverMocks.nativePrintDialogOpenedListener).not.toBeNull();
        });

        // Unrelated request IDs do not trigger handoff.
        driverMocks.nativePrintDialogOpenedListener!({ requestId: 'djvu-print-other' });
        expect(onNativePrintHandoffStart).not.toHaveBeenCalled();

        // Matching request ID notifies handoff immediately while printDjvuPath is still pending.
        driverMocks.nativePrintDialogOpenedListener!({ requestId: observedRequestId! });
        expect(onNativePrintHandoffStart).toHaveBeenCalledOnce();

        pendingPrint.resolve({ success: true, canceled: false, jobId: 'djvu-print-job' });
        await expect(runPromise).resolves.toEqual({ status: 'completed' });
        expect(onNativePrintHandoffStart).toHaveBeenCalledOnce();
        expect(driverMocks.nativePrintDialogOpenedListener).toBeNull();
    });

    it.each(['canceled', 'rejected'] as const)('releases an unpublished browser print after output validation is %s', async (failure) => {
        const documentRef = requireDocumentRef('browser://documents/unpublished-print.pdf');
        const validating = Promise.withResolvers<void>();
        const validation = Promise.withResolvers<Awaited<ReturnType<typeof driverMocks.getJobState>>>();
        driverMocks.printDjvuPath.mockResolvedValueOnce({
            success: true,
            canceled: false,
            jobId: 'djvu-print-job',
            printablePdfPath: documentRef,
        } as never);
        driverMocks.getJobState.mockImplementationOnce(async () => {
            validating.resolve();
            return validation.promise;
        });
        const driver = useWorkspaceDocumentDriver({
            djvuSourcePath: ref<TDocumentRef | null>(requireDocumentRef('browser://documents/book.djvu')),
            isDjvuMode: ref(true),
            pdfSrc: ref<TPdfSource | null>(null),
            workingCopyPath: ref<TDocumentRef | null>(null),
        }).activeDocumentDriver.value!;
        const controller = new AbortController();
        const onNativePrintHandoffStart = vi.fn();
        const result = driver
            .run({
                kind: 'prepare-print',
                request: { orientation: 'auto', viewMode: 'single' },
                fileName: 'book.djvu',
                sourceCapabilities: driver.view.defaultSourceCapabilities!,
                signal: controller.signal,
                onNativePrintHandoffStart,
            })
            .catch((error: unknown) => error);
        try {
            await validating.promise;
            if (failure === 'canceled') {
                controller.abort();
            }
            expect(driverMocks.cleanupTemp).not.toHaveBeenCalled();
            validation.resolve({
                operation: 'djvu-print',
                status: failure === 'canceled' ? 'completed' : 'failed',
                artifactPath: documentRef,
            });

            if (failure === 'canceled') {
                expect(await result).toMatchObject({ name: 'AbortError' });
            } else {
                expect(await result).toMatchObject({ message: 'DjVu print completed without an accepted output-service handoff' });
            }
            expect(driverMocks.cleanupTemp).toHaveBeenCalledExactlyOnceWith(documentRef);
            expect(onNativePrintHandoffStart).not.toHaveBeenCalled();
        } finally {
            validation.resolve({ operation: 'djvu-print', status: 'failed', artifactPath: documentRef });
            await result;
        }
    });

    it('cancels the admitted native print job before its dialog handoff', async () => {
        const admitted = Promise.withResolvers<undefined>();
        const preparation = Promise.withResolvers<undefined>();
        let nativeJobId: string | undefined;
        let canceled = false;
        const dialog = vi.fn();
        driverMocks.printDjvuPath.mockImplementationOnce(async (_path, options) => {
            const admittedJobId = `djvu-print-${options.requestId}`;
            nativeJobId = admittedJobId;
            admitted.resolve(undefined);
            await preparation.promise;
            if (!canceled) {
                dialog();
            }
            return {
                success: !canceled,
                canceled,
                jobId: admittedJobId,
            };
        });
        driverMocks.cancel.mockImplementationOnce(async (jobId) => {
            canceled = jobId === nativeJobId;
            preparation.resolve(undefined);
            return canceled;
        });
        const driver = useWorkspaceDocumentDriver({
            djvuSourcePath: ref<TDocumentRef | null>(requireDocumentRef('/managed/source.djvu')),
            isDjvuMode: ref(true),
            pdfSrc: ref<TPdfSource | null>(null),
            workingCopyPath: ref<TDocumentRef | null>(null),
        }).activeDocumentDriver.value!;
        const controller = new AbortController();
        const result = driver
            .run({
                kind: 'prepare-print',
                request: {
                    orientation: 'portrait',
                    viewMode: 'single',
                },
                fileName: 'source.djvu',
                sourceCapabilities: {
                    annotations: false,
                    directImageExport: true,
                    outline: false,
                    pageEdits: false,
                    search: false,
                    text: false,
                },
                signal: controller.signal,
            })
            .catch((error) => error as Error);
        await admitted.promise;
        controller.abort();
        expect(await result).toMatchObject({ name: 'AbortError' });
        expect(dialog).not.toHaveBeenCalled();
    });

    it('advertises and forwards equalizePageWidths only for the PDF viewer driver', () => {
        const isDjvuMode = ref(false);
        const djvuSourcePath = ref<TDocumentRef | null>(null);
        const pdfSrc = ref<TPdfSource | null>({ kind: 'path', path: requireDocumentRef('/managed/doc.pdf'), size: 1024 });
        const workingCopyPath = ref<TDocumentRef | null>(requireDocumentRef('/managed/doc.pdf'));
        const equalizePageWidths = ref(true);

        const driverState = useWorkspaceDocumentDriver({
            djvuSourcePath,
            isDjvuMode,
            pdfSrc,
            workingCopyPath,
        });
        expect(driverState.activeDocumentDriver.value?.capabilities.equalizePageWidths).toBe(true);

        const binding = useWorkspaceDocumentDriverBinding({
            activeDocumentDriver: driverState.mountedDocumentDriver,
            annotationCursorMode: ref(false),
            annotationKeepActive: ref(false),
            annotationSettings: ref(null),
            annotationTool: ref('none'),
            authorName: ref(''),
            continuousScroll: ref(true),
            currentResultNavigationId: ref(0),
            currentSearchMatch: ref(null),
            documentSourceCurrentResultIndex: ref(-1),
            documentSourceSearchResults: ref([]),
            dragMode: ref(false),
            equalizePageWidths: computed(() => equalizePageWidths.value),
            isAnySaving: ref(false),
            isInteractionActive: ref(true),
            mountPresentation: ref(true),
            isRenderActive: ref(true),
            isWorkspaceLayoutResizing: ref(false),
            pageMatches: ref(new Map()),
            pdfRasterDisplayProfile: ref(null),
            pdfSrc,
            pdfViewerRef: ref(null),
            djvuViewerRef: ref(null),
            documentRevisionToken: ref(null),
            sourcePdfData: ref(null),
            viewMode: ref('single'),
            viewRotation: ref(0),
            workingCopyPath,
            originalPath: ref(null),
            zoom: DETACHED_ZOOM_ACCESS,
            onAnnotationCommentClick: vi.fn(),
            onAnnotationContextMenu: vi.fn(),
            onAnnotationModified: vi.fn(),
            onAnnotationFailure: vi.fn(),
            onAnnotationOpenNote: vi.fn(),
            onAnnotationSetting: vi.fn(),
            onAnnotationState: vi.fn(),
            onAnnotationToolAutoReset: vi.fn(),
            onAnnotationToolCancel: vi.fn(),
            onDocumentUpdate: vi.fn(),
            onInitialVisualReady: vi.fn(),
            onLoadError: vi.fn(),
            onShapeContextMenu: vi.fn(),
            onSourceCapabilitiesUpdate: vi.fn(),
        });

        expect(binding.activeViewerProps.value.equalizePageWidths).toBe(true);
        equalizePageWidths.value = false;
        expect(binding.activeViewerProps.value.equalizePageWidths).toBe(false);

        isDjvuMode.value = true;
        djvuSourcePath.value = requireDocumentRef('/managed/source.djvu');
        pdfSrc.value = null;
        expect(driverState.activeDocumentDriver.value?.capabilities.equalizePageWidths).toBe(false);
        expect(binding.activeViewerProps.value).not.toHaveProperty('equalizePageWidths');
    });
});

describe('DjVu print layout cancellation storage', () => {
    afterEach(() => vi.unstubAllGlobals());

    it('leaves no stored PDF when canceled during layout', async () => {
        vi.stubGlobal('localStorage', new MemoryStorage());
        const storedBefore = browserDocumentStore.openEntries().length;
        const { prepareBrowserDjvuPrint } = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');
        const { browserDjvuCapability } = await import('@app/platform/browser-api/browserDjvuCapability');
        const layoutStarted = Promise.withResolvers<undefined>();
        const layout = Promise.withResolvers<{
            status: 'written';
            data: Uint8Array<ArrayBuffer>;
            length: number;
            pageCount: number;
            report: {
                omittedAnnotationCount: number;
                warnings: never[];
            };
        }>();
        let convertedPath: TDocumentRef | null = null;
        let printResult: Awaited<ReturnType<typeof prepareBrowserDjvuPrint>> | null = null;
        driverMocks.runBrowserDjvuConversion.mockImplementationOnce(async (_source, output) => {
            convertedPath = output;
            await browserDocumentStore.write(output, new TextEncoder().encode('%PDF-converted'));
            return { success: true };
        });
        driverMocks.layoutPrintFile.mockImplementationOnce(() => {
            layoutStarted.resolve(undefined);
            return layout.promise;
        });
        driverMocks.printDjvuPath.mockImplementationOnce(async (source, options) => {
            const result = await prepareBrowserDjvuPrint(source, options, requireJobId(`djvu-print-${options.requestId}`));
            printResult = result;
            return result as never;
        });
        driverMocks.cancel.mockImplementationOnce(async (jobId) => (await browserDjvuCapability.cancel(jobId)).canceled);
        const driver = useWorkspaceDocumentDriver({
            djvuSourcePath: ref<TDocumentRef | null>(requireDocumentRef('browser://documents/layout-cancel.djvu')),
            isDjvuMode: ref(true),
            pdfSrc: ref<TPdfSource | null>(null),
            workingCopyPath: ref<TDocumentRef | null>(null),
        }).activeDocumentDriver.value!;
        const controller = new AbortController();
        const onNativePrintHandoffStart = vi.fn();
        const outcome = driver
            .run({
                kind: 'prepare-print',
                request: {
                    orientation: 'portrait',
                    viewMode: 'single',
                },
                fileName: 'layout-cancel.djvu',
                sourceCapabilities: driver.view.defaultSourceCapabilities!,
                signal: controller.signal,
                onNativePrintHandoffStart,
            })
            .catch((error) => error as Error);
        await Promise.race([
            layoutStarted.promise,
            outcome.then((error) => {
                throw error;
            }),
        ]);
        controller.abort();
        layout.resolve({
            status: 'written',
            data: new TextEncoder().encode('%PDF-laid-out'),
            length: 13,
            pageCount: 1,
            report: {
                omittedAnnotationCount: 0,
                warnings: [],
            },
        });
        expect(await outcome).toMatchObject({ name: 'AbortError' });
        expect(convertedPath).not.toBeNull();
        expect(printResult).toMatchObject({
            success: false,
            canceled: true,
        });
        expect(printResult).not.toHaveProperty('printablePdfPath');
        expect(await browserDocumentStore.exists(convertedPath!)).toBe(false);
        expect(browserDocumentStore.openEntries()).toHaveLength(storedBefore);
        expect(onNativePrintHandoffStart).not.toHaveBeenCalled();
    });
});
