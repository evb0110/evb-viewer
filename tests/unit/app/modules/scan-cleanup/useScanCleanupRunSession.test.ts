// @vitest-environment happy-dom

import { computed, createApp, nextTick, ref } from 'vue';
import { beforeEach, expect, it, onTestFinished, vi } from 'vitest';
import { useScanCleanupRunSession } from '@app/modules/scan-cleanup/composables/useScanCleanupRunSession';
import { installScanCleanupRunCoordinator, scanCleanupRun } from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';
import { resolveScanCleanupOwnerTabId } from '@app/modules/workspace-shell/composables/scanCleanupOutputTab';
import { recoverScanCleanupWorkspaceForDocument } from '@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { cast } from '@tests/helpers/cast';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireJobId } from '@contracts/shared';
import { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import { DEFAULT_SCAN_CLEANUP_PREFERENCES } from '@contracts/scan-cleanup/scanCleanupSettings';
import type { TTranslateFn } from '@i18n-app';

const { cancel, start } = vi.hoisted(() => ({ cancel: vi.fn(), start: vi.fn() }));

beforeEach(() => {
    cancel.mockReset();
    start.mockReset();
});

vi.mock('@app/utils/getScanCleanupCapability', () => ({
    getScanCleanupCapability: () => ({
        cancel,
        getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
        onJobState: () => () => undefined,
        start,
    }),
}));

function runSessionOptions(ownerId: string): Parameters<typeof useScanCleanupRunSession>[0] {
    return {
        active: () => true,
        beforeRun: () => undefined,
        detectionError: computed(() => ''),
        detectionErrorCode: computed(() => null),
        detectionPending: computed(() => false),
        detectionStatus: computed(() => 'completed' as const),
        documentSettingsReady: computed(() => true),
        documentRevision: computed(() => 'revision-1'),
        ownerId,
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
            layoutMode: 'auto',
            outputMode: 'auto',
            pageOverrides: {},
        },
        sourcePath: computed(() => requireDocumentRef(`/tmp/${ownerId}.pdf`)),
        totalPages: computed(() => 1),
        refreshDetection: async () => undefined,
        waitForDetectionBeforeRun: async () => undefined,
    };
}

it("offers Show and Cancel for another document's run instead of a dead end", async () => {
    const t: TTranslateFn = (key, ...args) => (args.length === 0 ? key : `${key}:${JSON.stringify(args[0])}`);
    vi.stubGlobal('useTypedI18n', () => ({ t }));
    const openScanCleanupForDocument = vi.fn(() => true);
    const disposeCoordinator = installScanCleanupRunCoordinator({
        openGeneratedPdf: async () => false,
        createCompletedOutputSaveAs: () => async () => undefined,
        openScanCleanupForDocument,
        describeDocument: (documentRef) => (documentRef === '/tmp/ledger-working-copy.pdf' ? 'Ledger 1898.pdf' : null),
        t,
        locale: () => 'en',
        toast: { add: vi.fn() },
    });
    const jobId = requireJobId('other-document-job');
    Object.assign(scanCleanupRun, {
        activeJobId: jobId,
        inFlight: true,
        ownerDocumentRef: '/tmp/ledger-working-copy.pdf',
        ownerDocumentRevision: 'ledger-revision',
        ownerId: 'ledger-owner',
    });
    onTestFinished(() => {
        Object.assign(scanCleanupRun, {
            activeJobId: null,
            inFlight: false,
            jobState: null,
            ownerDocumentRef: null,
            ownerDocumentRevision: null,
            ownerId: null,
        });
        disposeCoordinator();
        vi.unstubAllGlobals();
    });
    let runSession!: ReturnType<typeof useScanCleanupRunSession>;
    const app = createApp({
        setup() {
            runSession = useScanCleanupRunSession(runSessionOptions('reader-owner'));
            return () => null;
        },
    });
    app.mount(document.createElement('div'));
    onTestFinished(() => app.unmount());

    expect(runSession.canRun.value).toBe(false);
    expect(runSession.isRunning.value).toBe(false);
    expect(runSession.otherDocumentRun.value).toEqual({
        documentName: 'Ledger 1898.pdf',
        canceling: false,
        finishing: false,
        cancelable: true,
        showable: true,
    });

    runSession.showOtherDocumentRun();
    expect(openScanCleanupForDocument).toHaveBeenCalledWith('/tmp/ledger-working-copy.pdf', 'ledger-owner');

    cancel.mockResolvedValueOnce(true);
    await runSession.cancelOtherDocumentRun();
    expect(cancel).toHaveBeenCalledWith(jobId, { ownerId: 'ledger-owner', documentRevision: 'ledger-revision' });
    expect(runSession.otherDocumentRun.value?.canceling).toBe(true);
    // A second press while canceling asks nothing more.
    await runSession.cancelOtherDocumentRun();
    expect(cancel).toHaveBeenCalledOnce();

    Object.assign(scanCleanupRun, { activeJobId: null, inFlight: false });
    await nextTick();
    expect(runSession.otherDocumentRun.value).toBeNull();
});

