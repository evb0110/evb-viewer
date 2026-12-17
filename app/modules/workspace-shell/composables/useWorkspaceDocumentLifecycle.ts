import type { ComputedRef, Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import { useScopedConditionWait } from '@app/modules/workspace-shell/composables/useScopedConditionWait';
import type { IWorkspaceOpenFailure, IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { IDocumentNavigationTicket } from '@app/modules/document-viewer/public/navigation';
import type { IDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/public/viewerTypes';
import type { ITabViewSessionState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import {
    identityHasDocument,
    type IWorkspaceDocumentController,
    type IWorkspaceDocumentView,
    type IWorkspaceOpenRequest,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { admitOpenedDocument, didPresent, type TDocumentOpenOutcome, type TWorkspaceOpenFinish } from '@app/types/documentOpenOutcome';
import { useRecentFiles } from '@app/composables/useRecentFiles';
import {
    rememberReadingView,
    seedOpeningPreflight,
    seedOpeningView,
} from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import {
    beginOpenSurfaceWithPageShape,
    readPdfPageShape,
} from '@app/modules/workspace-shell/composables/document-session/resolvePdfOpeningGeometry';
import type { IDocumentDirectOpenOptions } from '@app/modules/workspace-shell/composables/document-session/createDocumentOpenFlow';
import type { IPdfOpeningGeometry } from '@contracts/electronApiDocuments';

type TReadableRef<T> = ComputedRef<T> | Ref<T>;

interface IUseWorkspaceDocumentLifecycleOptions {
    documentSession: IWorkspaceDocumentController;
    documentView: IWorkspaceDocumentView;
    openSurface: IDocumentOpenSurfaceSession;
    isShown: () => boolean;
    /** The tab is staged behind its pane's shown tab, which it replaces once its open presents. */
    isStaged: () => boolean;
    /** False while another surface (such as Scan Cleanup) owns the tab and the reader presentation is unmounted. */
    isReaderPresentationMounted?: () => boolean;
    /** The fit that shows the whole opening row of pages of this shape here, or null to keep the reader's default. */
    resolveWholePageFit: (shape: IPdfOpeningGeometry | null) => 'fit-width' | 'fit-height' | null;
    /** The same fit for the opening row the renderer measured, null until it is measured. */
    measuredWholePageFit: () => 'fit-width' | 'fit-height' | null;
    isDjvuMode: TReadableRef<boolean>;
    /** The first page is on screen, or the document failed. */
    documentOpenSettled: TReadableRef<boolean>;
    readOpenFailure: () => IWorkspaceOpenFailure | null;
    toolbarSnapshot: TReadableRef<IWorkspaceToolbarSnapshot>;
    readViewState: () => ITabViewSessionState;
    /** Opens a file without an open transaction of its own; the caller runs it in one. */
    openPath: (path: TDocumentRef, options?: IDocumentDirectOpenOptions) => Promise<TDocumentOpenOutcome>;
    closeFailedDocument: () => Promise<boolean>;
    /** An open this view ran showed its document, or accepted it where no view had to. */
    onOpened: () => void;
    hasWorkingCopy: () => boolean;
    goToPage: (page: number, options?: IScrollToPageOptions) => IDocumentNavigationTicket | null | undefined;
}

/**
 * Connects one DocumentWorkspace to its document controller and its tab's view. Every open
 * runs as a controller transaction that ends with its document's presentation
 * in the views, or why it could not; the workspace writes dirty state
 * and view state through controller methods.
 */
export const useWorkspaceDocumentLifecycle = (options: IUseWorkspaceDocumentLifecycleOptions) => {
    const session = options.documentSession;
    const view = options.documentView;
    const snapshot = computed(() => session.snapshot.value);
    const activeOpen = computed(() => {
        const transaction = snapshot.value.activeTransaction;
        return transaction && transaction.kind !== 'close' ? transaction : null;
    });
    const hasDocument = computed(() => options.toolbarSnapshot.value.hasPdf || options.isDjvuMode.value);
    let pendingPage: number | null = null;
    // An open of a Recent file first asks whether it is gone; page commands
    // sent meanwhile wait for the open as they do once it has claimed the tab.
    let checkingOpenSource = false;
    const recent = useRecentFiles();
    const { isDisposed, trackCleanup } = useScopedConditionWait();

    // A page operation owns its reload failure, and an open the failure of
    // its document; any other failure is told here.
    watch(options.readOpenFailure, (failure) => {
        if (failure && !activeOpen.value && session.operationLease.activeKind.value !== 'page-operation') {
            session.reportFailure(failure);
        }
    });

    function readPresentOutcome(transactionId: string): TWorkspaceOpenFinish | null {
        const failure = options.readOpenFailure();
        if (activeOpen.value?.id !== transactionId) {
            return { status: 'superseded' };
        }
        if (failure) {
            return { status: 'failed', failure };
        }
        if (options.isReaderPresentationMounted?.() === false) {
            return { status: 'accepted-without-visual' };
        }
        return options.documentOpenSettled.value ? { status: 'presented' } : null;
    }

    // An open presents when its first page is on screen in this view, told by
    // the view's open surface: after a PDF's source job presented, and for a
    // page source, whose open job does not reach the document's DjVu activation.
    function presentInView(transactionId: string): Promise<TWorkspaceOpenFinish> {
        if (isDisposed()) {
            return Promise.resolve({ status: 'cancelled' });
        }
        const immediate = readPresentOutcome(transactionId);
        if (immediate !== null) {
            return Promise.resolve(immediate);
        }
        return new Promise<TWorkspaceOpenFinish>((resolve) => {
            let settled = false;
            const settle = (outcome: TWorkspaceOpenFinish) => {
                if (settled) {
                    return;
                }
                settled = true;
                release();
                resolve(outcome);
            };
            const stop = watch(
                () => readPresentOutcome(transactionId),
                (outcome) => {
                    if (outcome !== null) {
                        settle(outcome);
                    }
                },
                { flush: 'sync' },
            );
            const release = trackCleanup(() => {
                stop();
                if (!settled) {
                    settled = true;
                    resolve({ status: 'cancelled' });
                }
            });
        });
    }

    async function runOpen(request: IWorkspaceOpenRequest, run: () => Promise<TDocumentOpenOutcome>) {
        // A gone Recent file is told, and the place in the document this open
        // replaces is remembered, before the open claims the tab; a tab its
        // caller already claimed (a drop's new tab) and other files open at once.
        // A claim for this same file is the tab's own, made before its workspace
        // mounted, which ends with this open.
        const targetPath = request.target?.originalPath ?? null;
        const opensNew =
            request.kind === 'open' && (!activeOpen.value || (targetPath !== null && activeOpen.value.target?.originalPath === targetPath));
        const sourcePath = opensNew ? targetPath : null;
        const tabClaim = opensNew ? (activeOpen.value?.id ?? null) : null;
        const recentSource = sourcePath && recent.recentFiles.value.some((file) => file.originalPath === sourcePath) ? sourcePath : null;
        if (opensNew) {
            checkingOpenSource = true;
            const gone = await rememberReadingView(session, view.tabId)
                .then(async () => Boolean(recentSource && (await recent.forgetRecentFileIfMissing(recentSource))))
                .finally(() => {
                    checkingOpenSource = false;
                });
            if (gone) {
                pendingPage = null;
                if (tabClaim) {
                    session.cancelOpen(tabClaim);
                }
                return false;
            }
        }
        const hadDocument = identityHasDocument(snapshot.value.identity);
        // A generated document staged behind the page that made it is shown
        // only once its first page is painted, and opens whole.
        const staged = request.kind === 'open' && request.acceptDocumentWithoutVisual === true && options.isStaged();
        const path = request.target?.originalPath ?? null;
        const shapeSource = request.pageShapeSource === undefined ? path : request.pageShapeSource;
        const pageShape = request.pageShape?.path === shapeSource ? request.pageShape : readPdfPageShape(shapeSource);
        let transactionId = null as string | null;
        let stopMeasuredFit = () => {};
        let finish: TWorkspaceOpenFinish = { status: 'cancelled' };
        let vanished = false;
        try {
            finish = await session.runOpen(
                {
                    ...request,
                    pageShape,
                },
                async (shape, id) => {
                    transactionId = id;
                    let fit = staged ? options.resolveWholePageFit(shape) : null;
                    const seedFit = (zoomMode: 'fit-width' | 'fit-height') =>
                        seedOpeningView(
                            session,
                            {
                                currentPage: null,
                                zoom: null,
                                zoomMode,
                                continuousScroll: null,
                                viewMode: null,
                                viewRotation: null,
                            },
                            request.pageShapeSource ?? null,
                        );
                    if (fit && !isDisposed()) {
                        seedFit(fit);
                        // The rows the renderer measures, before it paints them
                        // behind the page that made the document, correct a
                        // guess from the preflight shape or from none.
                        stopMeasuredFit = trackCleanup(
                            watch(
                                options.measuredWholePageFit,
                                (measured) => {
                                    if (measured && measured !== fit) {
                                        fit = measured;
                                        seedFit(measured);
                                    }
                                },
                                { flush: 'sync' },
                            ),
                        );
                    }
                    const surface = options.openSurface.snapshot.value;
                    if (surface.phase === 'idle' || surface.phase === 'ready' || surface.phase === 'failed') {
                        beginOpenSurfaceWithPageShape(
                            options.openSurface,
                            {
                                documentId: String(path ?? id),
                                documentRevision: `open-intent:${id}`,
                                provisional: true,
                            },
                            request.kind === 'restore' ? (view.readingAnchor.value ?? view.viewState.value.currentPage ?? 1) : 1,
                            shape ?? null,
                            request.kind === 'open' && !request.carriesView
                                ? {
                                      seed: (view) => seedOpeningPreflight(session, view),
                                      shown: !hadDocument,
                                  }
                                : null,
                        );
                        if (pendingPage !== null) {
                            options.openSurface.requestNavigation(pendingPage);
                            pendingPage = null;
                        }
                    }
                    const outcome = await run();
                    const admission = admitOpenedDocument(outcome, options.readOpenFailure);
                    // A Recent file gone after the check above, before its open read it, is told as gone too.
                    vanished =
                        !admission &&
                        outcome.status === 'failed' &&
                        outcome.missing === true &&
                        !hadDocument &&
                        recentSource !== null &&
                        activeOpen.value?.id === id &&
                        (await recent.forgetRecentFileIfMissing(recentSource));
                    if (!admission && activeOpen.value?.id === id) {
                        session.markFailed(vanished ? null : options.readOpenFailure());
                    }
                    // A generated or recovered document needs no paint, only its
                    // source job's load, unless it is staged to be shown painted.
                    return (
                        admission && {
                            presentation: (admission.presentation ?? Promise.resolve({ status: 'presented' })).then((finish) =>
                                finish.status !== 'presented'
                                    ? finish
                                    : request.acceptDocumentWithoutVisual && !staged
                                      ? { status: 'accepted-without-visual' }
                                      : presentInView(id),
                            ),
                        }
                    );
                },
            ).finished;
        } finally {
            stopMeasuredFit();
            // However the open ends (shown, failed, cancelled, superseded or
            // thrown), it gives back its surface claim.
            if (
                !didPresent(finish) &&
                transactionId &&
                options.openSurface.snapshot.value.identity?.documentRevision === `open-intent:${transactionId}`
            ) {
                options.openSurface.reset();
            }
        }
        const presented = didPresent(finish);
        // A tab whose open did not present shows what it held before.
        if (presented) {
            options.onOpened();
        } else {
            presentWhenShown();
        }
        // An open that fails on an empty tab, or finds its Recent file gone,
        // gives the tab back to Start, which then says why the file did not
        // open. A generated result belongs to the page that made it, which
        // reports its own failure and keeps an adopted working copy for Retry
        // and Save As.
        if (!presented && request.kind === 'open' && !hadDocument && (snapshot.value.phase === 'failed' || vanished)) {
            const generated = request.acceptDocumentWithoutVisual === true;
            if (!generated || !options.hasWorkingCopy()) {
                await options.closeFailedDocument();
            }
            if (generated) {
                session.dismissFailure();
            }
        }
        return presented;
    }

    // Claim the opening surface synchronously during setup when this view mounts
    // onto an already-loaded document (for example, Split Right or a moved tab)
    // so synchronously mounted viewer children see the view's reading anchor
    // before their first placement instead of defaulting to page 1.
    function claimPresentedSurface() {
        if (isDisposed()) {
            return;
        }
        const current = snapshot.value;
        if (!options.isShown() || current.phase !== 'presented' || current.activeTransaction !== null || current.deferredRestore) {
            return;
        }
        if (hasDocument.value && options.openSurface.snapshot.value.phase === 'idle') {
            beginOpenSurfaceWithPageShape(
                options.openSurface,
                {
                    documentId: String(current.identity.originalPath ?? current.identity.documentRef ?? current.sessionId),
                    documentRevision: `open-intent:view:${view.tabId}`,
                    provisional: true,
                },
                view.readingAnchor.value ?? view.viewState.value.currentPage ?? 1,
                null,
            );
        }
    }
    claimPresentedSurface();

    // A remounted view starts from its retained place through the same opening
    // initializer. An unloaded document restores in one transaction; nesting
    // another would supersede it and reopen its surface at page 1.
    function presentWhenShown() {
        if (isDisposed()) {
            return;
        }
        const current = snapshot.value;
        const path = current.identity.originalPath;
        if (!options.isShown() || current.phase !== 'presented' || current.activeTransaction !== null || current.deferredRestore) {
            return;
        }
        if (hasDocument.value) {
            claimPresentedSurface();
        } else if (path && !(current.dirty && current.recoveryWorkingCopyPath)) {
            // Reloading a tab the session already held is not the reader
            // opening the file: Recent Files keeps their last open. A file the
            // reader opened into a hidden tab opens as theirs.
            const openOptions = session.isDeferredReaderOpen() ? {} : { recordRecent: false };
            void runOpen(
                {
                    kind: 'restore',
                    target: {
                        fileName: current.identity.fileName,
                        originalPath: path,
                        isDjvu: current.identity.isDjvu,
                    },
                },
                () => options.openPath(path, openOptions),
            );
        }
    }
    // A view opens or presents its document when shown and when given one;
    // an open that ends without presenting re-presents what the tab held.
    watch([options.isShown, () => snapshot.value.identity.documentSessionKey], presentWhenShown);
    // Releasing a sequential checkpoint deferral must claim the open synchronously
    // before the checkpoint loop awaits `waitForDocumentOpenSettled()`.
    watch(
        () => snapshot.value.deferredRestore,
        (deferred) => {
            if (!deferred) {
                presentWhenShown();
            }
        },
        { flush: 'sync' },
    );

    // While an open has not claimed a surface yet, a page command waits for it.
    function goToPage(page: number, scrollOptions?: IScrollToPageOptions) {
        if (!activeOpen.value && !checkingOpenSource) {
            return options.goToPage(page, scrollOptions);
        }
        if (options.openSurface.viewportSession.value.identity === null) {
            pendingPage = page;
            return null;
        }
        options.openSurface.requestNavigation(page);
        return null;
    }

    function captureViewState() {
        view.applyViewState(options.readViewState());
    }

    return {
        captureViewState,
        goToPage,
        // The open runs through the workspace, which is complete only once it
        // has mounted and attached; a tab shown then opens, not during setup.
        presentWhenShown,
        runOpen,
    };
};
