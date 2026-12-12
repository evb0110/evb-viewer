import { shallowReadonly, shallowRef, type ShallowRef } from 'vue';
import {
    BROWSER_EXTENSION_LAUNCHED_DOCUMENT_STATE_KEY,
    BROWSER_EXTENSION_OPEN_NATIVELY_MESSAGE,
    readBrowserExtensionDocumentUrl,
    removeBrowserExtensionDocumentUrl,
    type IBrowserExtensionOpenNativelyRequest,
} from '@contracts/browserExtensionLaunch';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { getDocumentRefBaseName } from '@app/utils/documentRef';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';

const DJVU_FILE_EXTENSION_PATTERN = /\.djvu?$/iu;
const PROGRESS_THROTTLE_MS = 100;
const ETA_MIN_ELAPSED_MS = 500;

export interface IBrowserExtensionLaunchProgress {
    readonly receivedBytes: number;
    readonly totalBytes: number | null;
    readonly percent: number | null;
    readonly estimatedRemainingMs: number | null;
}

export interface IBrowserExtensionLaunchSnapshot {
    readonly sourceUrl: string;
    readonly fileName: string;
    readonly host: string | null;
    readonly isDjvu: boolean;
    readonly isDownloading: boolean;
    readonly isOpeningInChrome: boolean;
    readonly progress: IBrowserExtensionLaunchProgress;
}

export interface IBrowserExtensionPrefetchedLaunch {
    readonly url: string;
    readonly controller: AbortController;
    readonly response: Promise<Response>;
}

/** UI-facing take-once handle claimed by the startup tab. */
export interface IBrowserExtensionLaunchHandle {
    readonly snapshot: Readonly<ShallowRef<IBrowserExtensionLaunchSnapshot>>;
    readonly document: Promise<TDocumentRef | null>;
    readonly abortSignal: AbortSignal;
    cancel(): void;
    openInChrome(): Promise<boolean>;
    abort(owner?: symbol): void;
    markOpened(ref: TDocumentRef, owner?: symbol): void;
    markOpenFailed(ref: TDocumentRef, owner?: symbol): void;
}

/** Internal launch session shared between browserPlatform boot and openBrowserExtensionDocument. */
export interface IBrowserExtensionLaunchSession extends IBrowserExtensionLaunchHandle {
    readonly sourceUrl: string | null;
    readonly rememberedRef: TDocumentRef | null;
    readonly prefetched: IBrowserExtensionPrefetchedLaunch | undefined;
    readonly isUserCancelled: () => boolean;
    readonly isOpeningInChromeRequested: () => boolean;
    readonly canAutoHandBack: () => boolean;
    setMetadata(patch: { fileName?: string; isDjvu?: boolean; totalBytes?: number | null }): void;
    setDownloading(downloading: boolean): void;
    reportProgress(receivedBytes: number, totalBytes: number | null, force?: boolean): void;
    setNewDocumentCleanup(cleanup: (ref: TDocumentRef) => Promise<void>): void;
    resolveDocument(ref: TDocumentRef | null, options?: { createdByLaunch?: boolean }): void;
    fail(error: unknown): void;
}

interface IOwnershipControls {
    assignOwner(owner: symbol | null): void;
    isPreservable(): boolean;
}

let pendingLaunch: IBrowserExtensionLaunchSession | null = null;
let preservedLaunch: IBrowserExtensionLaunchSession | null = null;
let activeLaunch: IBrowserExtensionLaunchSession | null = null;
let autoHandBackGuard: (() => boolean) | null = null;
const ownershipControls = new WeakMap<IBrowserExtensionLaunchSession, IOwnershipControls>();

function readHistoryStateRecord(): Record<string, unknown> {
    if (typeof history === 'undefined') {
        return {};
    }
    const state: unknown = history.state;
    return typeof state === 'object' && state !== null ? { ...state } : {};
}

