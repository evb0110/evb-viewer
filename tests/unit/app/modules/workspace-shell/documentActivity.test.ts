// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, h, nextTick, ref, shallowRef, type App, type Ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { EMPTY_SOURCE_CAPABILITIES } from '@app/modules/workspace-shell/document-sessions/useDocumentSourceSession';
import {
    createDocumentContext,
    provideDocumentContextRegistry,
    useOptionalDocumentContextRegistry,
} from '@app/modules/workspace-shell/documentContext';
import {
    createBlockingCloseToastOptions,
    describeBlockingActivity,
    describeDjvuConversionActivity,
    describeOptimizeActivity,
    describePrintPreparationActivity,
    describeSharePdfActivity,
    hasBlockingCloseActivity,
    hasRunningDocumentActivity,
    isTabSessionBusy,
    syncBlockingCloseToast,
    type IDocumentActivity,
} from '@app/modules/workspace-shell/documentActivity';
import type { IOptimizedPdfCandidateSession } from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';
import type { IPdfOptimizeDialogNotice } from '@app/modules/workspace-shell/composables/useDocumentWorkspaceOptimizeDialog';
import type { IPdfOptimizeProgress } from '@contracts/electronApiDocuments';
import type { TTranslateFn } from '@i18n-app';
import * as pageOpsHandlers from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import * as workspaceExport from '@app/modules/workspace-shell/composables/useWorkspaceExport';
import { scanCleanupRun } from '@app/modules/scan-cleanup/public/runtime';
import type * as TWorkspaceDocumentDriverModule from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';
import type * as TUseDjvuModule from '@app/composables/useDjvu';
import { createDefaultWorkspaceViewerCapabilities } from '@app/types/workspaceExpose';
import { cast } from '@tests/helpers/cast';

