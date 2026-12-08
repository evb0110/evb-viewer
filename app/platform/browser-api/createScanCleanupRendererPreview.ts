import {isAbortError} from '@contracts/isAbortError';
import type {
    IScanCleanupPreviewCancelRequest,
    IScanCleanupPreviewCapability,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {TRequestId} from '@contracts/shared';
import type {
    IBrowserScanCleanupPreviewBase,
    IBrowserScanCleanupPreviewRendering,
    IScanCleanupPreviewPageInput,
} from '@app/platform/browser-api/browserScanCleanupJob';
import type {IRendererHeavyWorkHold} from '@app/platform/browser-api/rendererHeavyWork';

type TPreviewResult = Extract<TScanCleanupPreviewWireResult, {pageMetadata: unknown}>;

export interface IOpenedScanCleanupPreviewPage {
    readonly plannedRequest: IScanCleanupPreviewRequest;
    readonly pageInput: IScanCleanupPreviewPageInput;
    readonly release?: (() => Promise<void> | void) | undefined;
}

export interface IScanCleanupRendererPreviewOptions {
    /**
     * Resolves any local plan enrichment (e.g., browser detection store) before
     * identity deduplication. Desktop returns the request unchanged and fetches
     * native page plans inside `openPage`.
     */
    prepareRequest?: (request: IScanCleanupPreviewRequest) => Promise<IScanCleanupPreviewRequest>;
    /**
     * Opens the single selected page's bounded input adapter under the active
     * signal and coarse heavy-work hold.
     */
    openPage: (
        request: IScanCleanupPreviewRequest,
        signal: AbortSignal,
        hold: IRendererHeavyWorkHold,
    ) => Promise<IOpenedScanCleanupPreviewPage>;
    /**
     * Runs enrolled heavy preview work (pass-through on browser; acquires the
     * per-window coarse `rendererHeavyWork` lease on desktop).
     */
    runHeavy?: <T>(signal: AbortSignal, work: (hold: IRendererHeavyWorkHold) => Promise<T>) => Promise<T>;
    /** Called when preview retires work for a ref or goes idle. */
    onInvalidateRef?: (ref: string) => void;
    /** Called after the last active preview part finishes and goes idle. */
    onIdle?: () => void;
}

export interface IScanCleanupRendererPreviewOwner extends IScanCleanupPreviewCapability {
    retireByRef(ref: string, clearRetained?: boolean, invalidateCache?: boolean): Promise<void>;
    retireAll(): Promise<void>;
}

interface IPreviewWork {
    readonly id: string;
    readonly generation: number;
    readonly kind: 'base' | 'detail';
    readonly identity: string;
    readonly ownerId: string;
    readonly ref: string;
    readonly revision: string;
    readonly pageNumber: number;
    readonly controller: AbortController;
    readonly promise: Promise<IBrowserScanCleanupPreviewRendering>;
}

interface IRetainedBase {
    readonly id: string;
    readonly request: IScanCleanupPreviewRequest;
    readonly ownerId: string;
    readonly ref: string;
    readonly revision: string;
    readonly pageNumber: number;
    readonly value: IBrowserScanCleanupPreviewBase;
}

const NOOP_HEAVY_HOLD: IRendererHeavyWorkHold = Object.freeze({
    isDesktopLeased: false,
    cycleId: null,
    leaseId: null,
    generation: null,
    release: () => Promise.resolve(),
});

/** What makes two base previews the same picture; a detail adds only its viewport. */
function baseIdentity(request: IScanCleanupPreviewRequest) {
    const {requestId: _requestId, visible: _visible, detail: _detail, ...identity} = request;
    return JSON.stringify(identity);
}

/**
 * Single preview work owner shared by both browser and desktop Electron
 * renderers. Guarantees base and detail never run concurrently, aborts and
 * joins retirement of the previous part before starting its replacement,
 * deduplicates identical in-flight bases, gates raw delivery on the admitted
 * generation, and enforces stale-base semantics for detail requests.
 */
export function createScanCleanupRendererPreview(options: IScanCleanupRendererPreviewOptions): IScanCleanupRendererPreviewOwner {
    const rawListeners = new Set<(event: IScanCleanupRawPreviewEvent) => void>();
    const runHeavy =
        options.runHeavy ??
        (<T>(signal: AbortSignal, work: (hold: IRendererHeavyWorkHold) => Promise<T>): Promise<T> => {
            if (signal.aborted) {
                return Promise.reject(
                    signal.reason instanceof Error ? signal.reason : new DOMException('Scan cleanup preview was canceled.', 'AbortError'),
                );
            }
            return work(NOOP_HEAVY_HOLD);
        });

    let activeWork: IPreviewWork | null = null;
    const retiringEntries = new Set<{readonly work: IPreviewWork; readonly settled: Promise<void>}>();
    let retainedBase: IRetainedBase | null = null;
    let currentGeneration = 0;

    // Serialize claim transitions so rapid requests and cancels apply in order.
    let admissionTail: Promise<unknown> = Promise.resolve();
    function admit<T>(claim: () => Promise<T> | T): Promise<T> {
        const claimed = admissionTail.then(claim);
        admissionTail = claimed.then(
            () => undefined,
            () => undefined,
        );
        return claimed;
    }

    async function retire(work: IPreviewWork | null) {
        if (work === null) {
            return;
        }
        if (!work.controller.signal.aborted) {
            work.controller.abort(new DOMException('Scan cleanup preview was superseded.', 'AbortError'));
        }
        await work.promise.catch(() => undefined);
    }

    function notifyIdleIfQuiescent() {
        if (activeWork === null && retiringEntries.size === 0) {
            options.onIdle?.();
        }
    }

    function trackRetirement(work: IPreviewWork): Promise<void> {
        const entry = {
            work,
            settled: retire(work),
        };
        retiringEntries.add(entry);
        void entry.settled.finally(() => {
            retiringEntries.delete(entry);
            notifyIdleIfQuiescent();
        });
        return entry.settled;
    }

    function snapshotRetirements(previous: IPreviewWork | null): Promise<void>[] {
        const pending = [...retiringEntries].map((entry) => entry.settled);
        if (previous !== null) {
            pending.push(trackRetirement(previous));
        }
        return pending;
    }

    function emitRawIfCurrent(generation: number, signal: AbortSignal, event: IScanCleanupRawPreviewEvent) {
        if (signal.aborted || generation !== currentGeneration || activeWork?.generation !== generation) {
            return;
        }
        for (const listener of [...rawListeners]) {
            listener(event);
        }
    }

    async function executePreview(
        request: IScanCleanupPreviewRequest,
        generation: number,
        signal: AbortSignal,
        detailBase: IBrowserScanCleanupPreviewBase | null,
    ): Promise<IBrowserScanCleanupPreviewRendering> {
        const {renderBrowserScanCleanupWorkspacePreview} = await import('@app/platform/browser-api/browserScanCleanupJob');
        signal.throwIfAborted();
        const rendering = await runHeavy(signal, async (hold) => {
            signal.throwIfAborted();
            const opened = await options.openPage(request, signal, hold);
            try {
                signal.throwIfAborted();
                const renderRequest: IScanCleanupPreviewRequest =
                    detailBase === null || request.detail === undefined
                        ? opened.plannedRequest
                        : {
                              ...opened.plannedRequest,
                              requestId: request.requestId,
                              detail: request.detail,
                          };
                return await renderBrowserScanCleanupWorkspacePreview({
                    request: renderRequest,
                    pageInput: opened.pageInput,
                    signal,
                    base: detailBase,
                    emitRaw: (event) => emitRawIfCurrent(generation, signal, event),
                });
            } finally {
                await opened.release?.();
            }
        });
        signal.throwIfAborted();
        return rendering;
    }

    function settled(work: IPreviewWork, requestId: TRequestId): Promise<TScanCleanupPreviewWireResult> {
        return work.promise.then(
            (rendering) => {
                if (work.controller.signal.aborted || rendering.result.canceled === true) {
                    return {canceled: true as const};
                }
                return {
                    ...(rendering.result as TPreviewResult),
                    requestId,
                    ...(rendering.base === null ? {} : {basePreviewId: work.id}),
                };
            },
            (error: unknown) => {
                if (work.controller.signal.aborted || isAbortError(error)) {
                    return {canceled: true as const};
                }
                throw error;
            },
        );
    }

    function startBase(request: IScanCleanupPreviewRequest, identity: string): Promise<TScanCleanupPreviewWireResult> {
        if (
            activeWork !== null &&
            activeWork.kind === 'base' &&
            activeWork.identity === identity &&
            !activeWork.controller.signal.aborted
        ) {
            // Identical in-flight base: share the cleaned promise while keeping this caller's requestId.
            return settled(activeWork, request.requestId);
        }
        const previous = activeWork;
        const pendingRetirements = snapshotRetirements(previous);
        const generation = ++currentGeneration;
        const controller = new AbortController();
        // Abort previous immediately before awaiting retirement so input lookups and broker waits cancel at once.
        if (previous !== null && !previous.controller.signal.aborted) {
            previous.controller.abort(new DOMException('Scan cleanup preview was superseded.', 'AbortError'));
        }
        const work: IPreviewWork = {
            id: crypto.randomUUID(),
            generation,
            kind: 'base',
            identity,
            ownerId: request.ownerId,
            ref: request.sourcePdfPath,
            revision: request.documentRevision,
            pageNumber: request.pageNumber,
            controller,
            promise: (async () => {
                if (pendingRetirements.length > 0) {
                    await Promise.allSettled(pendingRetirements);
                }
                controller.signal.throwIfAborted();
                return executePreview(request, generation, controller.signal, null);
            })(),
        };
        activeWork = work;
        void work.promise
            .then(
                (rendering) => {
                    if (
                        activeWork !== work ||
                        work.controller.signal.aborted ||
                        rendering.base === null ||
                        rendering.result.canceled === true
                    ) {
                        return;
                    }
                    retainedBase = {
                        id: work.id,
                        request,
                        ownerId: request.ownerId,
                        ref: request.sourcePdfPath,
                        revision: request.documentRevision,
                        pageNumber: request.pageNumber,
                        value: rendering.base,
                    };
                },
                () => undefined,
            )
            .finally(() => {
                if (activeWork === work) {
                    activeWork = null;
                    notifyIdleIfQuiescent();
                }
            });
        return settled(work, request.requestId);
    }

    function startDetail(
        request: IScanCleanupPreviewRequest,
        viewport: NonNullable<IScanCleanupPreviewRequest['detail']>,
    ): Promise<TScanCleanupPreviewWireResult> {
        const retained = retainedBase;
        if (
            retained?.id !== viewport.basePreviewId ||
            retained.ownerId !== request.ownerId ||
            retained.ref !== request.sourcePdfPath ||
            retained.revision !== request.documentRevision ||
            retained.pageNumber !== request.pageNumber ||
            (viewport.outputMode !== 'mixed' && retained.value.outputMode !== viewport.outputMode)
        ) {
            return Promise.resolve({canceled: true, staleBase: true});
        }
        const previous = activeWork;
        const pendingRetirements = snapshotRetirements(previous);
        const generation = ++currentGeneration;
        const controller = new AbortController();
        if (previous !== null && !previous.controller.signal.aborted) {
            previous.controller.abort(new DOMException('Scan cleanup preview detail superseded previous work.', 'AbortError'));
        }
        const work: IPreviewWork = {
            id: crypto.randomUUID(),
            generation,
            kind: 'detail',
            identity: retained.id,
            ownerId: request.ownerId,
            ref: request.sourcePdfPath,
            revision: request.documentRevision,
            pageNumber: request.pageNumber,
            controller,
            promise: (async () => {
                if (pendingRetirements.length > 0) {
                    await Promise.allSettled(pendingRetirements);
                }
                controller.signal.throwIfAborted();
                return executePreview(
                    {...retained.request, requestId: request.requestId, detail: viewport},
                    generation,
                    controller.signal,
                    retained.value,
                );
            })(),
        };
        activeWork = work;
        void work.promise
            .finally(() => {
                if (activeWork === work) {
                    activeWork = null;
                    notifyIdleIfQuiescent();
                }
            })
            .catch(() => undefined);
        return settled(work, request.requestId);
    }

    async function clearMatching(predicate: (entry: IPreviewWork | IRetainedBase) => boolean, clearRetained: boolean): Promise<boolean> {
        const {matchedActive, toAwait} = await admit(() => {
            const match = activeWork !== null && predicate(activeWork) ? activeWork : null;
            const matchingRetirements: Promise<void>[] = [];
            for (const entry of retiringEntries) {
                if (predicate(entry.work)) {
                    matchingRetirements.push(entry.settled);
                }
            }
            if (match !== null) {
                activeWork = null;
                currentGeneration += 1;
                if (!match.controller.signal.aborted) {
                    match.controller.abort(new DOMException('Scan cleanup preview was canceled.', 'AbortError'));
                }
                matchingRetirements.push(trackRetirement(match));
            }
            if (clearRetained && retainedBase !== null && predicate(retainedBase)) {
                retainedBase = null;
            }
            return {matchedActive: match !== null, toAwait: matchingRetirements};
        });
        if (toAwait.length > 0) {
            await Promise.allSettled(toAwait);
        }
        if (!matchedActive) {
            notifyIdleIfQuiescent();
        }
        return matchedActive;
    }

    return {
        preview(request) {
            // Only the selected visible page or a detail over its retained base is admitted.
            if (request.visible !== true && request.detail === undefined) {
                return Promise.resolve({canceled: true});
            }
            return admit(async () => {
                if (request.detail !== undefined) {
                    return {settled: startDetail(request, request.detail)};
                }
                const planned = options.prepareRequest ? await options.prepareRequest(request) : request;
                return {settled: startBase(planned, baseIdentity(planned))};
            }).then(({settled: resultPromise}) => resultPromise);
        },

        async cancelPreview(request: IScanCleanupPreviewCancelRequest) {
            const canceled = await clearMatching(
                (entry) =>
                    entry.ownerId === request.ownerId &&
                    entry.ref === request.sourcePdfPath &&
                    (request.invalidateRawCache === true ||
                        entry.revision !== request.documentRevision ||
                        !(request.retainPages ?? []).some((page) => page === entry.pageNumber)),
                true,
            );
            if (request.invalidateRawCache === true) {
                options.onInvalidateRef?.(request.sourcePdfPath);
            }
            return canceled;
        },

        onPreviewRaw(listener) {
            rawListeners.add(listener);
            return () => {
                rawListeners.delete(listener);
            };
        },

        async retireByRef(ref: string, clearRetained = true, invalidateCache = clearRetained) {
            await clearMatching((entry) => entry.ref === ref, clearRetained);
            if (invalidateCache) {
                options.onInvalidateRef?.(ref);
            }
        },

        async retireAll() {
            await clearMatching(() => true, true);
        },
    };
}
