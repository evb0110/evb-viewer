import type {
    IScanCleanupRawPreviewResult,
    IScanCleanupPreviewResult,
    TScanCleanupOutputHalf,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { useTimeoutFn } from '@vueuse/core';
import type { MaybeRefOrGetter } from 'vue';

export interface IScanCleanupPreviewPresentationPin {
    settledResultState: 'open' | 'loading' | 'committed';
    transitionKey: string;
}

type TScanCleanupPreviewPresentationAction = 'commit' | 'coalesce' | 'reject';

export interface IScanCleanupPreviewPresentationDecision {
    action: TScanCleanupPreviewPresentationAction;
    pin: IScanCleanupPreviewPresentationPin;
}

/**
 * A transition key changes only for a user/lifecycle/page transition. Detection
 * validity generations deliberately share it: provisional generations
 * coalesce behind the displayed frame, the first settled generation crosses
 * the pin once, and every later automatic generation is rejected.
 */
export function resolveScanCleanupPreviewPresentationCommit(
    current: IScanCleanupPreviewPresentationPin | null,
    transitionKey: string,
    settled: boolean,
): IScanCleanupPreviewPresentationDecision {
    if (current === null || current.transitionKey !== transitionKey) {
        return {
            action: 'commit',
            pin: {
                settledResultState: settled ? 'loading' : 'open',
                transitionKey,
            },
        };
    }
    if (current.settledResultState !== 'open') {
        return {
            action: 'reject',
            pin: current,
        };
    }
    if (!settled) {
        return {
            action: 'coalesce',
            pin: current,
        };
    }
    return {
        action: 'commit',
        pin: {
            ...current,
            settledResultState: 'loading',
        },
    };
}

export function commitScanCleanupPreviewPresentationSettle(
    current: IScanCleanupPreviewPresentationPin,
): IScanCleanupPreviewPresentationPin {
    return current.settledResultState === 'loading'
        ? {
              ...current,
              settledResultState: 'committed',
          }
        : current;
}

function resetScanCleanupPreviewPresentationSettle(current: IScanCleanupPreviewPresentationPin): IScanCleanupPreviewPresentationPin {
    return current.settledResultState === 'loading'
        ? {
              ...current,
              settledResultState: 'open',
          }
        : current;
}

export type TScanCleanupPreviewFrameRevealOutcome = 'published' | 'dropped';

interface IScanCleanupDisplayedFrameWaiter {
    abort?: () => void;
    resolve: (outcome: TScanCleanupPreviewFrameRevealOutcome) => void;
    result: IScanCleanupPreviewResult;
    signal?: AbortSignal;
}

export interface IScanCleanupPreviewImageSwap {
    currentUrl: string;
    entering: boolean;
    incomingUrl: string;
    outgoingUrl: string;
}

// The CSS crossfade is 150 ms today. Keep URL retirement bounded even when a
// browser skips transition events, for example when reduced motion disables
// the transition.
export const SCAN_CLEANUP_PREVIEW_IMAGE_SWAP_FALLBACK_MS = 250;

export function createPreviewImageSwap(currentUrl = ''): IScanCleanupPreviewImageSwap {
    return {
        currentUrl,
        entering: false,
        incomingUrl: '',
        outgoingUrl: '',
    };
}

export function queuePreviewImageSwap(
    state: IScanCleanupPreviewImageSwap,
    url: string,
    revoke: (url: string) => void,
): IScanCleanupPreviewImageSwap {
    if (!state.currentUrl) {
        return createPreviewImageSwap(url);
    }
    if (state.incomingUrl) {
        revoke(state.incomingUrl);
    }
    if (state.outgoingUrl) {
        revoke(state.outgoingUrl);
    }
    return {
        currentUrl: state.currentUrl,
        entering: false,
        incomingUrl: url,
        outgoingUrl: '',
    };
}

export function loadPreviewImageSwap(state: IScanCleanupPreviewImageSwap, url: string) {
    if (!url || state.incomingUrl !== url) {
        return state;
    }
    return {
        currentUrl: url,
        entering: true,
        incomingUrl: '',
        outgoingUrl: state.currentUrl,
    };
}

export function completePreviewImageSwap(state: IScanCleanupPreviewImageSwap, url: string, revoke: (url: string) => void) {
    if (!state.entering || state.currentUrl !== url) {
        return state;
    }
    if (state.outgoingUrl) {
        revoke(state.outgoingUrl);
    }
    return createPreviewImageSwap(state.currentUrl);
}

function disposePreviewImageSwap(state: IScanCleanupPreviewImageSwap, revoke: (url: string) => void) {
    for (const url of new Set([state.currentUrl, state.incomingUrl, state.outgoingUrl])) {
        if (url) {
            revoke(url);
        }
    }
}

function pngUrl(bytes: Uint8Array) {
    // Blob already copies what it is handed, so the page-sized copy that used
    // to be made first was pure waste. The branch narrows rather than copies:
    // bytes off the IPC boundary are always ArrayBuffer-backed, and the view
    // shares them.
    const view =
        bytes.buffer instanceof ArrayBuffer ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength) : new Uint8Array(bytes);
    return URL.createObjectURL(new Blob([view], { type: 'image/png' }));
}