export function readRememberedExtensionDocumentRef(): TDocumentRef | null {
    return parseDocumentRef(readHistoryStateRecord()[BROWSER_EXTENSION_LAUNCHED_DOCUMENT_STATE_KEY]);
}

function rememberBrowserExtensionLaunchedDocument(ref: TDocumentRef) {
    if (typeof history === 'undefined') {
        return;
    }
    history.replaceState(
        {
            ...readHistoryStateRecord(),
            [BROWSER_EXTENSION_LAUNCHED_DOCUMENT_STATE_KEY]: ref,
        },
        '',
    );
}

/** Removes `?file=` from the address bar and clears the remembered extension ref while keeping router state. */
function clearBrowserExtensionLaunchUrl() {
    if (typeof history === 'undefined' || typeof location === 'undefined') {
        return;
    }
    const state = readHistoryStateRecord();
    Reflect.deleteProperty(state, BROWSER_EXTENSION_LAUNCHED_DOCUMENT_STATE_KEY);
    history.replaceState(state, '', removeBrowserExtensionDocumentUrl(location.href));
}

export function abortPrefetchedExtensionResponse(prefetched: IBrowserExtensionPrefetchedLaunch | undefined) {
    if (!prefetched) {
        return;
    }
    prefetched.controller.abort();
    void prefetched.response.then((response) => response.body?.cancel()).catch(() => undefined);
}

/** Asks the Chrome extension service worker to hand the tab back to Chrome natively. */
export async function openBrowserExtensionUrlNatively(url: string): Promise<boolean> {
    const chromeApi: unknown = Reflect.get(globalThis, 'chrome');
    const runtime: unknown = typeof chromeApi === 'object' && chromeApi !== null ? Reflect.get(chromeApi, 'runtime') : null;
    const sendMessage: unknown = typeof runtime === 'object' && runtime !== null ? Reflect.get(runtime, 'sendMessage') : null;
    if (typeof sendMessage !== 'function') {
        return false;
    }
    const request: IBrowserExtensionOpenNativelyRequest = {
        type: BROWSER_EXTENSION_OPEN_NATIVELY_MESSAGE,
        url,
    };
    try {
        const result: unknown = await Reflect.apply(sendMessage, runtime, [request]);
        return result === true;
    } catch {
        return false;
    }
}

/** Registers a workspace-level guard preventing background download failures from navigating away from other tabs or dirty work. */
export function setBrowserExtensionAutoHandBackGuard(guard: (() => boolean) | null) {
    autoHandBackGuard = guard;
    return () => {
        if (autoHandBackGuard === guard) {
            autoHandBackGuard = null;
        }
    };
}

function decodeFileName(value: string) {
    try {
        return decodeURIComponent(value);
    } catch {
        return value;
    }
}

function readInitialLaunchFileName(documentUrl: string | null, rememberedRef: TDocumentRef | null) {
    if (rememberedRef) {
        return getDocumentRefBaseName(rememberedRef) ?? 'document';
    }
    if (!documentUrl) {
        return 'document';
    }
    try {
        const segment = new URL(documentUrl).pathname.split('/').findLast(Boolean);
        return segment ? decodeFileName(segment) : 'document';
    } catch {
        return 'document';
    }
}

function readLaunchHost(documentUrl: string | null) {
    if (!documentUrl) {
        return null;
    }
    try {
        const parsed = new URL(documentUrl);
        return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? parsed.host || null : null;
    } catch {
        return null;
    }
}

