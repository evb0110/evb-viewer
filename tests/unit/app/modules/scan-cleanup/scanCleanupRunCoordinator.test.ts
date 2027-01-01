// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, h, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import { createJobId } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';
import type { IScanCleanupOptions, TScanCleanupStartResult } from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    getScanCleanupRunError,
    scanCleanupRun,
    setScanCleanupRunError,
    startScanCleanup,
} from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';
import { useScanCleanupRunSession } from '@app/modules/scan-cleanup/composables/useScanCleanupRunSession';
import { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';

const { startMock, cancelMock } = vi.hoisted(() => ({ startMock: vi.fn(), cancelMock: vi.fn() }));
vi.mock('@app/utils/getScanCleanupCapability', () => ({
    getScanCleanupCapability: () => ({ start: startMock, getSupport: () => FULL_SCAN_CLEANUP_SUPPORT, cancel: cancelMock }),
}));
vi.mock('@app/composables/useTypedI18n', () => ({ useTypedI18n: () => ({ t: (key: string) => key }) }));

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'ink',
    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};

describe('Scan Cleanup start ownership', () => {
    it('only reuses a pending start for the same owner, document and revision', async () => {
        const deferred = Promise.withResolvers<TScanCleanupStartResult>();
        startMock.mockReturnValue(deferred.promise);
        const request = { sourcePdfPath: requireDocumentRef('/one.pdf'), ownerId: 'one', documentRevision: 'old', options };
        const first = startScanCleanup(request);
        const repeated = startScanCleanup(request);
        const foreign = startScanCleanup({ ...request, ownerId: 'two' });
        const revised = startScanCleanup({ ...request, documentRevision: 'new' });
        const changedDocument = startScanCleanup({ ...request, sourcePdfPath: requireDocumentRef('/two.pdf') });
        deferred.resolve({ started: false, jobId: createJobId('scan-cleanup'), errorCode: 'internal', error: 'synthetic refusal' });
        expect(await first).toEqual(await repeated);
        for (const result of [foreign, revised, changedDocument]) {
            expect(await result).toMatchObject({ started: false, fallback: 'already-running' });
        }
        expect(startMock).toHaveBeenCalledTimes(1);
    });
    it('stops a waiting attempt without canceling another document’s active conversion', async () => {
        cancelMock.mockResolvedValue(true);
        const detection = Promise.withResolvers<void>();
        let session!: ReturnType<typeof useScanCleanupRunSession>;
        const app = createApp(
            defineComponent({
                setup() {
                    session = useScanCleanupRunSession({
                        active: () => true,
                        beforeRun: () => {},
                        detectionError: ref(''),
                        detectionErrorCode: ref(null),
                        detectionPending: computed(() => true),
                        documentSettingsReady: computed(() => true),
                        detectionStatus: computed(() => null),
                        documentRevision: computed(() => 'r1'),
                        ownerId: 'one',
                        previewTotalPages: () => 1,
                        resolveConversionEvidence: () => ({
                            pagePlanEvidenceByPage: new Map(),
                            pagePlanEvidenceCount: 0,
                            recommendedOutputModeByPage: new Map(),
                            recommendedOutputModeCount: 0,
                        }),
                        selectionPageNumbers: computed(() => [1]),
                        settings: { ...options, pageOverrides: {} },
                        sourcePath: computed(() => requireDocumentRef('/one.pdf')),
                        totalPages: computed(() => 1),
                        refreshDetection: async () => {},
                        waitForDetectionBeforeRun: () => detection.promise,
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(document.createElement('div'));
        const waiting = session.run();
        try {
            expect(session.waitingForDetection.value).toBe(true);
            const jobId = createJobId('scan-cleanup');
            Object.assign(scanCleanupRun, {
                activeJobId: jobId,
                ownerId: 'one',
                ownerDocumentRef: '/one.pdf',
                ownerDocumentRevision: 'r1',
                inFlight: true,
                jobState: {
                    jobId,
                    updatedAtMs: createEpochMs(),
                    status: 'running',
                    progress: { stage: 'rendering', completedUnits: 1, totalUnits: 1, percent: 100, completedPageNumbers: [1] },
                },
            });
            expect(session.processedPages.value).toEqual(new Set([1]));
            scanCleanupRun.ownerDocumentRevision = 'old';
            expect(session.processedPages.value.size).toBe(0);
            Object.assign(scanCleanupRun, {
                activeJobId: createJobId('scan-cleanup'),
                ownerId: 'two',
                ownerDocumentRevision: 'r2',
                ownerDocumentRef: '/two.pdf',
                inFlight: true,
            });
            await session.cancel();
            expect(cancelMock).not.toHaveBeenCalled();
        } finally {
            detection.resolve();
            await waiting;
            Object.assign(scanCleanupRun, {
                activeJobId: null,
                ownerId: null,
                jobState: null,
                ownerDocumentRevision: null,
                ownerDocumentRef: null,
                inFlight: false,
            });
            app.unmount();
        }
    });
    it('reports a run that waited for detection while another document started its own', async () => {
        const detection = Promise.withResolvers<void>();
        const detected = ref(false);
        let session!: ReturnType<typeof useScanCleanupRunSession>;
        const app = createApp(
            defineComponent({
                setup() {
                    session = useScanCleanupRunSession({
                        active: () => true,
                        beforeRun: () => {},
                        detectionError: ref(''),
                        detectionErrorCode: ref(null),
                        detectionPending: computed(() => !detected.value),
                        documentSettingsReady: computed(() => true),
                        detectionStatus: computed(() => (detected.value ? 'completed' : null)),
                        detectionEvidenceComplete: computed(() => true),
                        documentRevision: computed(() => 'r1'),
                        ownerId: 'waiting',
                        previewTotalPages: () => 1,
                        resolveConversionEvidence: () => ({
                            pagePlanEvidenceByPage: new Map(),
                            pagePlanEvidenceCount: 1,
                            recommendedOutputModeByPage: new Map(),
                            recommendedOutputModeCount: 1,
                        }),
                        selectionPageNumbers: computed(() => [1]),
                        settings: { ...options, pageAlignment: 'center', pageOverrides: {} },
                        sourcePath: computed(() => requireDocumentRef('/waiting.pdf')),
                        totalPages: computed(() => 1),
                        refreshDetection: async () => {},
                        waitForDetectionBeforeRun: () => detection.promise,
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(document.createElement('div'));
        try {
            const waiting = session.run();
            expect(session.waitingForDetection.value).toBe(true);
            Object.assign(scanCleanupRun, {
                activeJobId: createJobId('scan-cleanup'),
                ownerId: 'other',
                ownerDocumentRevision: 'r2',
                ownerDocumentRef: '/other.pdf',
                inFlight: true,
            });
            detected.value = true;
            detection.resolve();
            await waiting;
            expect(session.error.value).toContain('scanCleanup.runDisabled.otherDocumentRunning');
        } finally {
            Object.assign(scanCleanupRun, {
                activeJobId: null,
                ownerId: null,
                jobState: null,
                ownerDocumentRevision: null,
                ownerDocumentRef: null,
                inFlight: false,
            });
            app.unmount();
        }
    });

    it('drops a failed run’s error once its document has changed', () => {
        setScanCleanupRunError('one', 'failed', 'internal', '/one.pdf', 'old');
        expect(getScanCleanupRunError('one', '/one.pdf', 'old')).toBe('failed');
        expect(getScanCleanupRunError('two', '/one.pdf', 'old')).toBe('failed');
        expect(getScanCleanupRunError('one', '/one.pdf', 'new')).toBe('');
    });
});