/**
 * One frame the pane shows or is preparing: the cleaned result, the
 * presentation it was captured under and one blob URL per output half.
 */
export interface IScanCleanupPreviewFrame<TPresentation> {
    presentation: TPresentation;
    result: IScanCleanupPreviewResult;
    transitionKey: string;
    urls: Readonly<Partial<Record<TScanCleanupOutputHalf, string>>>;
}

interface IScanCleanupIncomingFrame<TPresentation> extends IScanCleanupPreviewFrame<TPresentation> {
    kind: 'forced' | 'initial' | 'provisional' | 'settled';
    loaded: Set<TScanCleanupOutputHalf>;
}

export interface IUseScanCleanupPreviewFrameOwnerOptions<TPresentation> {
    result: MaybeRefOrGetter<IScanCleanupPreviewResult | null>;
    rawResult?: MaybeRefOrGetter<IScanCleanupRawPreviewResult | null>;
    detailResult?: MaybeRefOrGetter<IScanCleanupPreviewResult | null>;
    captureFramePresentation?: () => TPresentation;
    presentationTransitionKey?: MaybeRefOrGetter<string | undefined> | undefined;
    frameIsSettled?: (presentation: TPresentation) => boolean;
    /**
     * While true the presented frame stays: a gesture reads one frame from
     * pointer-down to pointer-up. A frame that loads meanwhile waits, and a
     * newer one replaces it, so the pane never holds a third generation.
     */
    holdPresented?: MaybeRefOrGetter<boolean>;
    /** Allow a current partial plan through without consuming its future settlement. */
    revealProvisional?: MaybeRefOrGetter<boolean>;
    onPresentedChanged?: (hadPreviousFrame: boolean) => void;
}

/**
 * The preview pane's one frame owner. It holds one presented frame and at
 * most one incoming frame; an incoming frame decodes off screen and replaces
 * the presented one in a single step once every half has loaded, and every
 * frame it retires gives its blob URLs back at once.
 */