function computeProgress(
    receivedBytes: number,
    totalBytes: number | null,
    startedAt: number,
    now: number,
): IBrowserExtensionLaunchProgress {
    const safeReceived = Math.max(0, Math.floor(receivedBytes));
    const safeTotal = totalBytes !== null && Number.isFinite(totalBytes) && totalBytes > 0 ? Math.floor(totalBytes) : null;
    const percent = safeTotal !== null ? Math.min(100, Math.max(0, Math.round((safeReceived / safeTotal) * 100))) : null;
    let estimatedRemainingMs: number | null = null;
    if (safeTotal !== null && safeReceived > 0 && safeReceived < safeTotal) {
        const elapsedMs = now - startedAt;
        if (elapsedMs >= ETA_MIN_ELAPSED_MS) {
            const bytesPerMs = safeReceived / elapsedMs;
            if (bytesPerMs > 0) {
                estimatedRemainingMs = Math.max(0, Math.round((safeTotal - safeReceived) / bytesPerMs));
            }
        }
    }
    return {
        receivedBytes: safeReceived,
        totalBytes: safeTotal,
        percent,
        estimatedRemainingMs,
    };
}

function createPrefetchedLaunch(documentUrl: string, controller: AbortController): IBrowserExtensionPrefetchedLaunch | undefined {
    if (typeof fetch !== 'function') {
        return undefined;
    }
    try {
        const protocol = new URL(documentUrl).protocol;
        if (protocol !== 'http:' && protocol !== 'https:') {
            return undefined;
        }
    } catch {
        return undefined;
    }
    const response = fetch(documentUrl, {
        credentials: 'include',
        signal: controller.signal,
    });
    // Rejections are observed when openBrowserExtensionDocument awaits the response;
    // suppress an unhandled rejection if boot fails or is aborted before handoff.
    void response.catch(() => undefined);
    return {
        url: documentUrl,
        controller,
        response,
    };
}

