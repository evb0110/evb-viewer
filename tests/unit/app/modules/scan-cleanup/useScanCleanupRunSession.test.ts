// @vitest-environment happy-dom

import {computed, createApp, ref} from 'vue';
import {expect, it, onTestFinished, vi} from 'vitest';
import {useScanCleanupRunSession} from '@app/modules/scan-cleanup/composables/useScanCleanupRunSession';
import {installScanCleanupRunCoordinator} from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';
import {requireDocumentRef} from '@contracts/documentRef';
import {FULL_SCAN_CLEANUP_SUPPORT} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {DEFAULT_SCAN_CLEANUP_PREFERENCES} from '@contracts/scan-cleanup/scanCleanupSettings';
import type {TTranslateFn} from '@i18n-app';

const {start} = vi.hoisted(() => ({start: vi.fn()}));

vi.mock('@app/utils/getScanCleanupCapability', () => ({
    getScanCleanupCapability: () => ({
        getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
        onJobState: () => () => undefined,
        start,
    }),
}));

it('retires queued cleanup without a failure toast when its workspace unmounts during analysis', async () => {
    const t: TTranslateFn = (key, ...args) => (args.length === 0 ? key : `${key}:${JSON.stringify(args[0])}`);
    vi.stubGlobal('useTypedI18n', () => ({t}));
    const toastAdd = vi.fn();
    const disposeCoordinator = installScanCleanupRunCoordinator({
        openGeneratedPdf: async () => false,
        createCompletedOutputSaveAs: () => async () => undefined,
        t,
        locale: () => 'en',
        toast: {add: toastAdd},
    });
    onTestFinished(() => {
        disposeCoordinator();
        vi.unstubAllGlobals();
    });

    const detection = Promise.withResolvers<void>();
    const detectionStatus = ref<'failed' | null>(null);
    let runSession!: ReturnType<typeof useScanCleanupRunSession>;
    const app = createApp({
        setup() {
            runSession = useScanCleanupRunSession({
                active: () => true,
                beforeRun: () => undefined,
                detectionError: computed(() => (detectionStatus.value ? 'Analysis was disposed' : '')),
                detectionErrorCode: computed(() => (detectionStatus.value ? 'internal' : null)),
                detectionPending: computed(() => detectionStatus.value === null),
                detectionStatus: computed(() => detectionStatus.value),
                documentSettingsReady: computed(() => true),
                documentRevision: computed(() => 'revision-1'),
                ownerId: 'queued-cleanup-owner',
                placementAnchorsByPage: computed(() => new Map()),
                previewTotalPages: () => 1,
                resolveConversionEvidence: () => ({
                    pagePlanEvidenceByPage: new Map(),
                    pagePlanEvidenceCount: 0,
                    recommendedOutputModeByPage: new Map(),
                    recommendedOutputModeCount: 0,
                }),
                selectionPageNumbers: computed(() => []),
                settings: {
                    ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
                    outputMode: 'auto',
                    pageOverrides: {},
                },
                sourcePath: computed(() => requireDocumentRef('/tmp/queued-cleanup.pdf')),
                totalPages: computed(() => 1),
                refreshDetection: async () => undefined,
                waitForDetectionBeforeRun: () => detection.promise,
            });
            return () => null;
        },
    });
    app.mount(document.createElement('div'));
    const attempt = runSession.run();
    try {
        expect(runSession.waitingForDetection.value).toBe(true);
        expect(runSession.isRunning.value).toBe(true);
    } finally {
        app.unmount();
        // Settle the old workspace's analysis only after Done unmounts it.
        detectionStatus.value = 'failed';
        detection.resolve();
        await attempt;
    }

    expect(runSession.isRunning.value).toBe(false);
    expect(toastAdd).not.toHaveBeenCalled();
    expect(runSession.error.value).toBe('');
    expect(start).not.toHaveBeenCalled();
});
