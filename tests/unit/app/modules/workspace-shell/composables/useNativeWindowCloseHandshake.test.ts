import { describe, expect, it, vi } from 'vitest';
import { ref, shallowRef, type ShallowRef } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IWindowCloseRequest, TWindowCloseDecision, TWindowCloseRequestHandler } from '@contracts/systemPlatformFeature';
import type { TPdfSource } from '@app/types/pdfUi';
import type * as TRecentReadingViewModule from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import { createPdfDocumentSessionSlot, type IPdfSourceJob, type TPdfSourceJobIntent } from '@app/modules/pdf-viewer/public/documentSession';
import { settlePdfSourceJob } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import {
    createWorkspaceDocumentController,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createDocumentJobReleaser } from '@app/modules/workspace-shell/document-sessions/documentJobRelease';
import { useNativeWindowCloseHandshake } from '@app/modules/workspace-shell/composables/useNativeWindowCloseHandshake';
import type { IDocumentActivity, IDocumentActivityHolder } from '@app/modules/workspace-shell/documentActivity';
import {
    bindTestDocumentFrontier,
    createWorkspaceExposeFixture,
    setTestDocumentDirty,
} from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import { cast } from '@tests/helpers/cast';

vi.mock('@app/composables/useRuntimeErrorReports', () => ({ useRuntimeErrorReports: () => ({ reportRuntimeError: vi.fn() }) }));
vi.mock('@app/modules/workspace-shell/document-sessions/recentReadingView', async (importOriginal) => ({
    ...(await importOriginal<typeof TRecentReadingViewModule>()),
    rememberReadingView: vi.fn(async () => undefined),
}));
const toastAdd = vi.hoisted(() => vi.fn((_options?: Record<string, unknown>) => ({ id: 'toast' })));
const toastRemove = vi.hoisted(() => vi.fn());
const toastUpdate = vi.hoisted(() => vi.fn());
vi.stubGlobal('useToast', () => ({
    add: toastAdd,
    remove: toastRemove,
    update: toastUpdate,
}));
vi.stubGlobal('useTypedI18n', () => ({
    t: (key: string, params?: Record<string, unknown>) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`),
}));

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

/**
 * One open document matching `documentContext.ts` + `useWorkspaceSaveService.ts`:
 * - A reader loads each source it is given unless the test holds that read, as a slow disk does.
 * - Save runs inside `controller.operationLease.runExclusive('save', ...)`, calls `jobReleaser.republishForSave()`
 *   before awaiting `slot.running()?.finished`, resolves its durable result before awaiting post-save adoption,
 *   and holds the lease until adoption settles (or is released).
 */
function createDocument(
    options: {
        tabId?: string;
        fileName?: string;
        folder?: string;
        saveFails?: boolean;
    } = {},
) {
    const tabId = options.tabId ?? 'tab-a';
    const fileName = options.fileName ?? 'sample.pdf';
    const controller = createWorkspaceDocumentController({
        tabId,
        assignment: {
            fileName,
            originalPath: requireDocumentRef(`${options.folder ?? '/tmp'}/${fileName}`),
            isDirty: false,
            isDjvu: false,
        },
    });
    const workingCopyPath = shallowRef<unknown>(null);
    const pdfSrc: ShallowRef<TPdfSource | null> = shallowRef(null);
    const slot = createPdfDocumentSessionSlot({ src: pdfSrc });
    const jobs: Array<{
        job: IPdfSourceJob;
        source: TPdfSource | null;
    }> = [];
    let holdsRead = (_job: IPdfSourceJob) => false;
    // The PDF the view can plan a Save from: the last source it finished loading, gone once a newer one starts.
    let loaded: {
        job: IPdfSourceJob;
        source: TPdfSource | null;
    } | null = null;
    const publish = (source: TPdfSource | null, intent: TPdfSourceJobIntent) => {
        pdfSrc.value = source;
        const job = slot.admit(intent);
        jobs.push({
            job,
            source,
        });
        loaded = null;
        if (!holdsRead(job)) {
            setTimeout(() => {
                if (!job.abort.signal.aborted) {
                    settlePdfSourceJob(job, { status: 'presented' });
                    loaded = {
                        job,
                        source,
                    };
                }
            }, 0);
        }
        return job;
    };
    const jobReleaser = createDocumentJobReleaser({
        workingCopyPath,
        pdfSrc,
        publishPdfSource: publish,
        hasView: () => true,
        running: slot.running,
        release: slot.release,
    });
    bindTestDocumentFrontier(controller, { release: jobReleaser.begin });
    setTestDocumentDirty(controller, false);
    workingCopyPath.value = controller.file.value.workingCopyPath;

    const saves: Array<{
        ok: boolean;
        plannedSource: TPdfSource | null;
    }> = [];
    controller.attachWorkspace(
        tabId,
        createWorkspaceExposeFixture({
            handleSave: vi.fn(() => {
                const durable = Promise.withResolvers<boolean>();
                void controller.operationLease
                    .runExclusive('save', async () => {
                        jobReleaser.republishForSave();
                        await slot.running()?.finished;
                        if (!loaded || options.saveFails) {
                            saves.push({
                                ok: false,
                                plannedSource: loaded?.source ?? null,
                            });
                            durable.resolve(false);
                            return;
                        }
                        const plannedSource = loaded.source;
                        setTestDocumentDirty(controller, false);
                        const adoption = publish(new Blob(['saved']), 'adopt').finished;
                        saves.push({
                            ok: true,
                            plannedSource,
                        });
                        durable.resolve(true);
                        await adoption;
                    })
                    .catch(durable.reject);
                return durable.promise;
            }),
        }),
    );

    return {
        tabId,
        controller,
        pdfSrc,
        slot,
        jobReleaser,
        jobs,
        publish,
        saves,
        holdReads: (holds: (job: IPdfSourceJob) => boolean) => {
            holdsRead = holds;
        },
        isLoaded: () => loaded !== null,
        loadedSource: () => loaded?.source ?? null,
    };
}

function listenForWindowClose(
    documents: ReturnType<typeof createDocument> | ReturnType<typeof createDocument>[],
    requestDirtyCloseConfirmation: () => Promise<TWindowCloseDecision> = async () => 'save',
    documentContexts?: ReadonlyMap<IWorkspaceDocumentController, IDocumentActivityHolder>,
) {
    const list = Array.isArray(documents) ? documents : [documents];
    const entries = Object.fromEntries(list.map((doc) => [doc.tabId, doc.controller]));
    let handler: TWindowCloseRequestHandler | null = null;
    useNativeWindowCloseHandshake({
        documentSessionsByTabId: shallowRef(entries),
        documentContexts,
        requestDirtyCloseConfirmation,
        systemCapability: {
            onWindowCloseRequest: (callback) => {
                handler = callback;
                return () => undefined;
            },
        },
    });
    return (requestId = 'close-1') => handler!(cast<IWindowCloseRequest>({ requestId }));
}

describe('native window close', () => {
    async function openDirtyDocument(options: Parameters<typeof createDocument>[0]) {
        const document = createDocument(options);
        document.publish(new Blob(['opened']), 'open');
        await flush();
        setTestDocumentDirty(document.controller, true);
        return document;
    }

    it('saves a dirty whiteboard without asking and asks only about the other documents', async () => {
        const whiteboard = await openDirtyDocument({
            tabId: 'whiteboard',
            fileName: 'Whiteboard 2026-12-20 21.15.pdf',
            folder: '/data/Whiteboards',
        });
        const other = await openDirtyDocument({ tabId: 'other', fileName: 'notes.pdf' });
        const confirm = vi.fn(async (): Promise<TWindowCloseDecision> => 'discard');

        expect(await listenForWindowClose([whiteboard, other], confirm)()).toBe('discard');
        expect(confirm).toHaveBeenCalledTimes(1);
        expect(whiteboard.saves.map((save) => save.ok)).toEqual([true]);
        expect(other.saves).toEqual([]);
    });

    it('closes without asking when only a whiteboard has unsaved strokes', async () => {
        const whiteboard = await openDirtyDocument({
            tabId: 'whiteboard',
            fileName: 'Whiteboard 2026-12-20 21.15.pdf',
            folder: '/data/Whiteboards',
        });
        const confirm = vi.fn(async (): Promise<TWindowCloseDecision> => 'cancel');

        expect(await listenForWindowClose(whiteboard, confirm)()).toBe('save');
        expect(confirm).not.toHaveBeenCalled();
        expect(whiteboard.saves.map((save) => save.ok)).toEqual([true]);
    });

    // An OCR result applied over pending annotation edits publishes a reload that a slow read holds. The window's
    // close ends that read, then its Save plans from the revision on screen and its adoption ends too (#1598, N7).
    it('saves edits that need the PDF after ending a held reload, and ends the Save adoption read', async () => {
        const document = createDocument();
        document.publish(new Blob(['opened']), 'open');
        await flush();
        expect(document.isLoaded()).toBe(true);

        document.holdReads((job) => job.intent === 'reload' || job.intent === 'adopt');
        const ocrSource = new Blob(['recognized']);
        const ocrReload = document.publish(ocrSource, 'reload');
        setTestDocumentDirty(document.controller, true);
        document.holdReads((job) => job.intent === 'adopt');

        const decision = await listenForWindowClose(document)();

        expect(await ocrReload.finished).toEqual({ status: 'released' });
        expect(document.saves).toEqual([
            {
                ok: true,
                plannedSource: ocrSource,
            },
        ]);
        expect(decision).toBe('save');
        const adoption = document.jobs.find((entry) => entry.job.intent === 'adopt');
        expect(await adoption?.job.finished).toEqual({ status: 'released' });
        expect(document.controller.snapshot.value.dirty).toBe(false);

        // The close ended its release: a read the document starts afterwards is not ended.
        document.holdReads(() => true);
        const later = document.publish(new Blob(['later']), 'reload');
        await flush();
        expect(later.abort.signal.aborted).toBe(false);
    });

    // A Save that fails keeps the window: the revision it showed again stays on screen, published once.
    it('keeps the window after a failed Save with its released revision published once', async () => {
        const document = createDocument({ saveFails: true });
        document.publish(new Blob(['opened']), 'open');
        await flush();
        document.holdReads((job) => job.intent === 'reload');
        const ocrSource = new Blob(['recognized']);
        document.publish(ocrSource, 'reload');
        setTestDocumentDirty(document.controller, true);
        document.holdReads(() => false);

        expect(await listenForWindowClose(document)()).toBe('cancel');
        await flush();
        expect(document.saves).toEqual([
            {
                ok: false,
                plannedSource: ocrSource,
            },
        ]);

        expect(document.jobs.map((entry) => entry.job.intent)).toEqual(['open', 'reload', 'reload']);
        expect(document.isLoaded()).toBe(true);
        expect(document.controller.snapshot.value.dirty).toBe(true);
        document.holdReads(() => true);
        const later = document.publish(new Blob(['later']), 'reload');
        await flush();
        expect(later.abort.signal.aborted).toBe(false);
    });

    // Regression for lease-window race: while the dirty-close dialog is open, a background ocr-apply acquires
    // operationLease and publishes a new pdfSrc after the user confirms Save (before Save acquires the lease).
    // Because republishForSave() runs inside Save's own lease turn, Save plans from that latest OCR revision.
    it('saves from a new OCR revision published after confirmation while Save waits for operationLease', async () => {
        const document = createDocument();
        document.publish(new Blob(['opened']), 'open');
        await flush();
        setTestDocumentDirty(document.controller, true);

        const ocrInLease = Promise.withResolvers<undefined>();
        const releaseOcrPublish = Promise.withResolvers<undefined>();
        const lateOcrSource = new Blob(['recognized-during-close']);
        let ocrJob: IPdfSourceJob | null = null;

        const close = listenForWindowClose(document, async () => {
            // Background OCR acquires operationLease while the confirmation dialog is up and
            // publishes its new pdfSrc only after confirmation returns 'save'.
            void document.controller.operationLease.runExclusive('ocr-apply', async () => {
                ocrInLease.resolve(undefined);
                await releaseOcrPublish.promise;
                ocrJob = document.publish(lateOcrSource, 'reload');
                await ocrJob.finished;
            });
            await ocrInLease.promise;
            return 'save';
        });

        document.holdReads((job) => job.intent === 'adopt');
        const decisionPromise = close();
        await ocrInLease.promise;
        await flush();
        // Save is now queued behind ocr-apply on operationLease; let OCR publish and release.
        releaseOcrPublish.resolve(undefined);

        const decision = await decisionPromise;

        expect(decision).toBe('save');
        expect(await ocrJob!.finished).toEqual({ status: 'released' });
        expect(document.saves).toEqual([
            {
                ok: true,
                plannedSource: lateOcrSource,
            },
        ]);
        const adoption = document.jobs.find((entry) => entry.job.intent === 'adopt');
        expect(await adoption?.job.finished).toEqual({ status: 'released' });
    });

    it.each<TWindowCloseDecision>(['cancel', 'discard'])(
        'handles %s without saving, cleans up watchers, and republishes released jobs once',
        async (choice) => {
            const document = createDocument();
            document.publish(new Blob(['opened']), 'open');
            await flush();
            document.holdReads((job) => job.intent === 'reload');
            const ocrReload = document.publish(new Blob(['recognized']), 'reload');
            setTestDocumentDirty(document.controller, true);
            document.holdReads(() => false);

            const decision = await listenForWindowClose(document, async () => choice)();
            await flush();

            expect(decision).toBe(choice);
            expect(await ocrReload.finished).toEqual({ status: 'released' });
            expect(document.saves).toEqual([]);
            expect(document.jobs.map((entry) => entry.job.intent)).toEqual(['open', 'reload', 'reload']);
            expect(document.isLoaded()).toBe(true);

            document.holdReads(() => true);
            const later = document.publish(new Blob(['later']), 'reload');
            await flush();
            expect(later.abort.signal.aborted).toBe(false);
        },
    );

    it('recovers Tab 1 saved revision once and does not double-publish Tab 2 on partial multi-tab Save failure', async () => {
        const tab1 = createDocument({
            tabId: 'tab-1',
            fileName: 'first.pdf',
        });
        const tab2 = createDocument({
            tabId: 'tab-2',
            fileName: 'second.pdf',
            saveFails: true,
        });
        tab1.publish(new Blob(['open-1']), 'open');
        tab2.publish(new Blob(['open-2']), 'open');
        await flush();

        tab1.holdReads((job) => job.intent === 'reload' || job.intent === 'adopt');
        tab2.holdReads((job) => job.intent === 'reload');
        tab1.publish(new Blob(['ocr-1']), 'reload');
        tab2.publish(new Blob(['ocr-2']), 'reload');
        setTestDocumentDirty(tab1.controller, true);
        setTestDocumentDirty(tab2.controller, true);
        tab1.holdReads((job) => job.intent === 'adopt');
        tab2.holdReads(() => false);

        const decision = await listenForWindowClose([tab1, tab2])();
        await flush();

        expect(decision).toBe('cancel');
        expect(tab1.saves.map((entry) => entry.ok)).toEqual([true]);
        expect(tab2.saves.map((entry) => entry.ok)).toEqual([false]);
        // Tab 1: open -> released ocr reload -> save reload -> released adopt -> finally reload (once).
        expect(tab1.jobs.map((entry) => entry.job.intent)).toEqual(['open', 'reload', 'reload', 'adopt', 'reload']);
        // Tab 2: open -> released ocr reload -> save reload (once; finally does not double-publish).
        expect(tab2.jobs.map((entry) => entry.job.intent)).toEqual(['open', 'reload', 'reload']);
        expect(tab1.isLoaded()).toBe(true);
        expect(tab2.isLoaded()).toBe(true);

        // Watchers on both tabs are cleaned up.
        tab1.holdReads(() => true);
        tab2.holdReads(() => true);
        const later1 = tab1.publish(new Blob(['later-1']), 'reload');
        const later2 = tab2.publish(new Blob(['later-2']), 'reload');
        await flush();
        expect(later1.abort.signal.aborted).toBe(false);
        expect(later2.abort.signal.aborted).toBe(false);
    });

    it('shows the busy toast with Cancel during a raster export at the initial window close wait', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        toastUpdate.mockClear();
        const document = createDocument();
        const cancelExport = vi.fn(() => {
            activity.value = [];
        });
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'raster-export',
                kind: 'raster-export',
                label: 'Exporting images...',
                cancel: cancelExport,
                surface: 'chip',
            },
        ]);
        const documentContexts = new Map([[document.controller, { documentActivity: activity }]]);

        let resolved: TWindowCloseDecision | null = null;
        const closePromise = Promise.resolve(listenForWindowClose(document, async () => 'save', documentContexts)()).then((decision) => {
            resolved = decision;
            return decision;
        });
        await flush();

        expect(document.controller.operationLease.isBusy.value).toBe(false);
        expect(resolved).toBeNull();
        expect(toastAdd).toHaveBeenCalledOnce();
        const toastOptions = toastAdd.mock.calls[0]?.[0] as {
            title?: string;
            description?: string;
            actions?: Array<{ label: string; onClick: () => void }>;
        };
        expect(toastOptions.title).toBe('Exporting images...');
        expect(toastOptions.description).toBe('notifications.closingWhenFinished');
        expect(toastOptions.actions?.[0]?.label).toBe('notifications.cancelBlockingActivity:{"activity":"Exporting images..."}');

        toastOptions.actions![0]!.onClick();
        const decision = await closePromise;

        expect(cancelExport).toHaveBeenCalledOnce();
        expect(toastRemove).toHaveBeenCalledWith('toast');
        expect(decision).toBe('save');
    });

    it('shows the busy toast with Cancel around the post-confirmation closeWith wait when a page operation starts mid-close', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        toastUpdate.mockClear();
        const document = createDocument();
        setTestDocumentDirty(document.controller, true);
        const releasePageOp = Promise.withResolvers<undefined>();
        const pageOpStarted = Promise.withResolvers<undefined>();
        const cancelPageOp = vi.fn(() => {
            activity.value = [];
            releasePageOp.resolve(undefined);
        });
        const activity = ref<readonly IDocumentActivity[]>([]);
        const documentContexts = new Map([[document.controller, { documentActivity: activity }]]);
        let runningOp: Promise<void> | null = null;

        let resolved: TWindowCloseDecision | null = null;
        const closePromise = Promise.resolve(
            listenForWindowClose(
                document,
                async () => {
                    activity.value = [
                        {
                            id: 'page-op',
                            kind: 'page-op',
                            label: 'Delete Pages · 5 pages',
                            cancel: cancelPageOp,
                            surface: 'chip',
                        },
                    ];
                    runningOp = document.controller.operationLease.runExclusive('page-operation', async () => {
                        pageOpStarted.resolve(undefined);
                        await releasePageOp.promise;
                    });
                    await pageOpStarted.promise;
                    return 'discard';
                },
                documentContexts,
            )(),
        ).then((decision) => {
            resolved = decision;
            return decision;
        });
        await pageOpStarted.promise;
        await flush();

        expect(resolved).toBeNull();
        expect(toastAdd).toHaveBeenCalledOnce();
        const toastOptions = toastAdd.mock.calls[0]?.[0] as {
            title?: string;
            actions?: Array<{ label: string; onClick: () => void }>;
        };
        expect(toastOptions.title).toBe('Delete Pages · 5 pages');
        expect(toastOptions.actions?.[0]?.label).toBe('notifications.cancelBlockingActivity:{"activity":"Delete Pages · 5 pages"}');

        toastOptions.actions![0]!.onClick();
        const [decision] = await Promise.all([closePromise, runningOp!]);

        expect(cancelPageOp).toHaveBeenCalledOnce();
        expect(toastRemove).toHaveBeenCalledWith('toast');
        expect(decision).toBe('discard');
    });

    it('does not wait or show a busy toast for a settled Optimize row during window close', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        const document = createDocument();
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'optimize',
                kind: 'optimize',
                label: 'Optimize PDF',
                detail: 'Optimized copy ready',
                surface: 'chip',
                settled: 'success',
            },
        ]);
        const documentContexts = new Map([[document.controller, { documentActivity: activity }]]);

        const decision = await listenForWindowClose(document, async () => 'save', documentContexts)();

        expect(decision).toBe('save');
        expect(toastAdd).not.toHaveBeenCalled();
    });

    it('cancels the blocking raster export rather than concurrent hidden OCR during window close', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        toastUpdate.mockClear();
        const document = createDocument();
        const cancelOcr = vi.fn();
        const cancelExport = vi.fn(() => {
            activity.value = activity.value.filter((item) => item.kind !== 'raster-export');
        });
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'ocr',
                kind: 'ocr',
                label: 'OCR',
                cancel: cancelOcr,
                surface: 'chip',
            },
            {
                id: 'raster-export',
                kind: 'raster-export',
                label: 'Exporting images...',
                cancel: cancelExport,
                surface: 'chip',
            },
        ]);
        const documentContexts = new Map([[document.controller, { documentActivity: activity }]]);

        let resolved: TWindowCloseDecision | null = null;
        const closePromise = Promise.resolve(listenForWindowClose(document, async () => 'save', documentContexts)()).then((decision) => {
            resolved = decision;
            return decision;
        });
        await flush();

        expect(resolved).toBeNull();
        expect(toastAdd).toHaveBeenCalledOnce();
        const toastOptions = toastAdd.mock.calls[0]?.[0] as {
            title?: string;
            actions?: Array<{ label: string; onClick: () => void }>;
        };
        expect(toastOptions.title).toBe('Exporting images...');
        expect(toastOptions.actions?.[0]?.label).toBe('notifications.cancelBlockingActivity:{"activity":"Exporting images..."}');

        toastOptions.actions![0]!.onClick();
        const decision = await closePromise;

        expect(cancelExport).toHaveBeenCalledOnce();
        expect(cancelOcr).not.toHaveBeenCalled();
        expect(decision).toBe('save');
    });
});
