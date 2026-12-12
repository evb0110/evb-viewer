import { isAbortError } from '@contracts/isAbortError';
import type { ComponentPublicInstance, Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IZoomStateAccess, TDocumentViewMode, TZoomMode } from '@contracts/shared';
import type { IDocumentSearchMatch } from '@app/modules/document-viewer/search/documentSearch';
import type {
    IDocumentPageMetrics,
    IDocumentPageSource,
    IDocumentSourceCapabilities,
} from '@app/modules/document-viewer/source/documentPageSource';
import type { IDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import type { workspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import {
    createDocumentTransitionChannel,
    type IDocumentTransition,
} from '@app/modules/document-viewer/lifecycle/createDocumentTransitionChannel';
import { createDjvuPageSource } from '@app/modules/document-viewer/source/createDjvuPageSource';
import { resolveDocumentPageSourceOpeningFrame } from '@app/modules/document-viewer/layout/resolveDocumentPageSourceOpeningFrame';
import {
    createProvisionalDocumentPageMetrics,
    hydrateRemainingDocumentPageMetrics,
    loadInitialDocumentPageMetric,
    type TDocumentPageMetricsCollection,
} from '@app/modules/document-viewer/page-source-renderer/loadPrioritizedDocumentPageMetrics';
import { createDjvuPagePreviewSourceFromPath } from '@app/platform/browser-api/public';

/** Keep background DjVu metric work within the visible and render-priority window. */
const DOCUMENT_SOURCE_BACKGROUND_METRIC_HYDRATION_MAX_PAGES = 128;

export interface IDocumentPageSourceFence {
    readonly loadGeneration: number;
    readonly openSurfaceGeneration: number | null;
    readonly documentRevision: string | null;
    readonly src: TDocumentRef | null;
}
export interface IDocumentPageSourceTransition extends IDocumentTransition<IDocumentPageSourceFence> {
    readonly kind: 'open' | 'settle' | 'invalidate' | 'restore';
}
/** One admitted open: its cancellation, and whether its first page committed (false on failure or retirement). */
export function createDocumentPageSourceOpenJob() {
    const abort = new AbortController();
    const visual = Promise.withResolvers<boolean>();
    abort.signal.addEventListener('abort', () => visual.resolve(false), { once: true });
    return { abort, visual: visual.promise, settleVisual: visual.resolve };
}
export type TDocumentPageSourceOpenJob = ReturnType<typeof createDocumentPageSourceOpenJob>;
export function createDocumentPageSourceLifecycle(options: {
    chassisAuthority: IDocumentViewerRuntime | null;
    readIsActive: () => boolean;
    readRevisionToken: () => TDocumentRevisionToken | null;
    readSrc: () => TDocumentRef | null;
}) {
    const loadGeneration = ref(0);
    const openSurfaceGeneration = ref<number | null>(null);
    const documentRevision = ref<string | null>(null);
    const activeFences = new WeakSet<IDocumentPageSourceFence>();
    const readFence = (): IDocumentPageSourceFence =>
        Object.freeze({
            loadGeneration: loadGeneration.value,
            openSurfaceGeneration: openSurfaceGeneration.value,
            documentRevision: documentRevision.value,
            src: options.readSrc(),
        });
    const isFenceCurrent = (fence: IDocumentPageSourceFence) =>
        fence.loadGeneration === loadGeneration.value &&
        fence.openSurfaceGeneration === openSurfaceGeneration.value &&
        fence.documentRevision === documentRevision.value &&
        fence.src === options.readSrc() &&
        (!activeFences.has(fence) || options.readIsActive());
    const channel = createDocumentTransitionChannel<IDocumentPageSourceFence, IDocumentPageSourceTransition>(isFenceCurrent);
    function supersede() {
        // Source changes invalidate this loader's own work fence. The shared
        // surface owns document replacement; calling supersede here would
        // create a second generation from an observational source watcher and
        // could revoke a host transaction that is still opening.
        openSurfaceGeneration.value = null;
        documentRevision.value = null;
    }
    /** Admits the current source and revision; resolves when its open job has finished delivering. */
    function admit() {
        supersede();
        const src = options.readSrc();
        const generation = ++loadGeneration.value;
        documentRevision.value = src ? String(options.readRevisionToken() ?? `page-source:${String(generation)}`) : null;
        const chassisAuthority = options.chassisAuthority;
        openSurfaceGeneration.value =
            src && chassisAuthority
                ? chassisAuthority.openSurface.acquireSource(
                      {
                          documentId: chassisAuthority.openSurface.snapshot.value.identity?.documentId ?? String(src),
                          documentRevision: documentRevision.value ?? '',
                      },
                      chassisAuthority.openSurface.snapshot.value.generation,
                  )
                : null;
        return channel.publish({
            kind: 'open',
            fence: readFence(),
        });
    }
    function start() {
        // Registration admits the current source, so a late renderer opens the same source and revision.
        void admit();
        watch([options.readSrc, options.readRevisionToken], () => void admit());
        watch(
            () => options.chassisAuthority?.openSurface.snapshot.value,
            (snapshot) => {
                const surface = options.chassisAuthority?.openSurface;
                const src = options.readSrc();
                const revision = documentRevision.value;
                if (
                    !surface ||
                    !snapshot ||
                    !src ||
                    !revision ||
                    snapshot.openingPageFrame?.generation !== snapshot.generation ||
                    snapshot.identity?.documentId !== String(src) ||
                    (snapshot.identity.documentRevision !== revision && !snapshot.identity.provisional) ||
                    snapshot.generation === openSurfaceGeneration.value
                ) {
                    return;
                }
                // A retained source still acquires each opening. Refine the
                // host's provisional identity through the same surface owner
                // used by a new source, then recommit its connected page.
                openSurfaceGeneration.value = snapshot.generation;
                openSurfaceGeneration.value = surface.acquireSource(
                    {
                        documentId: String(src),
                        documentRevision: revision,
                    },
                    snapshot.generation,
                );
                void channel.publish({
                    kind: 'settle',
                    fence: readFence(),
                });
            },
            { flush: 'sync' },
        );
        watch(
            options.readIsActive,
            (isActive) => {
                if (!isActive) {
                    void channel.publish({
                        kind: 'invalidate',
                        fence: readFence(),
                    });
                    return;
                }
                const fence = readFence();
                activeFences.add(fence);
                void channel.publish({
                    kind: 'restore',
                    fence,
                });
            },
            { flush: 'post' },
        );
    }
    return {
        admit,
        channel,
        dispose() {
            supersede();
            channel.dispose();
        },
        isCurrent: isFenceCurrent,
        loadGeneration: readonly(loadGeneration),
        openSurfaceGeneration: readonly(openSurfaceGeneration),
        readFence,
        start,
    };
}
export interface IDocumentPageSourceFeaturePackProps {
    src: TDocumentRef | null;
    zoom?: IZoomStateAccess;
    viewMode?: TDocumentViewMode;
    continuousScroll?: boolean;
    documentRevisionToken?: TDocumentRevisionToken | null;
    isActive?: boolean;
    isInteractionActive?: boolean;
    isResizing?: boolean;
    searchResults?: readonly IDocumentSearchMatch[];
    currentSearchResultIndex?: number;
}
export type TDocumentPageSourceRuntimeProps = Required<
    Pick<IDocumentPageSourceFeaturePackProps, 'continuousScroll' | 'isActive' | 'isInteractionActive' | 'isResizing' | 'viewMode'>
> &
    Pick<IDocumentPageSourceFeaturePackProps, 'documentRevisionToken' | 'src'> & {
        zoom: number;
        zoomMode: TZoomMode;
    };
export interface IDocumentPageSourceFeaturePackEmit {
    (event: 'update:totalPages', value: number): void;
    (event: 'update:sourceCapabilities', value: IDocumentSourceCapabilities): void;
    (event: 'loadError', value: unknown): void;
    (event: 'initial-visual-ready', value: { pageNumber: number }): void;
}
export async function openDocumentPageSource(
    transition: IDocumentPageSourceTransition,
    context: {
        chassisAuthority: IDocumentViewerRuntime | null;
        emit: IDocumentPageSourceFeaturePackEmit;
        isLoading: Ref<boolean>;
        commitPageTerminalError: (pageNumber: number, cause?: unknown) => string;
        createPageFailureError: (pageNumber: number, message?: string) => Error;
        ensureExactPageMetric: (
            source: IDocumentPageSource,
            loadGeneration: number,
            pageNumber: number,
            signal: AbortSignal,
            isCurrent: () => boolean,
        ) => Promise<IDocumentPageMetrics>;
        layoutLifecycle: {
            beginLayoutTransaction: (transition: IDocumentPageSourceTransition) => void;
            endLayoutTransaction: (transition: IDocumentPageSourceTransition, restore: boolean) => Promise<void>;
            preserveLayoutMutation: (mutate: () => void) => void;
        };
        loadController: AbortController;
        openingPageFrameOwnerId: string;
        markExactPageMetric: (pageNumber: number) => void;
        measureViewport: () => void;
        publishPageMetrics: (metrics: TDocumentPageMetricsCollection) => void;
        readCurrentPage: () => number;
        getPriorityPages: () => readonly number[];
        readPageMetric: (pageNumber: number) => IDocumentPageMetrics | undefined;
        readPolicy: () => {
            continuousScroll: boolean;
            zoom: number;
            zoomMode: 'custom' | 'fit-width' | 'fit-height';
        };
        readViewport: () => HTMLElement | null;
        renderPage: (pageNumber: number) => Promise<void>;
        scheduleRender: () => void;
        positionPage: (pageNumber: number) => void;
        setSource: (source: IDocumentPageSource | null) => void;
        surfaceBudget: typeof workspaceSurfaceBudgetController;
    },
): Promise<boolean> {
    const documentRef = transition.fence.src;
    if (!documentRef) {
        return false;
    }
    // The page the source opens at: where its view already is, else the page
    // the open presents (a restore or a navigation during the open can set it
    // before any page is shown), as the chassis's opening shell reads it.
    const readOpeningPage = () => {
        const viewport = context.chassisAuthority?.openSurface.viewportSession.value;
        return Math.max(
            1,
            Math.trunc(viewport?.observedPage ?? viewport?.committedPage ?? viewport?.requestedPage ?? context.readCurrentPage()),
        );
    };
    try {
        const preview = await createDjvuPagePreviewSourceFromPath(documentRef, {
            signal: context.loadController.signal,
        });
        if (!transition.isCurrent()) {
            preview.terminate();
            return false;
        }
        const nextSource = await createDjvuPageSource(documentRef, preview, context.surfaceBudget, {
            initialPageNumber: readOpeningPage(),
        }).catch((error: unknown) => {
            preview.terminate();
            throw error;
        });
        if (!transition.isCurrent()) {
            nextSource.dispose();
            return false;
        }
        context.setSource(nextSource);
        context.chassisAuthority?.bindSource(nextSource);
        context.emit('update:sourceCapabilities', {
            annotations: false,
            directImageExport: Boolean(nextSource.rasterProvider),
            outline: Boolean(nextSource.outlineProvider),
            pageEdits: false,
            search: Boolean(nextSource.searchProvider),
            text: Boolean(nextSource.textProvider),
        });
        const normalizePage = () => Math.min(nextSource.pageCount, readOpeningPage());
        let initialPage = normalizePage();
        let initialMetric = await loadInitialDocumentPageMetric(nextSource, initialPage, context.loadController.signal);
        if (!transition.isCurrent()) {
            return false;
        }
        context.publishPageMetrics(createProvisionalDocumentPageMetrics(nextSource.pageCount, initialMetric));
        context.markExactPageMetric(initialPage);
        // The count publishes synchronously: the surface now holds the admitted or clamped target.
        context.emit('update:totalPages', nextSource.pageCount);
        const restoredPage = normalizePage();
        if (restoredPage !== initialPage) {
            initialPage = restoredPage;
            initialMetric = await context.ensureExactPageMetric(
                nextSource,
                transition.fence.loadGeneration,
                initialPage,
                context.loadController.signal,
                transition.isCurrent,
            );
        }
        if (!transition.isCurrent()) {
            return false;
        }
        context.isLoading.value = false;
        context.positionPage(initialPage);
        if (!transition.isCurrent()) {
            return false;
        }
        context.measureViewport();
        const generation = transition.fence.openSurfaceGeneration;
        const authority = context.chassisAuthority;
        const metric = context.readPageMetric(initialPage);
        const viewport = context.readViewport();
        if (generation === null || !authority || !metric || !viewport || authority.openSurface.snapshot.value.generation !== generation) {
            throw new Error('Unable to commit the initial document page shell');
        }
        const surface = authority.openSurface;
        let snapshot = surface.snapshot.value;
        if (
            snapshot.openingPageGeometry === null &&
            !surface.commitOpeningPageGeometry(generation, {
                documentId: snapshot.identity?.documentId ?? String(documentRef),
                pageNumber: initialPage,
                pageCount: nextSource.pageCount,
                width: metric.widthPoints,
                height: metric.heightPoints,
                rotation: metric.rotation,
            })
        ) {
            throw new Error('Unable to commit the initial document page geometry');
        }
        snapshot = surface.snapshot.value;
        const policy = context.readPolicy();
        const frameGeometry = snapshot.openingPageGeometry;
        const frame =
            frameGeometry &&
            resolveDocumentPageSourceOpeningFrame({
                geometry: frameGeometry,
                viewport: {
                    width: viewport.clientWidth,
                    height: viewport.clientHeight,
                },
                zoom: policy.zoom,
                zoomMode: policy.zoomMode,
            });
        if (!frame) {
            throw new Error('Unable to resolve the initial document page shell');
        }
        const existingFrame = snapshot.openingPageFrame;
        const frameCommitted = existingFrame
            ? existingFrame.generation === generation && existingFrame.pageNumber === initialPage
            : surface.commitOpeningPageFrame(generation, {
                  generation,
                  ownerId: context.openingPageFrameOwnerId,
                  pageNumber: initialPage,
                  intentKey: `page-source:${policy.zoomMode}:${String(policy.zoom)}:${String(policy.continuousScroll)}`,
                  style: frame.style,
              });
        if (!frameCommitted) {
            throw new Error('Unable to commit the initial document page frame');
        }
        await nextTick();
        if (!transition.isCurrent()) {
            return false;
        }
        await context.renderPage(initialPage);
        if (!transition.isCurrent()) {
            return false;
        }
        void (async () => {
            context.layoutLifecycle.beginLayoutTransaction(transition);
            try {
                const metrics = await hydrateRemainingDocumentPageMetrics({
                    source: nextSource,
                    initialPage,
                    initialMetric,
                    signal: context.loadController.signal,
                    isCurrent: () => transition.isCurrent() && !context.loadController.signal.aborted,
                    getPriorityPage: () => Math.max(1, Math.min(nextSource.pageCount, Math.trunc(context.readCurrentPage()))),
                    getPriorityPages: context.getPriorityPages,
                    maxHydratedPages: DOCUMENT_SOURCE_BACKGROUND_METRIC_HYDRATION_MAX_PAGES,
                    loadMetric: (pageNumber, signal) =>
                        context.ensureExactPageMetric(
                            nextSource,
                            transition.fence.loadGeneration,
                            pageNumber,
                            signal,
                            transition.isCurrent,
                        ),
                    onMetric: context.scheduleRender,
                });
                if (!metrics || !transition.isCurrent()) {
                    return;
                }
                context.scheduleRender();
            } catch (error) {
                if (transition.isCurrent() && !isAbortError(error)) {
                    context.emit('loadError', error);
                }
            } finally {
                await context.layoutLifecycle.endLayoutTransaction(
                    transition,
                    transition.isCurrent() && !context.loadController.signal.aborted,
                );
            }
        })();
        return true;
    } catch (error) {
        if (transition.isCurrent() && !isAbortError(error)) {
            context.isLoading.value = false;
            const pageNumber = Math.max(1, Math.trunc(context.readCurrentPage()));
            const message = context.commitPageTerminalError(pageNumber, error);
            context.emit('loadError', error instanceof Error ? error : context.createPageFailureError(pageNumber, message));
        }
        return false;
    }
}
export type TDocumentPageElement = Element | ComponentPublicInstance | null;