it('activates the owning linked view on Show and hides Show when the owning view closes while keeping Cancel available', async () => {
    const t: TTranslateFn = (key, ...args) => (args.length === 0 ? key : `${key}:${JSON.stringify(args[0])}`);
    vi.stubGlobal('useTypedI18n', () => ({ t }));
    const workingCopyPath = '/tmp/split-book-working-copy.pdf';
    const firstViewState = ref<{ surfaceMode: 'reader' | 'scan-cleanup'; scanCleanup?: { ownerId: string } }>({
        surfaceMode: 'reader',
    });
    const secondViewState = ref<{ surfaceMode: 'reader' | 'scan-cleanup'; scanCleanup?: { ownerId: string } }>({
        surfaceMode: 'scan-cleanup',
        scanCleanup: { ownerId: 'second-view-owner' },
    });
    const sharedSession = cast<IWorkspaceDocumentController>({
        snapshot: ref({
            identity: {
                documentInstanceId: 'split-doc',
                documentRef: workingCopyPath,
                workingCopyPath,
                originalPath: '/docs/split-book.pdf',
                fileName: 'split-book.pdf',
            },
        }),
        getView: (tabId: string) => {
            const viewState = tabId === 'tab-1' ? firstViewState : tabId === 'tab-2' ? secondViewState : null;
            return viewState
                ? {
                      viewState,
                      applyViewState: (next: typeof firstViewState.value) => {
                          viewState.value = next;
                      },
                  }
                : null;
        },
    });
    const documentSessionsByTabId = ref<Record<string, IWorkspaceDocumentController>>({
        'tab-1': sharedSession,
        'tab-2': sharedSession,
    });
    const activateTab = vi.fn();
    const disposeCoordinator = installScanCleanupRunCoordinator({
        openGeneratedPdf: async () => false,
        createCompletedOutputSaveAs: () => async () => undefined,
        hasScanCleanupOwner: (documentRef, ownerId) =>
            resolveScanCleanupOwnerTabId(documentRef, documentSessionsByTabId.value, ownerId) !== null,
        openScanCleanupForDocument: (documentRef, ownerId) =>
            recoverScanCleanupWorkspaceForDocument(documentRef, documentSessionsByTabId.value, activateTab, ownerId),
        describeDocument: () => 'split-book.pdf',
        t,
        locale: () => 'en',
        toast: { add: vi.fn() },
    });
    const jobId = requireJobId('linked-view-job');
    Object.assign(scanCleanupRun, {
        activeJobId: jobId,
        inFlight: true,
        ownerDocumentRef: workingCopyPath,
        ownerDocumentRevision: 'split-revision',
        ownerId: 'second-view-owner',
    });
    onTestFinished(() => {
        Object.assign(scanCleanupRun, {
            activeJobId: null,
            inFlight: false,
            jobState: null,
            ownerDocumentRef: null,
            ownerDocumentRevision: null,
            ownerId: null,
        });
        disposeCoordinator();
        vi.unstubAllGlobals();
    });

    let runSession!: ReturnType<typeof useScanCleanupRunSession>;
    const app = createApp({
        setup() {
            runSession = useScanCleanupRunSession(runSessionOptions('other-doc-owner'));
            return () => null;
        },
    });
    app.mount(document.createElement('div'));
    onTestFinished(() => app.unmount());

    expect(runSession.otherDocumentRun.value).toMatchObject({
        documentName: 'split-book.pdf',
        cancelable: true,
        showable: true,
    });
    runSession.showOtherDocumentRun();
    expect(activateTab).toHaveBeenCalledWith('tab-2');
    expect(activateTab).not.toHaveBeenCalledWith('tab-1');

    // Closing the owning view removes Show even while the first linked view remains open,
    // while Cancel stays available for the still-running job.
    documentSessionsByTabId.value = { 'tab-1': sharedSession };
    await nextTick();
    expect(runSession.otherDocumentRun.value).toMatchObject({
        documentName: 'split-book.pdf',
        cancelable: true,
        showable: false,
    });
    activateTab.mockClear();
    runSession.showOtherDocumentRun();
    expect(activateTab).not.toHaveBeenCalled();

    cancel.mockResolvedValueOnce(true);
    await runSession.cancelOtherDocumentRun();
    expect(cancel).toHaveBeenCalledWith(jobId, { ownerId: 'second-view-owner', documentRevision: 'split-revision' });
});

