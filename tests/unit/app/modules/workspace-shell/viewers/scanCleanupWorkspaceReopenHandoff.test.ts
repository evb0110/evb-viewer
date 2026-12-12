import { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, nextTick, ref, shallowRef } from 'vue';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { cast } from '@tests/helpers/cast';
import type { IScanCleanupCapability, TScanCleanupJobState } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireJobId, type TJobId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import {
    createDocumentPageSourceLifecycle,
    type IDocumentPageSourceTransition,
} from '@app/modules/document-viewer/page-source-renderer/documentPageSourceFeaturePackState';

const capability = vi.hoisted(() => ({ value: null as IScanCleanupCapability | null }));

vi.mock('@app/utils/getScanCleanupCapability', () => ({ getScanCleanupCapability: () => capability.value }));

function progress(processedCount = 0, totalPages = 1) {
    return {
        stage: 'rendering' as const,
        completedUnits: processedCount,
        totalUnits: totalPages,
        percent: (processedCount / totalPages) * 100,
        completedPageNumbers: Array.from({ length: processedCount }, (_, index) => index + 1),
    };
}

describe('scan-cleanup workspace reopen handoff', () => {
    beforeEach(() => {
        vi.resetModules();
    });

    it('keeps scan invalidation owned until the generated document supersedes the source', async () => {
        const sourceRef = requireDocumentRef('/source/book.pdf');
        const outputRef = requireDocumentRef('/managed/book-cleaned.pdf');
        const src = ref<TDocumentRef | null>(sourceRef);
        const revision = ref(requireDocumentRevisionToken('scan-source-revision'));
        const scope = effectScope();
        const lifecycle = scope.run(() =>
            createDocumentPageSourceLifecycle({
                chassisAuthority: null,
                readIsActive: () => true,
                readRevisionToken: () => revision.value,
                readSrc: () => src.value,
            }),
        )!;
        const reopenGate = Promise.withResolvers<undefined>();
        const reopenCommitted = Promise.withResolvers<undefined>();
        const transitions: IDocumentPageSourceTransition[] = [];
        lifecycle.channel.subscribe(async (transition) => {
            transitions.push(transition);
            if (transition.fence.src !== outputRef) {
                return;
            }
            await reopenGate.promise;
            if (transition.isCurrent()) {
                reopenCommitted.resolve(undefined);
            }
        });
        lifecycle.start();
        await vi.waitFor(() => expect(transitions).toHaveLength(1));
        const sourceTransition = transitions[0]!;

        let jobStateListener: (state: TScanCleanupJobState) => void = () => undefined;
        capability.value = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            preview: vi.fn(),
            cancelPreview: vi.fn(),
            detectAll: vi.fn(),
            cancelDetection: vi.fn(),
            getDetectionJobState: vi.fn(),
            subscribeDetectionJob: vi.fn(),
            start: vi.fn(async () => ({
                started: true as const,
                jobId: requireJobId('scan-handoff-job'),
                outputPdfPath: outputRef,
            })),
            cancel: vi.fn(async () => true),
            getJobState: vi.fn(async () => null),
            subscribeJob: vi.fn(async (jobId: TJobId) => ({
                jobId,
                status: 'running' as const,
                progress: progress(),
                updatedAtMs: requireEpochMs(1),
            })),
            reconnectJob: vi.fn(async () => null),
            pruneGeneratedOutputs: vi.fn(async () => 0),
            onPreviewRaw: vi.fn(() => () => undefined),
            onJobState: vi.fn((listener) => {
                jobStateListener = listener;
                return () => undefined;
            }),
            onDetectionJobState: vi.fn(() => () => undefined),
            onSettingsChanged: vi.fn(() => () => undefined),
        };

        const coordinator = await import('@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator');
        const cleanup = coordinator.installScanCleanupRunCoordinator({
            openGeneratedPdf: async (path) => {
                src.value = requireDocumentRef(path);
                revision.value = requireDocumentRevisionToken('scan-output-revision');
                await nextTick();
                await reopenCommitted.promise;
                return true;
            },
            createCompletedOutputSaveAs: vi.fn(() => async () => undefined),
            t: ((key: string) => key) as never,
            locale: () => 'en',
            toast: { add: vi.fn() },
        });

        try {
            await coordinator.startScanCleanup({
                ownerId: 'scan-handoff-owner',
                documentRevision: revision.value,
                sourcePdfPath: sourceRef,
                options: expect.anything() as never,
            });
            jobStateListener({
                jobId: requireJobId('scan-handoff-job'),
                status: 'completed',
                outputPdfPath: outputRef,
                summary: {
                    inputPages: 1,
                    outputPages: 1,
                    spreadsSplit: 0,
                    offcutsDiscarded: 0,
                    deskewSkipped: 0,
                    cropSkipped: 0,
                    excludedPages: 0,
                    blankPagesSkipped: 0,
                    warnings: [],
                },
                partial: false,
                progress: progress(1),
                updatedAtMs: requireEpochMs(2),
            });

            await vi.waitFor(() => expect(transitions).toHaveLength(2));
            const outputTransition = transitions[1]!;
            expect(outputTransition.fence).toMatchObject({
                documentRevision: 'scan-output-revision',
                src: outputRef,
            });
            expect(sourceTransition.isCurrent()).toBe(false);
            expect(outputTransition.isCurrent()).toBe(true);
            expect(coordinator.isScanCleanupRunning.value).toBe(true);

            reopenGate.resolve(undefined);
            await vi.waitFor(() => expect(coordinator.isScanCleanupRunning.value).toBe(false));
            expect(coordinator.scanCleanupRun.activeJobId).toBeNull();
        } finally {
            cleanup();
            lifecycle.dispose();
            scope.stop();
        }
    });

    it('marks scan-cleanup generated PDFs as generated, forwards the handoff signal, and avoids false failure when already open', async () => {
        const outputRef = requireDocumentRef('/managed/cleaned-scan.pdf');
        const workingRef = requireDocumentRef('/working/cleaned-scan.pdf');
        const openDocumentDirectBatch = vi.fn(async () => ({
            kind: 'pdf' as const,
            workingPath: workingRef,
            originalPath: outputRef,
        }));
        const cleanupFile = vi.fn(async () => undefined);
        vi.doMock('@app/utils/platformDocuments', () => ({
            getDocumentOpenCapability: () => ({ openDocumentDirectBatch }),
            getDocumentWorkingCopyCapability: () => ({ cleanupFile }),
        }));
        try {
            const { isWorkingCopyOwnedByAnyTab, openScanCleanupGeneratedPdf } =
                await import('@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator');
            const controller = new AbortController();
            const handleOpenInNewTab = vi.fn(async () => false);

            const opened = await openScanCleanupGeneratedPdf(outputRef, controller.signal, handleOpenInNewTab, (ref) => ref === outputRef);

            expect(opened).toBe(true);
            expect(handleOpenInNewTab).toHaveBeenCalledWith(
                {
                    kind: 'pdf',
                    workingPath: workingRef,
                    originalPath: outputRef,
                    isGenerated: true,
                },
                undefined,
                {
                    // Staged behind the cleanup page until its first page is painted.
                    activate: expect.any(Promise),
                    signal: controller.signal,
                },
            );
            expect(cleanupFile).not.toHaveBeenCalled();

            // When handleOpenInNewTab returns false after abort, preserve the working copy if a session
            // already committed it before reaching `presented` (even while `identity.workingCopyPath` is still null).
            const openingSession = cast<IWorkspaceDocumentController>({
                file: shallowRef({
                    originalPath: outputRef,
                    workingCopyPath: workingRef,
                    revisionInfo: null,
                    revisionToken: null,
                    isDjvu: false,
                    sourceSha256: null,
                }),
                snapshot: ref({
                    phase: 'opening',
                    failure: null,
                    identity: {
                        documentInstanceId: 'opening-output',
                        originalPath: outputRef,
                        workingCopyPath: null,
                        documentRef: outputRef,
                    },
                }),
            });
            expect(isWorkingCopyOwnedByAnyTab(workingRef, { 'opening-tab': openingSession })).toBe(true);
            expect(isWorkingCopyOwnedByAnyTab(workingRef, {})).toBe(false);

            controller.abort();
            const ownedController = new AbortController();
            const openedOwned = await openScanCleanupGeneratedPdf(
                outputRef,
                ownedController.signal,
                async () => {
                    ownedController.abort();
                    return false;
                },
                () => false,
                (ref) => isWorkingCopyOwnedByAnyTab(ref, { 'opening-tab': openingSession }),
            );
            expect(openedOwned).toBe(false);
            expect(cleanupFile).not.toHaveBeenCalled();

            // When no session owns the working copy, discard it so it does not leak.
            const unownedController = new AbortController();
            const openedUnowned = await openScanCleanupGeneratedPdf(
                outputRef,
                unownedController.signal,
                async () => false,
                () => false,
                (ref) => isWorkingCopyOwnedByAnyTab(ref, {}),
            );
            expect(openedUnowned).toBe(false);
            expect(cleanupFile).toHaveBeenCalledWith(workingRef);
        } finally {
            vi.doUnmock('@app/utils/platformDocuments');
        }
    });
});
