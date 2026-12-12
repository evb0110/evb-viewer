import { describe, it, expect, vi, afterEach } from 'vitest';
import type { IpcMainInvokeEvent } from 'electron';
import { rm, writeFile } from 'fs/promises';
import { join } from 'path';
import { reactive } from 'vue';
import type { TFeatureMainBindings } from '@contracts/platformFeature';
import { PDF_RASTER_MAX_RANGE_READ_BYTES } from '@contracts/pdfRasterJob';
import { markUnprovenNativeTermination } from '@contracts/nativeErrors';
import { requirePageNumber } from '@contracts/pageNumbers';
import { SCAN_CLEANUP_PLATFORM_FEATURE } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {
    SCAN_CLEANUP_PREVIEW_MAX_DPI,
    SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    type TScanCleanupPreviewPageFactsResult,
    type TScanCleanupReadPreviewSourcePlaneResult,
} from '@contracts/scan-cleanup/previewPageInput';
import { requireRequestId } from '@contracts/shared';
import { toPlainScanCleanupOptions } from '@contracts/scan-cleanup/scanCleanupSettings';
import { createScanCleanupDetectionService } from '@electron/features/scan-cleanup/scanCleanupDetectionDependencies';
import { createScanCleanupPageInputsService } from '@electron/features/scan-cleanup/scanCleanupPageInputs';
import { resolvePageOpsWasmResources, type TRunDesktopPageOps } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { clearWorkingCopyQuarantinesForTests, isWorkingCopyQuarantined } from '@electron/file-access/workingCopyQuarantine';
import {
    cancelMainOperationsForClosingWorkingCopy,
    waitForMainOperationsSettled,
} from '@electron/operation-lifecycle/mainOperationLifecycle';
import type { IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import { createPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import { readFileIdentity } from '@electron/utils/fileIdentity';
import { extractPdfMrcLayers } from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import type { IPdfMrcLayers } from '@evb/scan-cleanup/core/types';
import { registerPlatformFeatureHandlers } from '@electron/platform-ipc/validatedIpcRegistrar';
import {
    getActiveJobBrokerLease,
    JobBroker,
    MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    mainJobBroker,
    resolveMainJobBrokerCapacity,
    type IJobBrokerLease,
    type IJobBrokerRunContext,
} from '@electron/resources/jobBroker';
import {
    RENDERER_HEAVY_WORK_RESOURCES,
    RendererHeavyWorkController,
    type IActiveRendererHeavyWorkLease,
} from '@electron/resources/rendererHeavyWork';
import {
    createFeatureRegistrarCases,
    createValidatedRegistrarHarness,
    getCapturedIpcHandler,
    createHarnessEvent,
} from '@tests/unit/electron/helpers/validatedIpcRegistrarHarness';
import {
    createScanCleanupDetectionTestContext,
    detectionRequest,
    lifecycleSender,
    ppmWithDimensions,
} from '@tests/unit/electron/scanCleanupDetectionTestHarness';

const trustedSender = vi.hoisted(() => ({
    isTrustedIpcInvokeSender: vi.fn(() => true),
    isTrustedWebContentsSender: vi.fn(() => true),
}));

vi.mock('@electron/platform-ipc/trustedIpcSender', () => trustedSender);

const SCAN_CLEANUP_CHANNELS = SCAN_CLEANUP_PLATFORM_FEATURE.invokeChannels;
const SCAN_CLEANUP_IPC_CODECS = SCAN_CLEANUP_PLATFORM_FEATURE.ipcCodecs;
const dirs: string[] = [];

function createActiveLease(overrides: Partial<IActiveRendererHeavyWorkLease> = {}): IActiveRendererHeavyWorkLease {
    const controller = new AbortController();
    return {
        cycleId: 'cycle-1',
        leaseId: 'heavy-lease-1',
        generation: 1,
        brokerRun: {
            onTerminationProof: () => undefined,
            lease: {} as IJobBrokerLease,
            broker: mainJobBroker,
        } satisfies IJobBrokerRunContext,
        signal: controller.signal,
        isCurrent: () => true,
        ...overrides,
    };
}

function pageFactsRequest(overrides: Record<string, unknown> = {}) {
    return {
        sourcePdfPath: detectionRequest.sourcePdfPath,
        ownerId: detectionRequest.ownerId,
        documentRevision: detectionRequest.documentRevision,
        requestId: requireRequestId('page-facts-1'),
        leaseId: 'heavy-lease-1',
        leaseGeneration: 1,
        pageNumber: requirePageNumber(1),
        options: detectionRequest.options,
        ...overrides,
    };
}

afterEach(async () => {
    await Promise.all(
        dirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

describe('scanCleanupPreviewIpcAdapterTest', () => {
    it('invokes the validated scan-cleanup page-input handlers and rejects malformed or untrusted calls', async () => {
        const factsResponse: TScanCleanupPreviewPageFactsResult = {
            status: 'ok',
            inputGeneration: 1,
            totalPages: 1,
            selectedBox: 'cropbox',
            pageSize: {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                renderBox: 'cropbox',
            },
            previewDpi: 150,
            pageSourceDpi: 300,
            facingPair: false,
            sourceDpiCandidate: 300,
            sourceRasterDetected: true,
            rasterizedByMatching: false,
            warningEvents: [],
        };
        const planeResponse: TScanCleanupReadPreviewSourcePlaneResult = {
            kind: 'exactRaster',
            status: 'rendered',
            ppm: new Uint8Array(ppmWithDimensions(1, 1)),
            width: 1,
            height: 1,
            dpi: 150,
        };
        type TScanCleanupBindings = TFeatureMainBindings<typeof SCAN_CLEANUP_PLATFORM_FEATURE, IpcMainInvokeEvent>;
        const getPreviewPageFacts = vi.fn<TScanCleanupBindings['getPreviewPageFacts']>(async () => factsResponse);
        const readPreviewSourcePlane = vi.fn<TScanCleanupBindings['readPreviewSourcePlane']>(async () => planeResponse);
        const bindings: TScanCleanupBindings = {
            getPreviewPageFacts,
            readPreviewSourcePlane,
            resolvePlacementAnchorCalibration: vi.fn(),
            detectAll: vi.fn(),
            cancelDetection: vi.fn(),
            getDetectionJobState: vi.fn(),
            subscribeDetectionJob: vi.fn(),
            start: vi.fn(),
            cancel: vi.fn(),
            getJobState: vi.fn(),
            subscribeJob: vi.fn(),
            reconnectJob: vi.fn(),
            pruneGeneratedOutputs: vi.fn(),
            getPendingCompletedOutputs: vi.fn(),
            acknowledgeCompletedOutputs: vi.fn(),
            getSettings: vi.fn(),
            updateSettings: vi.fn(),
        };
        const handlers = createValidatedRegistrarHarness({
            channels: SCAN_CLEANUP_PLATFORM_FEATURE.invokeChannels,
            codecs: SCAN_CLEANUP_PLATFORM_FEATURE.ipcCodecs,
            register: (registrar, service) => {
                const registrarAdapter: Parameters<typeof registerPlatformFeatureHandlers>[0] = {
                    handle: (channel, handler) => {
                        Reflect.apply(registrar.handle, registrar, [channel, handler]);
                    },
                };
                registerPlatformFeatureHandlers(registrarAdapter, SCAN_CLEANUP_PLATFORM_FEATURE, service);
            },
            service: bindings,
        });

        const factsChannel = SCAN_CLEANUP_PLATFORM_FEATURE.methods.getPreviewPageFacts.channel;
        const planeChannel = SCAN_CLEANUP_PLATFORM_FEATURE.methods.readPreviewSourcePlane.channel;
        const factsHandler = getCapturedIpcHandler(handlers, factsChannel);
        const planeHandler = getCapturedIpcHandler(handlers, planeChannel);
        expect(factsHandler).toBeTypeOf('function');
        expect(planeHandler).toBeTypeOf('function');

        const factsCase = createFeatureRegistrarCases(SCAN_CLEANUP_PLATFORM_FEATURE).find((entry) => entry.channel === factsChannel)!;
        const planeCase = createFeatureRegistrarCases(SCAN_CLEANUP_PLATFORM_FEATURE).find((entry) => entry.channel === planeChannel)!;
        const event = createHarnessEvent(41);
        trustedSender.isTrustedIpcInvokeSender.mockReturnValue(true);

        await expect(factsHandler(event, ...factsCase.validArgs)).resolves.toEqual(factsResponse);
        await expect(planeHandler(event, ...planeCase.validArgs)).resolves.toEqual(planeResponse);
        expect(getPreviewPageFacts).toHaveBeenCalledWith(
            {
                sender: event.sender,
                senderId: event.sender.id,
                senderFrame: event.senderFrame,
            },
            ...factsCase.validArgs,
        );
        expect(readPreviewSourcePlane).toHaveBeenCalledWith(
            {
                sender: event.sender,
                senderId: event.sender.id,
                senderFrame: event.senderFrame,
            },
            ...planeCase.validArgs,
        );

        getPreviewPageFacts.mockClear();
        readPreviewSourcePlane.mockClear();
        await expect(factsHandler(event, Symbol('malformed'))).rejects.toThrow(`Invalid IPC arguments for ${factsChannel}`);
        await expect(planeHandler(event, Symbol('malformed'))).rejects.toThrow(`Invalid IPC arguments for ${planeChannel}`);
        await expect(factsHandler(event, ...factsCase.validArgs, Symbol('trailing'))).rejects.toThrow(
            `Invalid IPC arguments for ${factsChannel}`,
        );
        await expect(planeHandler(event, ...planeCase.validArgs, Symbol('trailing'))).rejects.toThrow(
            `Invalid IPC arguments for ${planeChannel}`,
        );
        expect(getPreviewPageFacts).not.toHaveBeenCalled();
        expect(readPreviewSourcePlane).not.toHaveBeenCalled();

        trustedSender.isTrustedIpcInvokeSender.mockReturnValue(false);
        await expect(factsHandler(createHarnessEvent(99), ...factsCase.validArgs)).rejects.toThrow('IPC sender is not trusted');
        await expect(planeHandler(createHarnessEvent(99), ...planeCase.validArgs)).rejects.toThrow('IPC sender is not trusted');
        expect(getPreviewPageFacts).not.toHaveBeenCalled();
        expect(readPreviewSourcePlane).not.toHaveBeenCalled();
    });

    it('validates margins, DPI/ROI bounds, and mediaViewRange view IDs at the IPC codec boundary', () => {
        const factsCodec = SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.getPreviewPageFacts];
        const planeCodec = SCAN_CLEANUP_IPC_CODECS[SCAN_CLEANUP_CHANNELS.readPreviewSourcePlane];

        const validFacts = pageFactsRequest({
            options: {
                ...detectionRequest.options,
                marginsMm: { leftMm: 0, topMm: 6.5, rightMm: 12, bottomMm: 25 },
            },
        });
        expect(factsCodec.decodeArgs([validFacts])).toEqual([validFacts]);

        expect(() =>
            factsCodec.decodeArgs([
                pageFactsRequest({
                    options: {
                        ...detectionRequest.options,
                        marginsMm: { leftMm: -1, topMm: 2, rightMm: 3, bottomMm: 4 },
                    },
                }),
            ]),
        ).toThrow('invalid scan-cleanup margins');

        const basePlane = {
            sourcePdfPath: detectionRequest.sourcePdfPath,
            ownerId: detectionRequest.ownerId,
            documentRevision: detectionRequest.documentRevision,
            requestId: requireRequestId('plane-1'),
            leaseId: 'heavy-lease-1',
            leaseGeneration: 1,
            inputGeneration: 1,
            pageNumber: requirePageNumber(1),
        };
        expect(() =>
            planeCodec.decodeArgs([
                {
                    ...basePlane,
                    kind: 'exactRaster',
                    physicalDpi: 0,
                    renderBox: 'cropbox',
                },
            ]),
        ).toThrow();
        expect(() =>
            planeCodec.decodeArgs([
                {
                    ...basePlane,
                    kind: 'exactRaster',
                    physicalDpi: SCAN_CLEANUP_PREVIEW_MAX_DPI + 1,
                    renderBox: 'cropbox',
                },
            ]),
        ).toThrow();
        expect(() =>
            planeCodec.decodeArgs([
                {
                    ...basePlane,
                    kind: 'mediaViewRange',
                    viewId: '../escape',
                    offset: 0,
                    length: 1024,
                },
            ]),
        ).toThrow();
        expect(() =>
            planeCodec.decodeArgs([
                {
                    ...basePlane,
                    kind: 'mediaViewRange',
                    viewId: 'view-1234',
                    offset: 0,
                    length: PDF_RASTER_MAX_RANGE_READ_BYTES + 1,
                },
            ]),
        ).toThrow();
    });

    it('serializes reactive page overrides into plain IPC payloads', () => {
        const reactiveOptions = reactive({
            ...detectionRequest.options,
            pageOverrides: {
                '1': {
                    rotationDegrees: 0 as const,
                    layoutOverride: 'auto' as const,
                    excluded: false,
                    manualSplit: {
                        xNormalized: 0.45,
                        rotationDegrees: 0 as const,
                    },
                },
            },
        });
        const plain = toPlainScanCleanupOptions(reactiveOptions);
        expect(() => structuredClone(plain)).not.toThrow();
        expect(plain.pageOverrides['1']?.manualSplit?.xNormalized).toBe(0.45);
    });

    it('rejects page-input calls without an active rendererHeavyWork lease and serves bounded exactRaster, mrc, and mediaViewRange under the active lease', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        deps.getPageCount = vi.fn(async () => 1);
        deps.getPageSizes = vi.fn(async () => [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                cropXPoints: 36,
                cropYPoints: 36,
                cropWidthPoints: 612,
                cropHeightPoints: 792,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 700,
                mediaHeightPoints: 900,
            },
        ]);
        const sourcePdfPath = join(dir, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        let currentLease: IActiveRendererHeavyWorkLease | null = null;
        const exactPpm = ppmWithDimensions(4, 3);
        const derivedPath = join(dir, 'derived-mediabox.pdf');
        const derivedBytes = Buffer.from('%PDF-1.7\nmedia-box-view-payload\n');
        await writeFile(derivedPath, derivedBytes);
        const derivedWitness = (await readFileIdentity(derivedPath))!;

        let declineExact = false;
        const detectionService = createScanCleanupDetectionService(deps);
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: {
                ...deps,
                extractMrcLayers: vi.fn(async (): Promise<IPdfMrcLayers | null> => null),
            },
            getActiveLease: () => currentLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
            tryRenderExactOp47P6: vi.fn(async ({ outputPath }) => {
                if (declineExact) {
                    return { status: 'declined' as const, reason: 'not-exact' };
                }
                await writeFile(outputPath, exactPpm);
                return {
                    status: 'rendered' as const,
                    width: 4,
                    height: 3,
                    byteLength: exactPpm.byteLength,
                };
            }),
            createDerivedView: vi.fn(async (): Promise<IPdfDerivedView> => ({
                kind: 'remove-crop',
                stageDir: dir,
                path: derivedPath,
                witness: derivedWitness,
                sourceWitness: derivedWitness,
                assertCurrent: vi.fn(async () => undefined),
                trackConsumerTerminationProof: vi.fn(),
                dispose: vi.fn(async () => ({ removed: true, terminationProven: true })),
            })),
        });

        const windowSender = lifecycleSender(7);
        const context = { sender: windowSender, senderId: windowSender.id };
        try {
            // Without an active lease, page facts fail closed with unavailable.
            const denied = await pageInputs.getPreviewPageFacts(context, pageFactsRequest({ sourcePdfPath }));
            expect(denied).toEqual({ status: 'unavailable', reason: 'lease-expired' });

            // Under an active lease, page facts succeed and issue a generation.
            currentLease = createActiveLease();
            const facts = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    sourcePageMetadata: {
                        pageNumber: 1,
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 700,
                        heightPoints: 900,
                        rotation: 0,
                        renderBox: 'mediabox',
                    },
                }),
            );
            expect(facts.status).toBe('ok');
            if (facts.status !== 'ok') {
                return;
            }
            expect(facts.inputGeneration).toBeGreaterThan(0);
            expect(facts.selectedBox).toBe('mediabox');

            // Exact raster succeeds under the same generation and active lease.
            const exact = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-exact'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'exactRaster',
                physicalDpi: 150,
                renderBox: 'mediabox',
            });
            expect(exact).toMatchObject({
                kind: 'exactRaster',
                status: 'rendered',
                width: 4,
                height: 3,
                dpi: 150,
            });

            // When exact Op 47 declines on a mediabox view, main materializes a
            // derived view descriptor so the renderer can stream chunks via mediaViewRange.
            declineExact = true;
            const declined = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-exact-decline'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'exactRaster',
                physicalDpi: 150,
                renderBox: 'mediabox',
            });
            expect(declined.kind).toBe('exactRaster');
            expect(declined.status).toBe('declined');
            if (declined.kind !== 'exactRaster' || declined.status !== 'declined' || !declined.mediaView) {
                throw new Error('Expected exactRaster decline to include a derived mediaView descriptor');
            }
            expect(declined.mediaView.byteLength).toBe(derivedBytes.byteLength);

            // Stale inputGeneration is rejected as unavailable.
            const stalePlane = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-stale'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration + 99,
                pageNumber: requirePageNumber(1),
                kind: 'exactRaster',
                physicalDpi: 150,
                renderBox: 'mediabox',
            });
            expect(stalePlane).toMatchObject({ status: 'unavailable', reason: 'source-stale' });

            // MRC declines cleanly when the page has no eligible bilevel MRC layers.
            const declinedMrc = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-mrc-ineligible'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'mrc',
                renderBox: 'mediabox',
            });
            expect(declinedMrc).toEqual({
                kind: 'mrc',
                status: 'declined',
                reason: 'mrc-ineligible',
            });

            // mediaViewRange streams chunks from the derived MediaBox view.
            const range = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-range'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'mediaViewRange',
                viewId: declined.mediaView.viewId,
                offset: 0,
                length: derivedBytes.byteLength,
            });
            expect(range).toMatchObject({
                kind: 'mediaViewRange',
                status: 'ok',
                offset: 0,
                totalByteLength: derivedBytes.byteLength,
            });
            if (range.kind === 'mediaViewRange' && range.status === 'ok') {
                expect(Buffer.from(range.bytes)).toEqual(derivedBytes);
            }

            // Sender main-frame cross-document navigation retires derived views immediately.
            windowSender.emit('did-start-navigation', {}, 'https://example.invalid', false, true);
            const afterNav = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-range-after-nav'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'mediaViewRange',
                viewId: declined.mediaView.viewId,
                offset: 0,
                length: 16,
            });
            expect(afterNav).toMatchObject({ status: 'unavailable', reason: 'view-retired' });
        } finally {
            await pageInputs.dispose();
            await detectionService.dispose();
        }
    });

    it('preflights the 4 MP MRC pixel budget and returns bounded MRC planes when eligible', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        deps.getPageCount = vi.fn(async () => 1);
        deps.getPageSizes = vi.fn(async () => [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 612,
                mediaHeightPoints: 792,
                cropXPoints: 0,
                cropYPoints: 0,
                cropWidthPoints: 612,
                cropHeightPoints: 792,
                allImagesPageAligned: true,
                dominantImageWidthPoints: 612,
                dominantImageHeightPoints: 792,
                dominantImageWidthPx: rasterWidth,
                dominantImageHeightPx: rasterHeight,
                rotation: 0,
            },
        ]);
        let rasterDpi = 150;
        let rasterWidth = 1275;
        let rasterHeight = 1650;
        deps.detectRasterPages = vi.fn(async () => ({
            detected: true,
            documentDpi: rasterDpi,
            getPageRaster: () => ({
                dpi: rasterDpi,
                width: rasterWidth,
                height: rasterHeight,
                hasBilevelLayer: true,
                hasDominantBilevelLayer: true,
                backgroundDpi: 75,
            }),
        }));
        const sourcePdfPath = join(dir, 'mrc-source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        const extractMrcLayers = vi.fn(
            async (_pdfPath: string, _pageNumber: number, selectionPath: string, backgroundPath: string): Promise<IPdfMrcLayers> => {
                await writeFile(selectionPath, new Uint8Array([1, 2, 3, 4]));
                await writeFile(backgroundPath, new Uint8Array([5, 6, 7, 8]));
                return {
                    backgroundDpi: 75,
                    foregroundDpi: 150,
                    foregroundWidth: 1275,
                    foregroundHeight: 1650,
                    selectionMaskDecode: 'default' as const,
                    foregroundPath: selectionPath,
                    selectionMaskPath: selectionPath,
                    backgroundPath,
                };
            },
        );
        const currentLease = createActiveLease();
        const detectionService = createScanCleanupDetectionService(deps);
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: {
                ...deps,
                extractMrcLayers,
            },
            getActiveLease: () => currentLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
        });
        const windowSender = lifecycleSender(8);
        const context = { sender: windowSender, senderId: windowSender.id };
        try {
            const facts = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    options: { ...detectionRequest.options, matchPageSize: false },
                }),
            );
            expect(facts.status).toBe('ok');
            if (facts.status !== 'ok') {
                return;
            }
            const extracted = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-mrc-ok'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'mrc',
                renderBox: 'cropbox',
            });
            expect(extracted).toMatchObject({
                kind: 'mrc',
                status: 'extracted',
                foregroundWidth: 1275,
                foregroundHeight: 1650,
                backgroundDpi: 75,
                foregroundDpi: 150,
            });
            expect(extractMrcLayers).toHaveBeenCalledOnce();

            // A >4 MP bilevel page declines during preflight without invoking native extraction.
            rasterDpi = 300;
            rasterWidth = 2550;
            rasterHeight = 3300;
            const oversizeFacts = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    documentRevision: 'revision-oversize',
                    options: { ...detectionRequest.options, matchPageSize: false },
                }),
            );
            expect(oversizeFacts.status).toBe('ok');
            if (oversizeFacts.status !== 'ok') {
                return;
            }
            const oversizeMrc = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: 'revision-oversize',
                requestId: requireRequestId('plane-mrc-oversize'),
                leaseId: currentLease.leaseId,
                leaseGeneration: currentLease.generation,
                inputGeneration: oversizeFacts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'mrc',
                renderBox: 'cropbox',
            });
            expect(oversizeMrc).toEqual({
                kind: 'mrc',
                status: 'declined',
                reason: 'mrc-exceeds-preview-pixel-budget',
            });
            expect(extractMrcLayers).toHaveBeenCalledOnce();
        } finally {
            await pageInputs.dispose();
            await detectionService.dispose();
        }
    });

    it('threads preview MRC pixel and memory limits through extractPdfMrcLayers so PageOps tuple admission fits within the 512 MiB window lease', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath = join(dir, 'mrc-real-admission.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        const broker = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * 1024 * 1024 * 1024,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
        const heavyController = new RendererHeavyWorkController({ broker });
        const windowSender = lifecycleSender(11);
        let grant: { cycleId: string; leaseId: string; generation: number } | null = null;
        let detectionService: ReturnType<typeof createScanCleanupDetectionService> | null = null;
        let pageInputs: ReturnType<typeof createScanCleanupPageInputsService> | null = null;
        try {
            grant = await heavyController.acquire(windowSender, { cycleId: 'cycle-mrc-512m', workload: 'scan-cleanup-preview' });
            const realLease = heavyController.getActiveRunContext(windowSender, { leaseId: grant.leaseId, generation: grant.generation })!;

            // Baseline proof: an unbounded extractMrcDecodedTuple requires 576 MiB (> 512 MiB window lease).
            const unboundedBytes = resolvePageOpsWasmResources({
                kind: 'extractMrcDecodedTuple',
                inputPath: sourcePdfPath,
                pageNumber: 1,
                backgroundOutputPath: join(dir, 'bg.png'),
                foregroundOutputPath: join(dir, 'fg.jp2'),
                selectionMaskOutputPath: join(dir, 'mask.png'),
            }).estimatedResidentBytes;
            expect(unboundedBytes).toBeGreaterThan(RENDERER_HEAVY_WORK_RESOURCES.estimatedResidentBytes);

            deps.getPageCount = vi.fn(async () => 1);
            deps.getPageSizes = vi.fn(async () => [
                {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    mediaXPoints: 0,
                    mediaYPoints: 0,
                    mediaWidthPoints: 612,
                    mediaHeightPoints: 792,
                    cropXPoints: 0,
                    cropYPoints: 0,
                    cropWidthPoints: 612,
                    cropHeightPoints: 792,
                    allImagesPageAligned: true,
                    dominantImageWidthPoints: 612,
                    dominantImageHeightPoints: 792,
                    dominantImageWidthPx: 1275,
                    dominantImageHeightPx: 1650,
                    rotation: 0,
                },
            ]);
            deps.detectRasterPages = vi.fn(async () => ({
                detected: true,
                documentDpi: 150,
                getPageRaster: () => ({
                    dpi: 150,
                    width: 1275,
                    height: 1650,
                    hasBilevelLayer: true,
                    hasDominantBilevelLayer: true,
                    backgroundDpi: 75,
                }),
            }));

            const observedTupleRequests: Array<{
                maxPixels?: number;
                maxMemoryBytes?: number;
                requiredBytes: number;
                brokerRun: IJobBrokerRunContext | undefined;
            }> = [];
            const runPageOps = vi.fn(async (_wasmPath, request, runOptions) => {
                if (request.kind !== 'extractMrcDecodedTuple') {
                    throw new Error(`Unexpected PageOps request: ${request.kind}`);
                }
                const requiredBytes = resolvePageOpsWasmResources(request).estimatedResidentBytes;
                const heldLease = getActiveJobBrokerLease(runOptions?.brokerRun, broker);
                if (!heldLease || heldLease.resources.estimatedResidentBytes < requiredBytes) {
                    throw new RangeError(
                        `Enclosing JobBroker lease resident budget (${heldLease?.resources.estimatedResidentBytes ?? 0} bytes) is insufficient for ${request.kind} (requires ${requiredBytes} bytes)`,
                    );
                }
                observedTupleRequests.push({
                    maxPixels: request.instructions?.maxPixels,
                    maxMemoryBytes: request.instructions?.maxMemoryBytes,
                    requiredBytes,
                    brokerRun: runOptions?.brokerRun,
                });
                const maskBytes = new Uint8Array([1, 2, 3, 4]);
                const bgBytes = new Uint8Array([5, 6, 7, 8]);
                const fgBytes = new Uint8Array([9, 10, 11, 12]);
                await Promise.all([
                    writeFile(request.selectionMaskOutputPath, maskBytes),
                    writeFile(request.backgroundOutputPath, bgBytes),
                    writeFile(request.foregroundOutputPath, fgBytes),
                ]);
                return {
                    report: {
                        status: 'extracted',
                        selectionMaskDecode: 'default',
                        background: {
                            partialPath: request.backgroundOutputPath,
                            byteLength: bgBytes.byteLength,
                            dpi: 75,
                            widthPx: 638,
                            heightPx: 825,
                            sampleCompatibility: 'exact',
                        },
                        foreground: {
                            partialPath: request.foregroundOutputPath,
                            byteLength: fgBytes.byteLength,
                            dpi: 150,
                            widthPx: 1275,
                            heightPx: 1650,
                        },
                        selectionMask: {
                            partialPath: request.selectionMaskOutputPath,
                            byteLength: maskBytes.byteLength,
                            dpi: 150,
                            widthPx: 1275,
                            heightPx: 1650,
                        },
                    },
                };
            }) as unknown as TRunDesktopPageOps;

            detectionService = createScanCleanupDetectionService(deps);
            pageInputs = createScanCleanupPageInputsService({
                detection: detectionService,
                nativeDependencies: {
                    ...deps,
                    extractMrcLayers: (
                        pdfPath,
                        pageNumber,
                        selectionMaskOutputPath,
                        backgroundOutputPath,
                        signal,
                        log,
                        brokerRun,
                        _decrypt,
                        limits,
                    ) =>
                        extractPdfMrcLayers({
                            pdfPath,
                            pageNumber,
                            selectionMaskOutputPath,
                            backgroundOutputPath,
                            foregroundOutputPath: `${backgroundOutputPath}.foreground.jp2`,
                            pdfPageOpsBinary: '/mock/evb-pdf-page-ops.wasm',
                            runPageOps: (wasmPath, req, opts) =>
                                runPageOps(wasmPath, req, {
                                    ...opts,
                                    ...(brokerRun === undefined ? {} : { brokerRun }),
                                }),
                            log,
                            signal,
                            ...(limits?.maxPixels === undefined ? {} : { maxPixels: limits.maxPixels }),
                            ...(limits?.maxDimensionPx === undefined ? {} : { maxDimensionPx: limits.maxDimensionPx }),
                            ...(limits?.maxMemoryBytes === undefined ? {} : { maxMemoryBytes: limits.maxMemoryBytes }),
                        }),
                },
                getActiveLease: () => realLease,
                assertRevisionCurrent: async () => undefined,
                runWithReadBacking: async (path, work) => work(path, async () => undefined),
            });
            const context = { sender: windowSender, senderId: windowSender.id };
            const facts = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    leaseId: realLease.leaseId,
                    leaseGeneration: realLease.generation,
                    options: { ...detectionRequest.options, outputMode: 'mixed', matchPageSize: false },
                }),
            );
            expect(facts.status).toBe('ok');
            if (facts.status !== 'ok') {
                return;
            }
            const extracted = await pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-mrc-real-admission'),
                leaseId: realLease.leaseId,
                leaseGeneration: realLease.generation,
                inputGeneration: facts.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'mrc',
                renderBox: 'cropbox',
            });
            expect(extracted).toMatchObject({ kind: 'mrc', status: 'extracted', foregroundWidth: 1275, foregroundHeight: 1650 });
            expect(observedTupleRequests).toHaveLength(1);
            expect(observedTupleRequests[0]).toEqual({
                maxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
                maxMemoryBytes: SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES,
                requiredBytes: expect.any(Number),
                brokerRun: realLease.brokerRun,
            });
            expect(observedTupleRequests[0]!.requiredBytes).toBeLessThanOrEqual(RENDERER_HEAVY_WORK_RESOURCES.estimatedResidentBytes);
        } finally {
            await pageInputs?.dispose();
            await detectionService?.dispose();
            if (grant !== null) {
                await heavyController.release(windowSender, { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: false });
            }
            heavyController.dispose();
        }
    });

    it('keeps retiring page-input reads joinable for the next preview and registers source-plane reads for working-copy close settlement', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath = join(dir, 'retire-and-close.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        let revisionListener: ((event: { documentRef: string; reason: string }) => void) | undefined;
        let lease1Abort = new AbortController();
        let activeLease = createActiveLease({ leaseId: 'lease-1', generation: 1, signal: lease1Abort.signal });

        const planeStarted = Promise.withResolvers<void>();
        const releasePlane = Promise.withResolvers<void>();
        const events: string[] = [];

        const detectionService = createScanCleanupDetectionService(deps);
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: deps,
            getActiveLease: () => activeLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
            subscribeDocumentRevisionChanged: (listener) => {
                revisionListener = listener as (event: { documentRef: string; reason: string }) => void;
                return () => undefined;
            },
            tryRenderExactOp47P6: vi.fn(async ({ signal }) => {
                events.push('op47:start');
                planeStarted.resolve();
                await new Promise<void>((resolve) => {
                    signal.addEventListener(
                        'abort',
                        () => {
                            events.push('op47:aborted');
                            void releasePlane.promise.then(() => {
                                events.push('op47:settled');
                                resolve();
                            });
                        },
                        { once: true },
                    );
                });
                return { status: 'declined' as const, reason: 'aborted' };
            }),
        });
        const windowSender = lifecycleSender(12);
        const context = { sender: windowSender, senderId: windowSender.id };

        try {
            const facts1 = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({ sourcePdfPath, leaseId: 'lease-1', leaseGeneration: 1 }),
            );
            expect(facts1.status).toBe('ok');
            if (facts1.status !== 'ok') {
                return;
            }

            // Start an in-flight readPreviewSourcePlane; then retire its input via revision change
            // (which deletes activeBySender immediately while the op is still running).
            const inFlightPlane = pageInputs.readPreviewSourcePlane(context, {
                sourcePdfPath,
                ownerId: detectionRequest.ownerId,
                documentRevision: detectionRequest.documentRevision,
                requestId: requireRequestId('plane-retiring'),
                leaseId: 'lease-1',
                leaseGeneration: 1,
                inputGeneration: facts1.inputGeneration,
                pageNumber: requirePageNumber(1),
                kind: 'exactRaster',
                physicalDpi: 150,
                renderBox: 'cropbox',
            });
            await planeStarted.promise;

            // Working-copy close must see the registered in-flight readPreviewSourcePlane and wait for it to settle.
            const canceledOps = cancelMainOperationsForClosingWorkingCopy(sourcePdfPath, 'Working copy is closing', {
                isRegistrationCurrent: () => true,
            });
            expect(canceledOps).not.toBeNull();
            expect(canceledOps!.length).toBeGreaterThan(0);
            let closeSettledEarly = false;
            const settledPromise = waitForMainOperationsSettled(canceledOps!, { timeoutMs: 2_000 }).then((res) => {
                closeSettledEarly = true;
                return res;
            });

            // Trigger revision retirement and immediately start a second preview's getPreviewPageFacts on a fresh lease.
            revisionListener?.({ documentRef: sourcePdfPath, reason: 'replaced' });
            lease1Abort = new AbortController();
            activeLease = createActiveLease({ leaseId: 'lease-2', generation: 2, signal: lease1Abort.signal });
            const nextFactsResolved = vi.fn();
            const nextFacts = pageInputs
                .getPreviewPageFacts(context, pageFactsRequest({ sourcePdfPath, leaseId: 'lease-2', leaseGeneration: 2 }))
                .then((result) => {
                    events.push('facts2:done');
                    nextFactsResolved(result);
                    return result;
                });

            // Neither close settlement nor next preview facts may complete while the prior op47 read is still unwinding.
            await vi.waitFor(() => expect(events).toContain('op47:aborted'));
            await Promise.resolve();
            await Promise.resolve();
            expect(closeSettledEarly).toBe(false);
            expect(nextFactsResolved).not.toHaveBeenCalled();

            releasePlane.resolve();
            await inFlightPlane;
            const closeWait = await settledPromise;
            expect(closeWait.settled).toBe(true);
            const facts2 = await nextFacts;
            expect(facts2.status).toBe('ok');
            expect(events.indexOf('op47:settled')).toBeLessThan(events.indexOf('facts2:done'));
        } finally {
            releasePlane.resolve();
            await pageInputs.dispose();
            await detectionService.dispose();
        }
    });

    it('runs cold pageCount and pageSizeStore measurements under the preview broker run context without a second broker admission', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath = join(dir, 'cold-facts.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        const broker = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * 1024 * 1024 * 1024,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
        const heavyController = new RendererHeavyWorkController({ broker });
        const windowSender = lifecycleSender(13);
        const grant = await heavyController.acquire(windowSender, { cycleId: 'cycle-cold-facts', workload: 'scan-cleanup-preview' });
        const realLease = heavyController.getActiveRunContext(windowSender, { leaseId: grant.leaseId, generation: grant.generation })!;

        const observedPageCountBrokerRuns: Array<IJobBrokerRunContext | undefined> = [];
        const observedPageSizeBrokerRuns: Array<IJobBrokerRunContext | undefined> = [];

        deps.getPageCount = vi.fn(async (_pdfPath, options) => {
            observedPageCountBrokerRuns.push(options?.brokerRun);
            expect(getActiveJobBrokerLease(options?.brokerRun, broker)).toBe(realLease.brokerRun.lease);
            expect(broker.getSnapshot().active).toBe(1);
            return 1;
        });
        deps.getPageSizeStore = vi.fn((pdfPath, options) =>
            createPdfPageSizeStore(pdfPath, {
                ...options,
                runPageOps: vi.fn(async (_wasmPath, request, runOptions) => {
                    observedPageSizeBrokerRuns.push(runOptions?.brokerRun);
                    expect(getActiveJobBrokerLease(runOptions?.brokerRun, broker)).toBe(realLease.brokerRun.lease);
                    expect(broker.getSnapshot().active).toBe(1);
                    if (request.kind === 'pageSizes') {
                        const header = JSON.stringify({
                            format: 'evb-pdf-page-sizes',
                            schemaVersion: 1,
                            pageCount: 1,
                            declaredPageCount: 1,
                            reachablePageCount: 1,
                            chunkBytes: 4096,
                            dominantImageAnalysis: 'performed',
                        });
                        const chunk = JSON.stringify({
                            chunkIndex: 0,
                            firstPageNumber: 1,
                            pages: [{ pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0 }],
                        });
                        await writeFile(request.outputPath, `${header}\n${chunk}\n`);
                    }
                    return { written: true };
                }) as unknown as TRunDesktopPageOps,
            }),
        );
        deps.detectRasterPages = vi.fn(async () => ({
            detected: false,
            documentDpi: null,
            getPageRaster: () => undefined,
        }));

        const detectionService = createScanCleanupDetectionService(deps);
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: deps,
            getActiveLease: () => realLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
        });
        const context = { sender: windowSender, senderId: windowSender.id };
        try {
            const facts = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    leaseId: realLease.leaseId,
                    leaseGeneration: realLease.generation,
                    options: { ...detectionRequest.options, matchPageSize: false },
                }),
            );
            expect(facts.status).toBe('ok');
            expect(observedPageCountBrokerRuns).toEqual([realLease.brokerRun]);
            expect(observedPageSizeBrokerRuns.length).toBeGreaterThan(0);
            expect(observedPageSizeBrokerRuns.every((run) => run === realLease.brokerRun)).toBe(true);
            expect(broker.getSnapshot().active).toBe(1);
        } finally {
            await pageInputs.dispose();
            await detectionService.dispose();
            await heavyController.release(windowSender, { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: false });
            heavyController.dispose();
        }
    });

    it('enforces aggregate and unique byte limits on derived mediaViewRange reads', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath = join(dir, 'media-range-cap.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');
        const derivedPath = join(dir, 'derived-capped.pdf');
        const derivedBytes = Buffer.alloc(64, 0x41);
        await writeFile(derivedPath, derivedBytes);
        const derivedWitness = (await readFileIdentity(derivedPath))!;

        deps.getPageCount = vi.fn(async () => 1);
        deps.getPageSizes = vi.fn(async () => [
            {
                pageNumber: 1,
                xPoints: 36,
                yPoints: 36,
                widthPoints: 540,
                heightPoints: 720,
                rotation: 0,
                cropXPoints: 36,
                cropYPoints: 36,
                cropWidthPoints: 540,
                cropHeightPoints: 720,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 612,
                mediaHeightPoints: 792,
            },
        ]);

        const currentLease = createActiveLease();
        const detectionService = createScanCleanupDetectionService(deps);
        const makeInputsWithLimits = (limits: { maxRangeReadBytes: number; maxAggregateReadBytes: number; maxUniqueRangeBytes: number }) =>
            createScanCleanupPageInputsService({
                detection: detectionService,
                nativeDependencies: deps,
                getActiveLease: () => currentLease,
                assertRevisionCurrent: async () => undefined,
                runWithReadBacking: async (path, work) => work(path, async () => undefined),
                tryRenderExactOp47P6: vi.fn(async () => ({ status: 'declined' as const, reason: 'not-exact' })),
                createDerivedView: vi.fn(async (): Promise<IPdfDerivedView> => ({
                    kind: 'remove-crop',
                    stageDir: dir,
                    path: derivedPath,
                    witness: derivedWitness,
                    sourceWitness: derivedWitness,
                    assertCurrent: vi.fn(async () => undefined),
                    trackConsumerTerminationProof: vi.fn(),
                    dispose: vi.fn(async () => ({ removed: true, terminationProven: true })),
                })),
                mediaViewRangeLimits: limits,
            });

        const windowSender = lifecycleSender(14);
        const context = { sender: windowSender, senderId: windowSender.id };
        // Case A: Unique limit only (aggregate cap 128 >> unique cap 32).
        const uniqueInputs = makeInputsWithLimits({ maxRangeReadBytes: 32, maxAggregateReadBytes: 128, maxUniqueRangeBytes: 32 });
        // Case B: Aggregate limit only (unique cap 128 >> aggregate cap 40, hit via overlapping reads).
        const aggregateInputs = makeInputsWithLimits({ maxRangeReadBytes: 32, maxAggregateReadBytes: 40, maxUniqueRangeBytes: 128 });
        try {
            const openMediaView = async (svc: ReturnType<typeof createScanCleanupPageInputsService>, tag: string) => {
                const facts = await svc.getPreviewPageFacts(
                    context,
                    pageFactsRequest({ sourcePdfPath, requestId: requireRequestId(`f-${tag}`) }),
                );
                expect(facts.status).toBe('ok');
                if (facts.status !== 'ok') {
                    throw new Error('facts failed');
                }
                const declined = await svc.readPreviewSourcePlane(context, {
                    sourcePdfPath,
                    ownerId: detectionRequest.ownerId,
                    documentRevision: detectionRequest.documentRevision,
                    requestId: requireRequestId(`p-${tag}`),
                    leaseId: currentLease.leaseId,
                    leaseGeneration: currentLease.generation,
                    inputGeneration: facts.inputGeneration,
                    pageNumber: requirePageNumber(1),
                    kind: 'exactRaster',
                    physicalDpi: 150,
                    renderBox: 'mediabox',
                });
                if (declined.kind !== 'exactRaster' || declined.status !== 'declined' || !declined.mediaView) {
                    throw new Error('mediaView missing');
                }
                return { inputGeneration: facts.inputGeneration, viewId: declined.mediaView.viewId };
            };

            // Unique limit isolated: 24 + 24 disjoint bytes = 48 > 32 unique (within 128 aggregate).
            const uniqueView = await openMediaView(uniqueInputs, 'unique');
            await expect(
                uniqueInputs.readPreviewSourcePlane(context, {
                    sourcePdfPath,
                    ownerId: detectionRequest.ownerId,
                    documentRevision: detectionRequest.documentRevision,
                    requestId: requireRequestId('u-1'),
                    leaseId: currentLease.leaseId,
                    leaseGeneration: currentLease.generation,
                    inputGeneration: uniqueView.inputGeneration,
                    pageNumber: requirePageNumber(1),
                    kind: 'mediaViewRange',
                    viewId: uniqueView.viewId,
                    offset: 0,
                    length: 24,
                }),
            ).resolves.toMatchObject({ kind: 'mediaViewRange', status: 'ok' });
            await expect(
                uniqueInputs.readPreviewSourcePlane(context, {
                    sourcePdfPath,
                    ownerId: detectionRequest.ownerId,
                    documentRevision: detectionRequest.documentRevision,
                    requestId: requireRequestId('u-2'),
                    leaseId: currentLease.leaseId,
                    leaseGeneration: currentLease.generation,
                    inputGeneration: uniqueView.inputGeneration,
                    pageNumber: requirePageNumber(1),
                    kind: 'mediaViewRange',
                    viewId: uniqueView.viewId,
                    offset: 24,
                    length: 24,
                }),
            ).rejects.toMatchObject({ code: 'RANGE_LIMIT_EXCEEDED' });

            // Aggregate limit isolated: re-reading same 24-byte slice keeps unique at 24 (<= 128) while aggregate hits 48 (> 40).
            const aggregateView = await openMediaView(aggregateInputs, 'aggregate');
            await expect(
                aggregateInputs.readPreviewSourcePlane(context, {
                    sourcePdfPath,
                    ownerId: detectionRequest.ownerId,
                    documentRevision: detectionRequest.documentRevision,
                    requestId: requireRequestId('a-1'),
                    leaseId: currentLease.leaseId,
                    leaseGeneration: currentLease.generation,
                    inputGeneration: aggregateView.inputGeneration,
                    pageNumber: requirePageNumber(1),
                    kind: 'mediaViewRange',
                    viewId: aggregateView.viewId,
                    offset: 0,
                    length: 24,
                }),
            ).resolves.toMatchObject({ kind: 'mediaViewRange', status: 'ok' });
            await expect(
                aggregateInputs.readPreviewSourcePlane(context, {
                    sourcePdfPath,
                    ownerId: detectionRequest.ownerId,
                    documentRevision: detectionRequest.documentRevision,
                    requestId: requireRequestId('a-2'),
                    leaseId: currentLease.leaseId,
                    leaseGeneration: currentLease.generation,
                    inputGeneration: aggregateView.inputGeneration,
                    pageNumber: requirePageNumber(1),
                    kind: 'mediaViewRange',
                    viewId: aggregateView.viewId,
                    offset: 0,
                    length: 24,
                }),
            ).rejects.toMatchObject({ code: 'RANGE_LIMIT_EXCEEDED' });
        } finally {
            await uniqueInputs.dispose();
            await aggregateInputs.dispose();
            await detectionService.dispose();
        }
    });

    it('keeps working-copy close, sender retirement, and lease proof pending until an aborted cold page-count probe settles and quarantines on unproven termination', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath1 = join(dir, 'cold-abort-clean.pdf');
        const sourcePdfPath2 = join(dir, 'cold-abort-unproven.pdf');
        await writeFile(sourcePdfPath1, '%PDF-1.7\n');
        await writeFile(sourcePdfPath2, '%PDF-1.7\n');

        const probe1Started = Promise.withResolvers<void>();
        const probe1Gate = Promise.withResolvers<number>();
        const probe2Started = Promise.withResolvers<void>();
        const probe2Gate = Promise.withResolvers<number>();
        let pageCountCalls = 0;

        deps.getPageCount = vi.fn(async (pdfPath) => {
            pageCountCalls += 1;
            if (pdfPath === sourcePdfPath1 && pageCountCalls === 1) {
                probe1Started.resolve();
                return probe1Gate.promise;
            }
            if (pdfPath === sourcePdfPath2) {
                probe2Started.resolve();
                return probe2Gate.promise;
            }
            return 1;
        });

        const lease1Proofs: Array<Promise<boolean>> = [];
        const lease1 = createActiveLease({
            leaseId: 'lease-cold-1',
            generation: 1,
            brokerRun: {
                onTerminationProof: (proof) => {
                    lease1Proofs.push(proof);
                },
                lease: {} as IJobBrokerLease,
                broker: mainJobBroker,
            },
        });
        const lease2Proofs: Array<Promise<boolean>> = [];
        const lease2 = createActiveLease({
            leaseId: 'lease-cold-2',
            generation: 2,
            brokerRun: {
                onTerminationProof: (proof) => {
                    lease2Proofs.push(proof);
                },
                lease: {} as IJobBrokerLease,
                broker: mainJobBroker,
            },
        });
        let activeLease = lease1;

        const detectionService = createScanCleanupDetectionService(deps);
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: deps,
            getActiveLease: () => activeLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
        });
        const windowSender = lifecycleSender(15);
        const context = { sender: windowSender, senderId: windowSender.id };

        try {
            // Sub-case A: abort while cold getPageCount is still unwinding; IPC resolves promptly,
            // while mainOp close wait, sender retirement, and termination proof remain pending until probe settles.
            const abortedFactsPromise = pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath: sourcePdfPath1,
                    leaseId: lease1.leaseId,
                    leaseGeneration: lease1.generation,
                }),
            );
            await probe1Started.promise;

            const canceledOps1 = cancelMainOperationsForClosingWorkingCopy(sourcePdfPath1, 'Working copy closing', {
                isRegistrationCurrent: () => true,
            });
            expect(canceledOps1).not.toBeNull();
            expect(canceledOps1!.length).toBeGreaterThan(0);

            const abortedResult = await abortedFactsPromise;
            expect(abortedResult).toEqual({ status: 'unavailable', reason: 'canceled' });

            // Underlying native probe is still pending -> working-copy close and lease proof MUST NOT report settled yet.
            const prematureClose = await waitForMainOperationsSettled(canceledOps1!, { timeoutMs: 25 });
            expect(prematureClose.settled).toBe(false);
            expect(lease1Proofs).toHaveLength(1);
            let firstProofResolved = false;
            void lease1Proofs[0]!.then(() => {
                firstProofResolved = true;
            });

            // Sender retirement MUST also hold a subsequent facts call until the unwinding probe settles.
            let nextFactsDone = false;
            const nextFactsPromise = pageInputs
                .getPreviewPageFacts(
                    context,
                    pageFactsRequest({
                        sourcePdfPath: sourcePdfPath1,
                        requestId: requireRequestId('page-facts-after-abort'),
                        leaseId: lease1.leaseId,
                        leaseGeneration: lease1.generation,
                    }),
                )
                .then((res) => {
                    nextFactsDone = true;
                    return res;
                });
            await Promise.resolve();
            await Promise.resolve();
            expect(firstProofResolved).toBe(false);
            expect(nextFactsDone).toBe(false);

            // Once the unwinding native probe settles cleanly, close wait, proof, and next facts all complete.
            const closeWait1 = waitForMainOperationsSettled(canceledOps1!, { timeoutMs: 1_000 });
            probe1Gate.reject(new DOMException('pdfinfo aborted', 'AbortError'));
            expect((await closeWait1).settled).toBe(true);
            expect(await lease1Proofs[0]!).toBe(true);
            const nextFacts = await nextFactsPromise;
            expect(nextFacts.status).toBe('ok');
            expect(await Promise.all(lease1Proofs)).toEqual([true, true]);
            expect(isWorkingCopyQuarantined(sourcePdfPath1)).toBe(false);

            // Sub-case B: unwinding cold probe fails with unproven native termination ->
            // propagates false termination proof and quarantines the working copy.
            activeLease = lease2;
            const unprovenFactsPromise = pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath: sourcePdfPath2,
                    requestId: requireRequestId('page-facts-unproven'),
                    leaseId: lease2.leaseId,
                    leaseGeneration: lease2.generation,
                }),
            );
            await probe2Started.promise;

            const canceledOps2 = cancelMainOperationsForClosingWorkingCopy(sourcePdfPath2, 'Working copy closing', {
                isRegistrationCurrent: () => true,
            });
            expect(canceledOps2).not.toBeNull();
            expect(canceledOps2!.length).toBeGreaterThan(0);

            expect(await unprovenFactsPromise).toEqual({ status: 'unavailable', reason: 'canceled' });
            expect((await waitForMainOperationsSettled(canceledOps2!, { timeoutMs: 25 })).settled).toBe(false);
            expect(isWorkingCopyQuarantined(sourcePdfPath2)).toBe(false);

            const closeWait2 = waitForMainOperationsSettled(canceledOps2!, { timeoutMs: 1_000 });
            probe2Gate.reject(markUnprovenNativeTermination(new Error('pdfinfo refused SIGKILL'), 'pdfinfo child still running'));
            expect((await closeWait2).settled).toBe(true);
            expect(await Promise.all(lease2Proofs)).toEqual([false]);
            expect(isWorkingCopyQuarantined(sourcePdfPath2)).toBe(true);
        } finally {
            probe1Gate.resolve(1);
            probe2Gate.resolve(1);
            clearWorkingCopyQuarantinesForTests();
            await pageInputs.dispose();
            await detectionService.dispose();
        }
    });

    it('binds a retained geometry store re-parse after a source change to the second preview lease without triggering a second broker admission', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath = join(dir, 'retained-backward-reopen.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        const broker = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * 1024 * 1024 * 1024,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
        const heavyController = new RendererHeavyWorkController({ broker });
        const windowSender = lifecycleSender(16);

        let expectedActiveLease: IActiveRendererHeavyWorkLease | null = null;
        const observedReopenBrokerRuns: Array<{ phase: string; brokerRun: IJobBrokerRunContext | undefined }> = [];
        let currentPhase = 'lease-1';

        deps.getPageCount = vi.fn(async () => 2);
        deps.getPageSizeStore = vi.fn((pdfPath, options) =>
            createPdfPageSizeStore(pdfPath, {
                ...options,
                runPageOps: vi.fn(async (_wasmPath, request, runOptions) => {
                    observedReopenBrokerRuns.push({ phase: currentPhase, brokerRun: runOptions?.brokerRun });
                    expect(expectedActiveLease).not.toBeNull();
                    expect(getActiveJobBrokerLease(runOptions?.brokerRun, broker)).toBe(expectedActiveLease!.brokerRun.lease);
                    expect(broker.getSnapshot().active).toBe(1);
                    if (request.kind === 'pageSizes') {
                        const header = JSON.stringify({
                            format: 'evb-pdf-page-sizes',
                            schemaVersion: 1,
                            pageCount: 2,
                            declaredPageCount: 2,
                            reachablePageCount: 2,
                            chunkBytes: 4096,
                            dominantImageAnalysis: 'performed',
                        });
                        const chunk0 = JSON.stringify({
                            chunkIndex: 0,
                            firstPageNumber: 1,
                            pages: [{ pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0 }],
                        });
                        const chunk1 = JSON.stringify({
                            chunkIndex: 1,
                            firstPageNumber: 2,
                            pages: [{ pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0 }],
                        });
                        await writeFile(request.outputPath, `${header}\n${chunk0}\n${chunk1}\n`);
                    }
                    return { written: true };
                }) as unknown as TRunDesktopPageOps,
            }),
        );
        deps.detectRasterPages = vi.fn(async () => ({
            detected: false,
            documentDpi: null,
            getPageRaster: () => undefined,
        }));

        const detectionService = createScanCleanupDetectionService(deps);
        const pageInputs = createScanCleanupPageInputsService({
            detection: detectionService,
            nativeDependencies: deps,
            getActiveLease: () => expectedActiveLease,
            assertRevisionCurrent: async () => undefined,
            runWithReadBacking: async (path, work) => work(path, async () => undefined),
        });
        const context = { sender: windowSender, senderId: windowSender.id };

        let grant2: { cycleId: string; leaseId: string; generation: number } | null = null;
        try {
            // Lease #1 opens and retains the 2-chunk page-size store + rasterPageSource fork at page 2 (chunk 1).
            const grant1 = await heavyController.acquire(windowSender, { cycleId: 'cycle-retain-1', workload: 'scan-cleanup-preview' });
            const lease1 = heavyController.getActiveRunContext(windowSender, { leaseId: grant1.leaseId, generation: grant1.generation })!;
            expectedActiveLease = lease1;
            currentPhase = 'lease-1';

            const facts1 = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    requestId: requireRequestId('facts-lease-1-p2'),
                    leaseId: lease1.leaseId,
                    leaseGeneration: lease1.generation,
                    pageNumber: requirePageNumber(2),
                    options: { ...detectionRequest.options, matchPageSize: false },
                }),
            );
            expect(facts1.status).toBe('ok');
            expect(broker.getSnapshot().active).toBe(1);

            // End Lease #1 completely so its brokerRun lease is expired.
            expectedActiveLease = null;
            await heavyController.release(windowSender, { cycleId: grant1.cycleId, leaseId: grant1.leaseId, retainDjvuDecoder: false });
            expect(broker.getSnapshot().active).toBe(0);
            expect(getActiveJobBrokerLease(lease1.brokerRun, broker)).toBeUndefined();

            // The source changes, so lease #2's read of page 1 re-parses the retained store's geometry.
            await writeFile(sourcePdfPath, '%PDF-1.7\n% rewritten\n');
            grant2 = await heavyController.acquire(windowSender, { cycleId: 'cycle-retain-2', workload: 'scan-cleanup-preview' });
            const lease2 = heavyController.getActiveRunContext(windowSender, { leaseId: grant2.leaseId, generation: grant2.generation })!;
            expectedActiveLease = lease2;
            currentPhase = 'lease-2';

            const facts2 = await pageInputs.getPreviewPageFacts(
                context,
                pageFactsRequest({
                    sourcePdfPath,
                    requestId: requireRequestId('facts-lease-2-p1'),
                    leaseId: lease2.leaseId,
                    leaseGeneration: lease2.generation,
                    pageNumber: requirePageNumber(1),
                    options: { ...detectionRequest.options, matchPageSize: false },
                }),
            );
            expect(facts2.status).toBe('ok');
            expect(broker.getSnapshot().active).toBe(1);

            const lease1Runs = observedReopenBrokerRuns.filter((entry) => entry.phase === 'lease-1');
            const lease2Runs = observedReopenBrokerRuns.filter((entry) => entry.phase === 'lease-2');
            expect(lease1Runs.length).toBeGreaterThanOrEqual(1);
            expect(lease1Runs.every((entry) => entry.brokerRun === lease1.brokerRun)).toBe(true);
            expect(lease2Runs.length).toBeGreaterThanOrEqual(1);
            expect(lease2Runs.every((entry) => entry.brokerRun === lease2.brokerRun)).toBe(true);
        } finally {
            await pageInputs.dispose();
            await detectionService.dispose();
            if (grant2 !== null) {
                await heavyController.release(windowSender, { cycleId: grant2.cycleId, leaseId: grant2.leaseId, retainDjvuDecoder: false });
            }
            heavyController.dispose();
        }
    });

    it('does not classify unproven native termination from a canceled preview-owned page-count probe as retryable for a live Detect All waiter', async () => {
        const { dir, deps } = await createScanCleanupDetectionTestContext(dirs);
        const sourcePdfPath = join(dir, 'shared-probe-unproven.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n');

        const broker = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * 1024 * 1024 * 1024,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
        const heavyController = new RendererHeavyWorkController({ broker });
        const windowSender = lifecycleSender(17);
        const probeStarted = Promise.withResolvers<void>();
        const probeGate = Promise.withResolvers<number>();
        let pageCountAttempts = 0;

        deps.getPageCount = vi.fn(async () => {
            pageCountAttempts += 1;
            probeStarted.resolve();
            return probeGate.promise;
        });

        let grant: { cycleId: string; leaseId: string; generation: number } | null = null;
        const detectionService = createScanCleanupDetectionService(deps);
        try {
            grant = await heavyController.acquire(windowSender, { cycleId: 'cycle-shared-unproven', workload: 'scan-cleanup-preview' });
            const previewLease = heavyController.getActiveRunContext(windowSender, {
                leaseId: grant.leaseId,
                generation: grant.generation,
            })!;
            const doc = await detectionService.rasterRetention.openDocument({ sourcePdfPath, documentRevision: 'rev-1' }, 'claim-preview');
            const docDetect = await detectionService.rasterRetention.openDocument(
                { sourcePdfPath, documentRevision: 'rev-1' },
                'claim-detect',
            );
            expect(docDetect).toBe(doc);

            const previewAbort = new AbortController();
            const detectAbort = new AbortController();
            const previewCountPromise = detectionService.rasterRetention.pageCount(doc, previewAbort.signal, previewLease.brokerRun);
            await probeStarted.promise;
            const detectCountPromise = detectionService.rasterRetention.pageCount(doc, detectAbort.signal);

            // Preview cancels, then the shared getPageCount probe fails with unproven native termination.
            previewAbort.abort(new DOMException('Preview canceled', 'AbortError'));
            await expect(previewCountPromise).rejects.toMatchObject({ name: 'AbortError' });

            const unprovenErr = markUnprovenNativeTermination(new Error('pdfinfo hung'), 'pdfinfo child refused SIGKILL');
            probeGate.reject(unprovenErr);

            // Live Detect All waiter MUST fail with the unproven-termination error instead of retrying!
            await expect(detectCountPromise).rejects.toBe(unprovenErr);
            expect(pageCountAttempts).toBe(1);

            await detectionService.rasterRetention.release(doc, 'claim-preview');
            await detectionService.rasterRetention.release(doc, 'claim-detect');
        } finally {
            probeGate.resolve(1);
            await detectionService.dispose();
            if (grant !== null) {
                await heavyController.release(windowSender, { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: false });
            }
            heavyController.dispose();
        }
    });
});