export const useScanCleanupPreviewFrameOwner = <TPresentation = undefined>(
    options: IUseScanCleanupPreviewFrameOwnerOptions<TPresentation>,
) => {
    const { t } = useTypedI18n();
    const result = options.result;
    const rawResult = options.rawResult ?? options.result;
    const detailResult = options.detailResult ?? (() => null);
    const captureFramePresentation = options.captureFramePresentation ?? (() => undefined as TPresentation);
    const frameIsSettled = options.frameIsSettled ?? (() => true);
    const presentationTransitionKey = options.presentationTransitionKey;
    const rawPixelSwap = shallowRef(createPreviewImageSwap());
    const rawPixelSwapCompletion = useTimeoutFn((url: string) => completeRawPixelSwap(url), SCAN_CLEANUP_PREVIEW_IMAGE_SWAP_FALLBACK_MS, {
        immediate: false,
    });
    const presentedFrame = shallowRef<IScanCleanupPreviewFrame<TPresentation> | null>(null);
    const incomingFrame = shallowRef<IScanCleanupIncomingFrame<TPresentation> | null>(null);
    const presentedFrameCurrent = computed(() => {
        const liveResult = toRaw(toValue(result));
        return liveResult !== null && presentedFrame.value?.result === liveResult;
    });
    const incomingPixels = computed(() =>
        (Object.entries(incomingFrame.value?.urls ?? {}) as Array<[TScanCleanupOutputHalf, string]>).map(([half, url]) => ({ half, url })),
    );
    const cleanedFrameError = ref('');
    const detailPixelUrls = reactive<Partial<Record<TScanCleanupOutputHalf, string>>>({});
    let presentationPin: IScanCleanupPreviewPresentationPin | null = null;
    let unscopedFrameGeneration = 0;
    const displayedFrameWaiters: IScanCleanupDisplayedFrameWaiter[] = [];

    function revokeBlobUrl(url: string) {
        URL.revokeObjectURL(url);
    }

    function createFrameUrls(frameResult: IScanCleanupPreviewResult) {
        const urls: Partial<Record<TScanCleanupOutputHalf, string>> = {};
        for (const output of frameResult.outputs) {
            urls[output.metadata.half] = pngUrl(output.imageData);
        }
        return urls;
    }

    function revokeFrameUrls(frame: IScanCleanupPreviewFrame<TPresentation>) {
        for (const url of Object.values(frame.urls)) {
            if (url) {
                revokeBlobUrl(url);
            }
        }
    }

    function resolveDisplayedFrameWaiters(frameResult: IScanCleanupPreviewResult, outcome: TScanCleanupPreviewFrameRevealOutcome) {
        for (let index = displayedFrameWaiters.length - 1; index >= 0; index -= 1) {
            const waiter = displayedFrameWaiters[index];
            if (waiter?.result !== frameResult) {
                continue;
            }
            displayedFrameWaiters.splice(index, 1);
            if (waiter.signal && waiter.abort) {
                waiter.signal.removeEventListener('abort', waiter.abort);
            }
            waiter.resolve(outcome);
        }
    }

    function retireIncomingFrame() {
        const retired = incomingFrame.value;
        if (retired === null) {
            return;
        }
        incomingFrame.value = null;
        revokeFrameUrls(retired);
        resolveDisplayedFrameWaiters(retired.result, 'dropped');
    }

    function retirePresentedFrame() {
        const retired = presentedFrame.value;
        presentedFrame.value = null;
        if (retired !== null) {
            revokeFrameUrls(retired);
        }
    }

    function present(frame: IScanCleanupIncomingFrame<TPresentation>) {
        const previous = presentedFrame.value;
        presentedFrame.value = {
            presentation: frame.presentation,
            result: frame.result,
            transitionKey: frame.transitionKey,
            urls: frame.urls,
        };
        if (previous !== null) {
            revokeFrameUrls(previous);
        }
        if (frame.kind === 'settled' && presentationPin?.transitionKey === frame.transitionKey) {
            presentationPin = commitScanCleanupPreviewPresentationSettle(presentationPin);
        }
        resolveDisplayedFrameWaiters(frame.result, 'published');
        options.onPresentedChanged?.(previous !== null);
    }

    const revealProvisional = computed(() => toValue(options.revealProvisional) === true);
    function commitIncomingFrame() {
        const frame = incomingFrame.value;
        if (
            frame === null ||
            (frame.kind === 'provisional' &&
                (!revealProvisional.value ||
                    frame.result !== toRaw(toValue(result)) ||
                    frame.transitionKey !== toValue(presentationTransitionKey))) ||
            toValue(options.holdPresented) === true ||
            !frame.result.outputs.every((output) => frame.loaded.has(output.metadata.half))
        ) {
            return;
        }
        // The frame moves from incoming to presented; its URLs stay live.
        incomingFrame.value = null;
        present(frame);
    }

    function receiveFrame(frame: Omit<IScanCleanupIncomingFrame<TPresentation>, 'loaded' | 'urls'>) {
        if (presentedFrame.value === null) {
            present({ ...frame, loaded: new Set(), urls: createFrameUrls(frame.result) });
            return;
        }
        incomingFrame.value = { ...frame, loaded: new Set(), urls: createFrameUrls(frame.result) };
        commitIncomingFrame();
    }

    function loadIncomingPixel(half: TScanCleanupOutputHalf, url: string) {
        const frame = incomingFrame.value;
        if (frame === null || frame.urls[half] !== url) {
            return;
        }
        frame.loaded.add(half);
        commitIncomingFrame();
    }

    function failIncomingPixel(half: TScanCleanupOutputHalf, url: string) {
        const failedFrame = incomingFrame.value;
        if (failedFrame === null || failedFrame.urls[half] !== url) {
            return;
        }
        retireIncomingFrame();
        if (failedFrame.kind === 'settled' && presentationPin?.transitionKey === failedFrame.transitionKey) {
            presentationPin = resetScanCleanupPreviewPresentationSettle(presentationPin);
        }
        cleanedFrameError.value = t('scanCleanup.preview.cleanedImageDecodeFailed');
    }

    function loadRawPixelSwap(url: string) {
        const next = loadPreviewImageSwap(rawPixelSwap.value, url);
        if (next === rawPixelSwap.value) {
            return;
        }
        rawPixelSwap.value = next;
        rawPixelSwapCompletion.stop();
        rawPixelSwapCompletion.start(url);
    }

    function completeRawPixelSwap(url: string) {
        const next = completePreviewImageSwap(rawPixelSwap.value, url, revokeBlobUrl);
        if (next === rawPixelSwap.value) {
            return;
        }
        rawPixelSwapCompletion.stop();
        rawPixelSwap.value = next;
    }

    function revokeHalfUrls(urls: Partial<Record<TScanCleanupOutputHalf, string>>) {
        for (const half of Object.keys(urls) as TScanCleanupOutputHalf[]) {
            const url = urls[half];
            if (url) {
                revokeBlobUrl(url);
            }
            Reflect.deleteProperty(urls, half);
        }
    }

    function queueCleanedFrame(nextResult: IScanCleanupPreviewResult, transitionKey: string) {
        const presentation = captureFramePresentation();
        const settled = frameIsSettled(presentation);
        // Decide before allocating any blob URLs. Once a key is pinned, later
        // generations are terminally rejected and never enter image preload.
        const decision = resolveScanCleanupPreviewPresentationCommit(presentationPin, transitionKey, settled);
        presentationPin = decision.pin;
        if (decision.action === 'reject') {
            return;
        }
        cleanedFrameError.value = '';
        // A frame the main process could not match to the document's page size
        // holds no page size worth keeping still: the first matched one replaces
        // it rather than waiting for detection to settle.
        const presented = presentedFrame.value;
        const replacesUnmatchedFrame =
            presented?.transitionKey === transitionKey &&
            presented.result.outputs.some((output) => output.metadata.canvasPolicy === 'intrinsic') &&
            nextResult.outputs.every((output) => output.metadata.canvasPolicy !== 'intrinsic');
        const incoming = incomingFrame.value;
        const supersedesUncommittedInitial =
            decision.action === 'coalesce' &&
            (replacesUnmatchedFrame || (incoming?.kind === 'initial' && incoming.transitionKey === transitionKey));
        retireIncomingFrame();
        receiveFrame({
            kind: supersedesUncommittedInitial
                ? 'initial'
                : decision.action === 'coalesce'
                  ? 'provisional'
                  : settled
                    ? 'settled'
                    : 'initial',
            presentation,
            result: nextResult,
            transitionKey,
        });
    }

    function revealLatestFrame(signal?: AbortSignal): Promise<TScanCleanupPreviewFrameRevealOutcome> {
        const latestResult = toRaw(toValue(result));
        if (!latestResult || latestResult === presentedFrame.value?.result) {
            return Promise.resolve('published');
        }
        if (signal?.aborted) {
            return Promise.resolve('dropped');
        }
        const resolvedTransitionKey = presentationTransitionKey === undefined ? undefined : toValue(presentationTransitionKey);
        const transitionKey =
            resolvedTransitionKey === undefined ? `run-reveal:${String(++unscopedFrameGeneration)}` : resolvedTransitionKey;
        retireIncomingFrame();
        presentationPin = {
            settledResultState: 'committed',
            transitionKey,
        };
        cleanedFrameError.value = '';
        let waiter: IScanCleanupDisplayedFrameWaiter;
        const revealed = new Promise<TScanCleanupPreviewFrameRevealOutcome>((resolve) => {
            waiter = {
                resolve,
                result: latestResult,
                ...(signal === undefined ? {} : { signal }),
            };
            waiter.abort = () => {
                const index = displayedFrameWaiters.indexOf(waiter);
                if (index < 0) {
                    return;
                }
                displayedFrameWaiters.splice(index, 1);
                if (incomingFrame.value?.result === latestResult) {
                    retireIncomingFrame();
                }
                resolve('dropped');
            };
            displayedFrameWaiters.push(waiter);
            signal?.addEventListener('abort', waiter.abort, { once: true });
        });
        receiveFrame({
            kind: 'forced',
            presentation: captureFramePresentation(),
            result: latestResult,
            transitionKey,
        });
        return revealed;
    }

    watch([() => toValue(options.holdPresented) === true, revealProvisional], ([held]) => {
        if (!held) {
            commitIncomingFrame();
        }
    });

    watch(
        () => toValue(rawResult),
        (nextResult) => {
            rawPixelSwapCompletion.stop();
            if (!nextResult) {
                disposePreviewImageSwap(rawPixelSwap.value, revokeBlobUrl);
                rawPixelSwap.value = createPreviewImageSwap();
                return;
            }
            rawPixelSwap.value = queuePreviewImageSwap(rawPixelSwap.value, pngUrl(nextResult.rawImageData), revokeBlobUrl);
        },
        { immediate: true },
    );

    watch(
        [() => toRaw(toValue(result)), () => (presentationTransitionKey === undefined ? undefined : toValue(presentationTransitionKey))],
        ([nextResult, scopedTransitionKey]) => {
            if (!nextResult) {
                retireIncomingFrame();
                retirePresentedFrame();
                presentationPin = null;
                cleanedFrameError.value = '';
                return;
            }
            queueCleanedFrame(nextResult, scopedTransitionKey ?? `unscoped:${String(++unscopedFrameGeneration)}`);
        },
        { immediate: true },
    );

    watch(
        () => toValue(detailResult),
        (nextResult) => {
            revokeHalfUrls(detailPixelUrls);
            for (const output of nextResult?.outputs ?? []) {
                detailPixelUrls[output.metadata.half] = pngUrl(output.imageData);
            }
        },
        { immediate: true },
    );

    onBeforeUnmount(() => {
        disposePreviewImageSwap(rawPixelSwap.value, revokeBlobUrl);
        rawPixelSwap.value = createPreviewImageSwap();
        retireIncomingFrame();
        retirePresentedFrame();
        revokeHalfUrls(detailPixelUrls);
        for (const waiter of displayedFrameWaiters.splice(0)) {
            if (waiter.signal && waiter.abort) {
                waiter.signal.removeEventListener('abort', waiter.abort);
            }
            waiter.resolve('dropped');
        }
    });

    return {
        cleanedFrameError,
        completeRawPixelSwap,
        detailPixelUrls,
        failIncomingPixel,
        incomingPixels,
        loadIncomingPixel,
        loadRawPixelSwap,
        presentedFrame,
        presentedFrameCurrent,
        rawPixelSwap,
        revealLatestFrame,
    };
};