// Every key reads back with its parameters, plural ones included.
vi.mock('@app/composables/useTypedI18n', async () => {
    const { ref: vueRef } = await import('vue');
    return {
        useTypedI18n: () => ({
            t: (key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`),
            locale: vueRef('en'),
        }),
    };
});
// The DjVu conversion's state, as the converter reports it.
const djvuConversion = vi.hoisted(() => ({ converting: null as null | { value: boolean } }));
vi.mock('@app/composables/useDjvu', async (importOriginal) => {
    const actual = await importOriginal<typeof TUseDjvuModule>();
    const { ref: vueRef, computed: vueComputed } = await import('vue');
    return {
        ...actual,
        useDjvu: (...args: Parameters<typeof actual.useDjvu>) => {
            const djvu = actual.useDjvu(...args);
            const converting = vueRef(false);
            djvuConversion.converting = converting;
            return {
                ...djvu,
                conversionState: vueComputed(() => ({
                    ...djvu.conversionState.value,
                    isConverting: converting.value,
                    phase: converting.value ? ('converting' as const) : null,
                    percent: converting.value ? 40 : 0,
                })),
            };
        },
    };
});
vi.mock('@app/modules/workspace-shell/viewers/workspaceDocumentDriver', async (importOriginal) => {
    const actual = await importOriginal<typeof TWorkspaceDocumentDriverModule>();
    return {
        ...actual,
        useWorkspaceDocumentDriver: (options: Parameters<typeof actual.useWorkspaceDocumentDriver>[0]) => ({
            ...actual.useWorkspaceDocumentDriver(options),
            activeDocumentDriver: computed(() =>
                cast<TWorkspaceDocumentDriverModule.IWorkspaceDocumentDriver>({
                    id: 'pdf',
                    source: { kind: 'pdf', path: '/tmp/activity.pdf' },
                    view: { defaultSourceCapabilities: { ...EMPTY_SOURCE_CAPABILITIES, pageEdits: true } },
                    capabilities: createDefaultWorkspaceViewerCapabilities(),
                    operations: { export: { imageTarget: null, multiPageTiffTarget: null }, print: { path: null } },
                }),
            ),
        }),
    };
});

type TPageOps = ReturnType<typeof pageOpsHandlers.usePageOpsHandlers>;

/** The page operation owner's state, as the page-operation runtime reports it. */
interface IPageOperationOwnerState {
    inProgress: Ref<boolean>;
    progress: TPageOps['pageOpBatchProgress'];
    operation: TPageOps['pageOperationPresentation'];
    canCancel: Ref<boolean>;
    cancelState: TPageOps['pageOperationCancelState'];
    lastOutcome: TPageOps['lastPageOperationOutcome'];
    cancel: ReturnType<typeof vi.fn>;
}

const WORKING_COPY = requireDocumentRef('/managed/activity.pdf');

describe('the document activity projection', () => {
    let context!: ReturnType<typeof createDocumentContext>;
    let pageOperation!: IPageOperationOwnerState;
    let runningExport!: Ref<workspaceExport.IWorkspaceRunningExport | null>;
    let toastAdd!: ReturnType<typeof vi.fn>;
    let app!: App;
    let host!: HTMLElement;

    beforeEach(() => {
        const nuxtState = new Map<string, unknown>();
        toastAdd = vi.fn();
        vi.stubGlobal('useToast', () => ({ add: toastAdd, remove: vi.fn(), update: vi.fn() }));
        vi.stubGlobal('useState', (key: string, initialValue?: () => unknown) => {
            if (!nuxtState.has(key)) {
                nuxtState.set(key, shallowRef(initialValue?.()));
            }
            return nuxtState.get(key);
        });
        vi.stubGlobal('useCookie', (_key: string, options?: { default?: () => unknown }) => shallowRef(options?.default?.() ?? null));
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { analyticsEnabled: false, landingUrl: '', siteUrl: '' } }));
        vi.stubGlobal('useRoute', () => ({ path: '/' }));
        const createPageOpsHandlers = pageOpsHandlers.usePageOpsHandlers;
        vi.spyOn(pageOpsHandlers, 'usePageOpsHandlers').mockImplementation((deps) => {
            const real = createPageOpsHandlers(deps);
            pageOperation = {
                inProgress: ref(false),
                progress: ref(null),
                operation: ref(null),
                canCancel: ref(true),
                cancelState: ref('idle'),
                lastOutcome: ref(null),
                cancel: vi.fn(async () => undefined),
            };
            return cast<TPageOps>({
                ...real,
                isPageOperationInProgress: pageOperation.inProgress,
                pageOpBatchProgress: pageOperation.progress,
                pageOperationPresentation: pageOperation.operation,
                canCancelPageOperation: pageOperation.canCancel,
                pageOperationCancelState: pageOperation.cancelState,
                lastPageOperationOutcome: pageOperation.lastOutcome,
                cancelActivePageOperation: pageOperation.cancel,
            });
        });
        const createExport = workspaceExport.useWorkspaceExport;
        vi.spyOn(workspaceExport, 'useWorkspaceExport').mockImplementation((deps) => {
            const real = createExport(deps);
            runningExport = real.runningExport;
            return real;
        });
        const controller = createWorkspaceDocumentController({ tabId: 'activity' });
        controller.commitFile({
            workingCopyPath: WORKING_COPY,
            originalPath: requireDocumentRef('/documents/activity.pdf'),
            isDjvu: false,
            revisionInfo: {
                version: 1,
                token: requireDocumentRevisionToken('revision-1'),
                documentRef: WORKING_COPY,
                authority: 'browser-document-store',
                contentRevision: 1,
                mintedAt: requireEpochMs(1),
            },
        });
        app = createApp({
            setup() {
                context = createDocumentContext({ controller });
                return () => null;
            },
        });
        host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
    });

    afterEach(() => {
        app.unmount();
        host.remove();
        Object.assign(scanCleanupRun, { inFlight: false, ownerDocumentRef: null, activeJobId: null, jobState: null });
        vi.useRealTimers();
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('is empty while nothing runs on the document', () => {
        expect(context.file.workingCopyPath.value).toBe(WORKING_COPY);
        expect(context.documentActivity.value).toEqual([]);
    });

    it('describes a running page operation with its count, estimate and Cancel, then ends with it', async () => {
        pageOperation.operation.value = { kind: 'delete', pageCount: 12 };
        pageOperation.inProgress.value = true;
        pageOperation.progress.value = { processed: 3, total: 12, percent: 25, elapsedMs: 1000, estimatedRemainingMs: 42_000 };

        const [activity] = context.documentActivity.value;
        expect(activity).toMatchObject({
            id: 'page-op',
            kind: 'page-op',
            surface: 'chip',
            percent: 25,
        });
        expect(activity!.label).toContain('pageOps.deletePages');
        expect(activity!.detail).toContain('activity.count:{"completed":3,"total":12}');
        expect(activity!.detail).toContain('activity.timeLeft:{"time":"0:42"}');

        activity!.cancel!();
        expect(pageOperation.cancel).toHaveBeenCalledOnce();
        // Canceling cannot be asked twice; Cancel stays disabled in place while the row says what is happening.
        pageOperation.cancelState.value = 'canceling';
        expect(context.documentActivity.value[0]!.cancel).toBeUndefined();
        expect(context.documentActivity.value[0]!.cancelDisabled).toBe(true);
        expect(context.documentActivity.value[0]!.detail).toBe('pageOps.canceling');

        pageOperation.cancelState.value = 'finishing';
        expect(context.documentActivity.value[0]!.cancel).toBeUndefined();
        expect(context.documentActivity.value[0]!.cancelDisabled).toBe(true);
        expect(context.documentActivity.value[0]!.detail).toBe('pageOps.finishing');

        pageOperation.inProgress.value = false;
        expect(context.documentActivity.value).toEqual([]);
    });

    it('shows the elapsed time of a page operation that reports no count', async () => {
        vi.useFakeTimers();
        pageOperation.operation.value = { kind: 'rotate', pageCount: 1, direction: 'cw', rotationDelta: 90 };
        pageOperation.inProgress.value = true;
        await nextTick();
        await vi.advanceTimersByTimeAsync(3_000);
        expect(context.documentActivity.value[0]!.detail).toBe('scanCleanup.activity.elapsed:{"time":"0:03"}');
    });

    it('tells a canceled page operation once it ends, only when the person canceled it', async () => {
        pageOperation.inProgress.value = true;
        await nextTick();
        context.documentActivity.value[0]!.cancel!();
        pageOperation.lastOutcome.value = { status: 'canceled' } as TPageOps['lastPageOperationOutcome']['value'];
        pageOperation.inProgress.value = false;
        await nextTick();
        expect(toastAdd).toHaveBeenCalledExactlyOnceWith({ color: 'neutral', title: 'pageOps.canceled' });

        // An operation canceled by something other than the person's Cancel is not announced.
        pageOperation.inProgress.value = true;
        await nextTick();
        pageOperation.inProgress.value = false;
        await nextTick();
        expect(toastAdd).toHaveBeenCalledOnce();
    });

    it('describes a raster export saving first with disabled Cancel, then rendering with Cancel', () => {
        runningExport.value = { kind: 'images', pageCount: 4, phase: 'saving' };
        expect(context.documentActivity.value).toEqual([
            {
                id: 'raster-export',
                kind: 'raster-export',
                label: 'export.statusImages',
                detail: 'export.savingBeforeExport',
                percent: null,
                cancelDisabled: true,
                surface: 'chip',
            },
        ]);
        runningExport.value = { kind: 'images', pageCount: 4, phase: 'rendering' };
        expect(context.documentActivity.value).toEqual([
            {
                id: 'raster-export',
                kind: 'raster-export',
                label: 'export.statusImages',
                detail: 'export.pageCount:{"count":4}',
                percent: null,
                cancel: expect.any(Function),
                surface: 'chip',
            },
        ]);
        runningExport.value = { kind: 'multipage-tiff', pageCount: 4, phase: 'rendering', progressPercent: 9.6 };
        expect(context.documentActivity.value[0]).toMatchObject({
            label: 'export.statusTiff',
            detail: 'export.pageCount:{"count":4} · activity.percent:{"percent":10}',
            percent: 9.6,
        });

        // Cancel is told once; the row keeps Cancel disabled in place until the export settles.
        context.documentActivity.value[0]!.cancel!();
        expect(runningExport.value).toMatchObject({ phase: 'rendering', canceling: true });
        expect(context.documentActivity.value[0]).toMatchObject({ detail: 'pageOps.canceling', cancelDisabled: true });
        expect(context.documentActivity.value[0]!.cancel).toBeUndefined();

        runningExport.value = { kind: 'multipage-tiff', pageCount: 4, phase: 'committing', progressPercent: 100 };
        expect(context.documentActivity.value[0]).toMatchObject({
            label: 'export.statusTiff',
            detail: 'export.pageCount:{"count":4} · activity.percent:{"percent":100}',
            cancelDisabled: true,
        });
        expect(context.documentActivity.value[0]!.cancel).toBeUndefined();
    });

    it('describes print preparation with Cancel until the system print dialog takes over', () => {
        context.print.isPreparingPrint.value = true;
        expect(context.documentActivity.value).toEqual([
            {
                id: 'print-prep',
                kind: 'print-prep',
                label: 'print.preparing',
                percent: null,
                cancel: expect.any(Function),
                surface: 'chip',
            },
        ]);
        // The print dialog shows its own preparation, so the activity drops off the chip but still blocks close.
        context.print.printDialogOpen.value = true;
        expect(context.documentActivity.value).toEqual([expect.objectContaining({ id: 'print-prep', surface: 'overlay' })]);
        context.print.printDialogOpen.value = false;

        context.documentActivity.value[0]!.cancel!();
        expect(context.print.isPreparingPrint.value).toBe(false);
        expect(context.documentActivity.value).toEqual([]);
    });

    it("describes this document's Scan Cleanup run, never another document's", () => {
        Object.assign(scanCleanupRun, { inFlight: true, ownerDocumentRef: '/managed/other.pdf' });
        expect(context.documentActivity.value).toEqual([]);

        Object.assign(scanCleanupRun, { ownerDocumentRef: WORKING_COPY });
        expect(context.documentActivity.value).toEqual([
            expect.objectContaining({ id: 'scan-cleanup', kind: 'scan-cleanup', label: 'scanCleanup.button', surface: 'chip' }),
        ]);
        expect(context.documentActivity.value[0]!.detail).toBeTruthy();
    });

    it('lists a DjVu conversion for the tab mark only, since the conversion draws its own pane overlay', () => {
        djvuConversion.converting!.value = true;
        expect(context.documentActivity.value).toEqual([
            expect.objectContaining({
                id: 'djvu-convert',
                kind: 'djvu-convert',
                label: 'djvu.overlayConverting',
                percent: 40,
                surface: 'overlay',
                cancel: expect.any(Function),
            }),
        ]);
        expect(
            describeDjvuConversionActivity(
                { isConverting: true, phase: 'opening', percent: 100 },
                vi.fn(),
                cast<TTranslateFn>((key: string) => key),
            ),
        ).toBeNull();
    });

    it('describes a hidden OCR run with Details for the asking view and Cancel while it recognizes', () => {
        context.ocr.progress.value = {
            ...context.ocr.progress.value,
            isRunning: true,
            phase: 'processing',
            processedCount: 7,
            totalPages: 50,
        };
        expect(context.documentActivity.value).toEqual([
            {
                id: 'ocr',
                kind: 'ocr',
                label: 'ocr.button',
                detail: 'activity.count:{"completed":7,"total":50}',
                percent: 14,
                open: expect.any(Function),
                cancel: expect.any(Function),
                surface: 'chip',
                immediate: true,
            },
        ]);
        const view = { openDropdown: vi.fn((_dropdown: 'ocr') => {}) };
        context.documentActivity.value[0]!.open!(view);
        expect(view.openDropdown).toHaveBeenCalledWith('ocr');
    });

    it('describes a DOCX export with the shared Cancel, whichever entry point started it', () => {
        const cancel = vi.spyOn(context.docx, 'cancelDocxExport');
        context.docx.isExportingDocx.value = true;
        expect(context.documentActivity.value).toEqual([
            { id: 'docx-export', kind: 'docx-export', label: 'export.statusDocx', cancel: expect.any(Function), surface: 'chip' },
        ]);
        context.documentActivity.value[0]!.cancel!();
        expect(cancel).toHaveBeenCalledOnce();
        context.docx.isExportingDocx.value = false;
        expect(context.documentActivity.value).toEqual([]);
    });

    it('invokes the DOCX failure callback only on actual export errors, not when the save picker is dismissed', async () => {
        const onFailed = vi.fn();
        const exportDocxSpy = vi.spyOn(context.docx, 'exportDocx');

        // Picker dismissal returns false without setting docxExportError.
        exportDocxSpy.mockImplementationOnce(async () => {
            context.docx.docxExportError.value = null;
            return false;
        });
        await context.docxExport.handleExportDocx(undefined, onFailed);
        expect(onFailed).not.toHaveBeenCalled();

        // Real DOCX export failure sets docxExportError before returning false.
        exportDocxSpy.mockImplementationOnce(async () => {
            context.docx.docxExportError.value = 'errors.ocr.noText';
            return false;
        });
        await context.docxExport.handleExportDocx(undefined, onFailed);
        expect(onFailed).toHaveBeenCalledOnce();
    });

    it('lists concurrent jobs side by side', () => {
        pageOperation.inProgress.value = true;
        runningExport.value = { kind: 'images', pageCount: 2, phase: 'rendering' };
        expect(context.documentActivity.value.map((activity) => activity.kind)).toEqual(['page-op', 'raster-export']);
    });
});

describe('the Optimize activity', () => {
    const t = cast<TTranslateFn>((key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`));

    function createOptimizeOwner() {
        return {
            optimizeDialogOpen: ref(true),
            isOptimizeDialogRunning: ref(false),
            isOptimizeDialogCancelling: ref(false),
            optimizeProgress: ref<IPdfOptimizeProgress | null>(null),
            optimizeCandidate: shallowRef<IOptimizedPdfCandidateSession | null>(null),
            optimizeNotice: shallowRef<IPdfOptimizeDialogNotice | null>(null),
            openOptimizeDialog: vi.fn(() => true),
            handleCancelOptimize: vi.fn(),
        };
    }

    it('shows a run, open or hidden, with its percent, Cancel and Details', () => {
        const owner = createOptimizeOwner();
        expect(describeOptimizeActivity(owner, t)).toBeNull();

        owner.isOptimizeDialogRunning.value = true;
        owner.optimizeDialogOpen.value = false;
        owner.optimizeProgress.value = cast<IPdfOptimizeProgress>({ phase: 'compressingImages', percent: 42.4 });
        const activity = describeOptimizeActivity(owner, t)!;
        expect(activity).toMatchObject({
            id: 'optimize',
            kind: 'optimize',
            label: 'optimizePdf.title',
            detail: 'activity.percent:{"percent":42}',
            percent: 42.4,
            surface: 'chip',
        });
        expect(activity.settled).toBeUndefined();
        expect(hasRunningDocumentActivity([activity])).toBe(true);
        activity.cancel!();
        expect(owner.handleCancelOptimize).toHaveBeenCalledOnce();
        activity.open!({ openDropdown: vi.fn() });
        expect(owner.openOptimizeDialog).toHaveBeenCalledOnce();

        owner.isOptimizeDialogCancelling.value = true;
        const cancelling = describeOptimizeActivity(owner, t)!;
        expect(cancelling.detail).toBe('optimizePdf.cancelling');
        expect(cancelling.cancel).toBeUndefined();
        expect(cancelling.cancelDisabled).toBe(true);
    });

    it('projects a ready copy with Details only (chip suppresses while the dialog is presented)', () => {
        const owner = createOptimizeOwner();
        owner.optimizeCandidate.value = cast<IOptimizedPdfCandidateSession>({ candidate: { candidateId: 'candidate-1' } });
        const activity = describeOptimizeActivity(owner, t)!;
        expect(activity).toMatchObject({
            id: 'optimize',
            label: 'optimizePdf.title',
            detail: 'optimizePdf.ready.title',
            settled: 'success',
            surface: 'chip',
            immediate: true,
        });
        expect(activity.cancel).toBeUndefined();
        expect(hasRunningDocumentActivity([activity])).toBe(false);
        activity.open!({ openDropdown: vi.fn() });
        expect(owner.openOptimizeDialog).toHaveBeenCalledOnce();
    });

    it('says the document changed when the hidden copy went stale', () => {
        const owner = createOptimizeOwner();
        owner.optimizeDialogOpen.value = false;
        owner.optimizeNotice.value = {
            kind: 'documentChanged',
            title: 'optimizePdf.notice.documentChangedTitle',
            message: 'optimizePdf.notice.documentChanged',
            suggestion: null,
            options: null,
        };
        const activity = describeOptimizeActivity(owner, t)!;
        expect(activity).toMatchObject({
            id: 'optimize',
            detail: 'optimizePdf.notice.documentChangedTitle',
            settled: 'warning',
        });
        expect(activity.cancel).toBeUndefined();
        activity.open!({ openDropdown: vi.fn() });
        expect(owner.openOptimizeDialog).toHaveBeenCalledOnce();
    });
});

describe('describeBlockingActivity and hasBlockingCloseActivity', () => {
    const t = cast<TTranslateFn>((key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`));

    function createSessionWithLease(activeKind: 'save' | 'page-operation' | 'history' | 'share-pdf' | null) {
        return {
            operationLease: {
                activeKind: computed(() => activeKind),
                isBusy: computed(() => activeKind !== null),
                isForegroundBusy: computed(() => activeKind !== null),
                runExclusive: vi.fn(),
            },
        };
    }

    it('offers Cancel while preparing a PDF for sharing, including when close is waiting', () => {
        const cancel = vi.fn();
        const activity = describeSharePdfActivity(true, cancel, t)!;
        expect(activity).toMatchObject({ label: 'ocr.progressStage.pdfPrep', surface: 'chip' });
        const blocking = describeBlockingActivity(createSessionWithLease('share-pdf'), [activity], t);
        blocking?.cancel?.();
        expect(cancel).toHaveBeenCalledOnce();
        const handoff = describeSharePdfActivity(true, undefined, t)!;
        expect(handoff).not.toHaveProperty('cancel');
        expect(handoff.cancelDisabled).toBe(true);
        expect(createBlockingCloseToastOptions(handoff, t)).not.toHaveProperty('actions');
        expect(describeSharePdfActivity(false, cancel, t)).toBeNull();
    });

    it('returns the first running activity and ignores settled Optimize rows', () => {
        const cancelExport = vi.fn();
        const settledOptimize: IDocumentActivity = {
            id: 'optimize',
            kind: 'optimize',
            label: 'optimizePdf.title',
            detail: 'optimizePdf.ready.title',
            surface: 'chip',
            settled: 'success',
        };
        const runningRaster: IDocumentActivity = {
            id: 'raster-export',
            kind: 'raster-export',
            label: 'export.statusImages',
            cancel: cancelExport,
            surface: 'chip',
        };

        expect(describeBlockingActivity(createSessionWithLease(null), [settledOptimize], t)).toBeNull();
        expect(hasBlockingCloseActivity([settledOptimize])).toBe(false);

        const blocking = describeBlockingActivity(createSessionWithLease(null), [settledOptimize, runningRaster], t);
        expect(blocking).toBe(runningRaster);
        expect(blocking?.cancel).toBe(cancelExport);
        expect(hasBlockingCloseActivity([settledOptimize, runningRaster])).toBe(true);
    });

    it('prefers the activity matching the active lease turn when concurrent jobs exist', () => {
        const ocr: IDocumentActivity = {
            id: 'ocr',
            kind: 'ocr',
            label: 'ocr.button',
            surface: 'chip',
        };
        const pageOp: IDocumentActivity = {
            id: 'page-op',
            kind: 'page-op',
            label: 'Delete Pages · 12 pages',
            cancel: vi.fn(),
            surface: 'chip',
        };

        expect(describeBlockingActivity(createSessionWithLease('page-operation'), [ocr, pageOp], t)).toBe(pageOp);
    });

    it('falls back to a localized label for operationLease.activeKind when no running activity exists', () => {
        const settledOptimize: IDocumentActivity = {
            id: 'optimize',
            kind: 'optimize',
            label: 'optimizePdf.title',
            detail: 'optimizePdf.ready.title',
            surface: 'chip',
            settled: 'warning',
        };

        expect(describeBlockingActivity(createSessionWithLease('save'), [settledOptimize], t)).toEqual({
            label: 'status.savingChanges',
        });
        expect(describeBlockingActivity(createSessionWithLease('history'), [], t)).toEqual({
            label: 'activity.operationHistory',
        });
        expect(describeBlockingActivity(createSessionWithLease('share-pdf'), [], t)).toEqual({
            label: 'ocr.progressStage.pdfPrep',
        });
        expect(describeBlockingActivity(createSessionWithLease('page-operation'), undefined, t)).toEqual({
            label: 'pageOps.operationInProgress',
        });
    });

    it('selects only actual close blockers when non-blocking jobs run concurrently with raster export or a lease', () => {
        const cancelRaster = vi.fn();
        const optimize: IDocumentActivity = {
            id: 'optimize',
            kind: 'optimize',
            label: 'optimizePdf.title',
            cancel: vi.fn(),
            surface: 'chip',
        };
        const scanCleanup: IDocumentActivity = {
            id: 'scan-cleanup',
            kind: 'scan-cleanup',
            label: 'scanCleanup.button',
            surface: 'chip',
        };
        const raster: IDocumentActivity = {
            id: 'raster-export',
            kind: 'raster-export',
            label: 'export.statusImages',
            cancel: cancelRaster,
            surface: 'chip',
        };

        // Concurrent non-blocking job (listed first) + raster export with idle lease: close waits only on raster export.
        const blockingExport = describeBlockingActivity(createSessionWithLease(null), [optimize, scanCleanup, raster], t);
        expect(blockingExport).toBe(raster);
        expect(blockingExport?.cancel).toBe(cancelRaster);

        // Concurrent non-blocking jobs + lease-holding Save (no activity row): falls back to Save label.
        expect(describeBlockingActivity(createSessionWithLease('save'), [optimize, scanCleanup], t)).toEqual({
            label: 'status.savingChanges',
        });

        // Non-close-blocking activities alone with idle lease return null.
        expect(describeBlockingActivity(createSessionWithLease(null), [optimize, scanCleanup], t)).toBeNull();
    });

    it('treats active exports, OCR, and print preparation as close-blocking activities', () => {
        expect(
            hasBlockingCloseActivity([
                { id: 'optimize', kind: 'optimize', label: 'optimizePdf.title', surface: 'chip' },
                { id: 'scan-cleanup', kind: 'scan-cleanup', label: 'scanCleanup.button', surface: 'chip' },
            ]),
        ).toBe(false);
        expect(
            hasBlockingCloseActivity([{ id: 'raster-export', kind: 'raster-export', label: 'export.statusImages', surface: 'chip' }]),
        ).toBe(true);
        expect(hasBlockingCloseActivity([{ id: 'docx-export', kind: 'docx-export', label: 'export.statusDocx', surface: 'chip' }])).toBe(
            true,
        );
        expect(hasBlockingCloseActivity([{ id: 'ocr', kind: 'ocr', label: 'ocr.button', surface: 'chip' }])).toBe(true);
        const overlayPrint = describePrintPreparationActivity(true, vi.fn(), t, 'overlay')!;
        expect(overlayPrint.surface).toBe('overlay');
        expect(hasBlockingCloseActivity([overlayPrint])).toBe(true);
        expect(describeBlockingActivity(createSessionWithLease(null), [overlayPrint], t)).toBe(overlayPrint);
        expect(
            hasBlockingCloseActivity([
                { id: 'raster-export', kind: 'raster-export', label: 'export.statusImages', surface: 'chip', settled: 'success' },
                { id: 'ocr', kind: 'ocr', label: 'ocr.button', surface: 'chip', settled: 'warning' },
            ]),
        ).toBe(false);
    });

    it('updates the busy toast when a blocking activity gains or loses its Cancel action', async () => {
        const cancelExport = vi.fn();
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'raster-export',
                kind: 'raster-export',
                label: 'Exporting images...',
                detail: 'Saving before export…',
                surface: 'chip',
            },
        ]);
        const update = vi.fn();
        const leaseKind = ref<'save' | null>('save');
        const session = {
            operationLease: {
                activeKind: computed(() => leaseKind.value),
                isBusy: computed(() => leaseKind.value !== null),
                isForegroundBusy: computed(() => leaseKind.value !== null),
                runExclusive: vi.fn(),
            },
        };
        const initial = createBlockingCloseToastOptions(describeBlockingActivity(session, activity.value, t), t);
        expect(initial.title).toBe('status.savingChanges');
        expect(initial.actions).toBeUndefined();

        const stop = syncBlockingCloseToast({ update }, 'busy-1', () => describeBlockingActivity(session, activity.value, t), t);
        try {
            leaseKind.value = null;
            activity.value = [
                {
                    id: 'raster-export',
                    kind: 'raster-export',
                    label: 'Exporting images...',
                    cancel: cancelExport,
                    surface: 'chip',
                },
            ];
            await nextTick();
            expect(update).toHaveBeenLastCalledWith(
                'busy-1',
                expect.objectContaining({
                    title: 'Exporting images...',
                    actions: [
                        expect.objectContaining({ label: 'notifications.cancelBlockingActivity:{"activity":"Exporting images..."}' }),
                    ],
                }),
            );

            activity.value = [
                {
                    id: 'raster-export',
                    kind: 'raster-export',
                    label: 'Exporting images...',
                    detail: 'Canceling…',
                    surface: 'chip',
                },
            ];
            await nextTick();
            expect(update).toHaveBeenLastCalledWith(
                'busy-1',
                expect.objectContaining({
                    title: 'Exporting images...',
                    actions: [],
                }),
            );
        } finally {
            stop();
        }
    });

    it('reuses an ancestor document context registry so AppShellRoot and EditorPanesHost share one map', () => {
        let parentRegistry: ReturnType<typeof provideDocumentContextRegistry> | null = null;
        let childRegistry: ReturnType<typeof provideDocumentContextRegistry> | null = null;
        let optionalRegistry: ReturnType<typeof useOptionalDocumentContextRegistry> = null;
        const Child = {
            setup() {
                optionalRegistry = useOptionalDocumentContextRegistry();
                childRegistry = provideDocumentContextRegistry();
                return () => null;
            },
        };
        const mountHost = document.createElement('div');
        document.body.append(mountHost);
        const testApp = createApp({
            setup() {
                parentRegistry = provideDocumentContextRegistry();
                return () => h(Child);
            },
        });
        testApp.mount(mountHost);
        try {
            expect(parentRegistry).not.toBeNull();
            expect(optionalRegistry).toBe(parentRegistry);
            expect(childRegistry).toBe(parentRegistry);
        } finally {
            testApp.unmount();
            mountHost.remove();
        }
    });

    it('treats mount-held tab views as busy alongside running document activity', () => {
        const isMountHeld = ref(true);
        const session = {
            getView: (tabId: string) =>
                tabId === 'tab-1'
                    ? ({ isMountHeld } as unknown as ReturnType<ReturnType<typeof createWorkspaceDocumentController>['getView']>)
                    : null,
        };
        expect(isTabSessionBusy(session, 'tab-1', [])).toBe(true);
        expect(isTabSessionBusy(session, 'tab-2', [])).toBe(false);

        isMountHeld.value = false;
        expect(isTabSessionBusy(session, 'tab-1', [])).toBe(false);
        expect(
            isTabSessionBusy(session, 'tab-1', [
                { id: 'save-1', kind: 'save', label: 'Saving', surface: 'chip' } satisfies IDocumentActivity,
            ]),
        ).toBe(true);
    });
});