it('treats completed handoff as finishing and non-cancelable for owner and other session', async () => {
    const t: TTranslateFn = (key, ...args) => (args.length === 0 ? key : `${key}:${JSON.stringify(args[0])}`);
    vi.stubGlobal('useTypedI18n', () => ({ t }));
    const disposeCoordinator = installScanCleanupRunCoordinator({
        openGeneratedPdf: async () => false,
        createCompletedOutputSaveAs: () => async () => undefined,
        describeDocument: () => 'Ledger 1898.pdf',
        t,
        locale: () => 'en',
        toast: { add: vi.fn() },
    });
    const jobId = requireJobId('completed-handoff-job');
    Object.assign(scanCleanupRun, {
        activeJobId: jobId,
        inFlight: true,
        jobState: {
            jobId,
            status: 'completed',
            sourcePdfPath: '/tmp/ledger-working-copy.pdf',
            outputPdfPath: '/tmp/ledger-cleaned.pdf',
            startedAtMs: 0,
            completedAtMs: 1,
            processedPages: 1,
            totalPages: 1,
            skippedPages: 0,
            warnings: [],
        },
        ownerDocumentRef: '/tmp/ledger-working-copy.pdf',
        ownerDocumentRevision: 'ledger-revision',
        ownerId: 'ledger-owner',
    });
    onTestFinished(() => {
        Object.assign(scanCleanupRun, {
            activeJobId: null,
            inFlight: false,
            jobState: null,
            ownerDocumentRef: null,
            ownerDocumentRevision: null,
            ownerId: null,
        });
        disposeCoordinator();
        vi.unstubAllGlobals();
    });

    let runSession!: ReturnType<typeof useScanCleanupRunSession>;
    let ownerSession!: ReturnType<typeof useScanCleanupRunSession>;
    const app = createApp({
        setup() {
            runSession = useScanCleanupRunSession(runSessionOptions('reader-owner'));
            ownerSession = useScanCleanupRunSession(runSessionOptions('ledger-owner'));
            return () => null;
        },
    });
    app.mount(document.createElement('div'));
    onTestFinished(() => app.unmount());

    expect(ownerSession.isRunning.value).toBe(true);
    expect(ownerSession.finishing.value).toBe(true);
    expect(ownerSession.cancelStatusText.value).toBe('scanCleanup.cancelFinishing');
    await ownerSession.cancel();
    expect(cancel).not.toHaveBeenCalled();
    expect(ownerSession.cancelRequested.value).toBe(false);

    expect(runSession.otherDocumentRun.value).toMatchObject({
        documentName: 'Ledger 1898.pdf',
        finishing: true,
        cancelable: false,
        canceling: false,
    });

    await runSession.cancelOtherDocumentRun();
    expect(cancel).not.toHaveBeenCalled();
    expect(runSession.otherDocumentRun.value?.canceling).toBe(false);

    // Once the handoff finishes, activeJobId and inFlight clear while the
    // coordinator retains the completed snapshot; the owner session must no
    // longer report finishing or leak cancelFinishing onto idle/analysis UI.
    scanCleanupRun.activeJobId = null;
    scanCleanupRun.inFlight = false;
    expect(ownerSession.isRunning.value).toBe(false);
    expect(ownerSession.finishing.value).toBe(false);
    expect(ownerSession.cancelRequested.value).toBe(false);
    expect(ownerSession.cancelStatusText.value).toBe('');
    expect(ownerSession.jobProgress.value).toBeNull();
    expect(runSession.otherDocumentRun.value).toBeNull();
});

it('retires queued cleanup without a failure toast when its workspace unmounts during analysis', async () => {
    const t: TTranslateFn = (key, ...args) => (args.length === 0 ? key : `${key}:${JSON.stringify(args[0])}`);
    vi.stubGlobal('useTypedI18n', () => ({ t }));
    const toastAdd = vi.fn();
    const disposeCoordinator = installScanCleanupRunCoordinator({
        openGeneratedPdf: async () => false,
        createCompletedOutputSaveAs: () => async () => undefined,
        t,
        locale: () => 'en',
        toast: { add: toastAdd },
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
                    layoutMode: 'auto',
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