export function createBrowserExtensionLaunchSession(options?: {
    documentUrl?: string | null;
    rememberedRef?: TDocumentRef | null;
    prefetched?: IBrowserExtensionPrefetchedLaunch | undefined;
}): IBrowserExtensionLaunchSession {
    const rememberedRef = options?.rememberedRef !== undefined ? options.rememberedRef : readRememberedExtensionDocumentRef();
    const documentUrl = options?.documentUrl !== undefined ? options.documentUrl : readBrowserExtensionDocumentUrl(location.href);
    const controller = options?.prefetched?.controller ?? new AbortController();
    const prefetched =
        options?.prefetched !== undefined
            ? options.prefetched
            : !rememberedRef && documentUrl
              ? createPrefetchedLaunch(documentUrl, controller)
              : undefined;
    const initialFileName = readInitialLaunchFileName(documentUrl, rememberedRef);
    const initialHost = readLaunchHost(documentUrl);
    const startedAt = Date.now();
    let lastProgressUpdateAt = 0;

    const snapshotState = shallowRef<IBrowserExtensionLaunchSnapshot>({
        sourceUrl: documentUrl ?? '',
        fileName: initialFileName,
        host: initialHost,
        isDjvu: DJVU_FILE_EXTENSION_PATTERN.test(initialFileName),
        isDownloading: !rememberedRef && Boolean(documentUrl),
        isOpeningInChrome: false,
        progress: {
            receivedBytes: 0,
            totalBytes: null,
            percent: null,
            estimatedRemainingMs: null,
        },
    });

    const deferred = Promise.withResolvers<TDocumentRef | null>();
    // Prevent unhandled rejections if the launch fails before a tab claims it.
    void deferred.promise.catch(() => undefined);

    let settled = false;
    let openedInWorkspace = false;
    let userCancelled = false;
    let currentOwner: symbol | null = null;
    let openInChromePromise: Promise<boolean> | null = null;
    let createdRef: TDocumentRef | null = null;
    let cleanupNewDocument: ((ref: TDocumentRef) => Promise<void>) | null = null;

    function updateSnapshot(patch: Partial<IBrowserExtensionLaunchSnapshot>) {
        snapshotState.value = {
            ...snapshotState.value,
            ...patch,
        };
    }

    function clearLiveSlots(includePending: boolean) {
        if (includePending && pendingLaunch === session) {
            pendingLaunch = null;
        }
        if (includePending && preservedLaunch === session) {
            preservedLaunch = null;
        }
        if (includePending && activeLaunch === session) {
            activeLaunch = null;
        }
    }

    // Keep settled handles in `pendingLaunch` until the startup tab claims them
    // (or explicit abort/cancel clears them), so fast reloads and early failures
    // that settle before tab setup are never dropped.
    function settleResolve(ref: TDocumentRef | null, includePending = false) {
        if (settled) {
            return;
        }
        settled = true;
        clearLiveSlots(includePending);
        updateSnapshot({ isDownloading: false, isOpeningInChrome: false });
        deferred.resolve(ref);
    }

    function settleReject(error: unknown, includePending = false) {
        if (settled) {
            return;
        }
        settled = true;
        clearLiveSlots(includePending);
        updateSnapshot({ isDownloading: false, isOpeningInChrome: false });
        deferred.reject(error instanceof Error ? error : new Error(String(error)));
    }

    function stopNetwork() {
        controller.abort();
        abortPrefetchedExtensionResponse(prefetched);
    }

    function cleanupUnopenedCreatedDocument() {
        if (openedInWorkspace || !createdRef) {
            return;
        }
        const refToRemove = createdRef;
        createdRef = null;
        void cleanupNewDocument?.(refToRemove);
    }

    const session: IBrowserExtensionLaunchSession = {
        snapshot: shallowReadonly(snapshotState),
        document: deferred.promise,
        abortSignal: controller.signal,
        sourceUrl: documentUrl,
        rememberedRef,
        prefetched,
        isUserCancelled: () => userCancelled,
        isOpeningInChromeRequested: () => openInChromePromise !== null,
        canAutoHandBack: () => (autoHandBackGuard ? autoHandBackGuard() : true),
        setMetadata(patch) {
            const nextFileName = patch.fileName ?? snapshotState.value.fileName;
            const nextIsDjvu = patch.isDjvu ?? DJVU_FILE_EXTENSION_PATTERN.test(nextFileName);
            const nextProgress =
                patch.totalBytes !== undefined
                    ? computeProgress(snapshotState.value.progress.receivedBytes, patch.totalBytes, startedAt, Date.now())
                    : snapshotState.value.progress;
            updateSnapshot({
                fileName: nextFileName,
                isDjvu: nextIsDjvu,
                progress: nextProgress,
            });
        },
        setDownloading(downloading) {
            if (snapshotState.value.isDownloading !== downloading) {
                updateSnapshot({ isDownloading: downloading });
            }
        },
        reportProgress(receivedBytes, totalBytes, force = false) {
            if (settled || controller.signal.aborted) {
                return;
            }
            const now = Date.now();
            if (!force && lastProgressUpdateAt > 0 && now - lastProgressUpdateAt < PROGRESS_THROTTLE_MS) {
                return;
            }
            lastProgressUpdateAt = now;
            updateSnapshot({
                progress: computeProgress(receivedBytes, totalBytes, startedAt, now),
            });
        },
        setNewDocumentCleanup(cleanup) {
            cleanupNewDocument = cleanup;
        },
        resolveDocument(ref, resolveOptions) {
            if (resolveOptions?.createdByLaunch && ref) {
                createdRef = ref;
            }
            settleResolve(ref);
        },
        fail(error) {
            stopNetwork();
            settleReject(error);
        },
        cancel() {
            if (userCancelled) {
                return;
            }
            userCancelled = true;
            stopNetwork();
            clearBrowserExtensionLaunchUrl();
            clearLiveSlots(true);
            cleanupUnopenedCreatedDocument();
            settleResolve(null, true);
        },
        openInChrome() {
            if (openInChromePromise) {
                return openInChromePromise;
            }
            if (!documentUrl) {
                settleReject(new Error('No document URL is available for Chrome hand-back'));
                return Promise.resolve(false);
            }
            stopNetwork();
            updateSnapshot({ isOpeningInChrome: true });
            openInChromePromise = openBrowserExtensionUrlNatively(documentUrl).then((handedBack) => {
                if (handedBack) {
                    settleResolve(null);
                } else {
                    settleReject(new Error('Chrome did not take over the document'));
                }
                return handedBack;
            });
            return openInChromePromise;
        },
        abort(owner?: symbol) {
            if (owner !== undefined && owner !== currentOwner) {
                return;
            }
            stopNetwork();
            clearLiveSlots(true);
            cleanupUnopenedCreatedDocument();
            settleResolve(null, true);
        },
        markOpened(ref, owner?: symbol) {
            if (owner !== undefined && owner !== currentOwner) {
                return;
            }
            openedInWorkspace = true;
            createdRef = null;
            if (activeLaunch === session) {
                activeLaunch = null;
            }
            rememberBrowserExtensionLaunchedDocument(ref);
        },
        markOpenFailed(ref, owner?: symbol) {
            if (owner !== undefined && owner !== currentOwner) {
                return;
            }
            if (activeLaunch === session) {
                activeLaunch = null;
            }
            if (createdRef === ref) {
                createdRef = null;
                void cleanupNewDocument?.(ref);
            }
        },
    };

    ownershipControls.set(session, {
        assignOwner(owner) {
            currentOwner = owner;
        },
        isPreservable() {
            return !openedInWorkspace && !userCancelled && !controller.signal.aborted && rememberedRef === null;
        },
    });

    return session;
}

/**
 * Registers the single take-once extension launch for this page during plugin
 * boot, overlapping HTTP fetch with loading the browser platform shell.
 */
export function startBrowserExtensionLaunch(): IBrowserExtensionLaunchSession | undefined {
    if (!isBrowserExtensionPage()) {
        return undefined;
    }
    const rememberedRef = readRememberedExtensionDocumentRef();
    const documentUrl = readBrowserExtensionDocumentUrl(location.href);
    if (!rememberedRef && !documentUrl) {
        return undefined;
    }
    if (pendingLaunch) {
        pendingLaunch.abort();
        pendingLaunch = null;
    }
    if (preservedLaunch) {
        preservedLaunch.abort();
        preservedLaunch = null;
    }
    const session = createBrowserExtensionLaunchSession({ documentUrl, rememberedRef });
    pendingLaunch = session;
    activeLaunch = session;
    return session;
}

/**
 * Detaches an in-flight fresh extension launch from the startup placeholder tab
 * before checkpoint recovery replaces the tab graph, keeping it out of
 * `pendingLaunch` so restored tabs cannot claim it. Call `resume()` after
 * recovery completes to make it claimable by a newly created dedicated tab, or
 * `discard()` if the shell unmounts before recovery finishes.
 */
export function preserveBrowserExtensionLaunchForRecovery(): { resume(): boolean; discard(): void } | null {
    const current = activeLaunch ?? pendingLaunch;
    if (!current || !ownershipControls.get(current)?.isPreservable()) {
        return null;
    }
    if (pendingLaunch === current) {
        pendingLaunch = null;
    }
    ownershipControls.get(current)?.assignOwner(null);
    preservedLaunch = current;
    return {
        resume() {
            if (preservedLaunch !== current) {
                return false;
            }
            preservedLaunch = null;
            if (!ownershipControls.get(current)?.isPreservable()) {
                return false;
            }
            pendingLaunch = current;
            return true;
        },
        discard() {
            if (preservedLaunch === current) {
                preservedLaunch = null;
                current.abort();
            }
        },
    };
}

/** Claims the startup extension launch handle once for the owning tab. */
export function takePendingBrowserExtensionLaunch(owner?: symbol): IBrowserExtensionLaunchHandle | null {
    const claimed = pendingLaunch;
    pendingLaunch = null;
    if (claimed) {
        ownershipControls.get(claimed)?.assignOwner(owner ?? null);
    }
    return claimed;
}
