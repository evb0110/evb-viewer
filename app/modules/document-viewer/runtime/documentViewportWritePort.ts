import type { Ref } from 'vue';
import type { TDocumentWheelIntent } from '@app/modules/document-viewer/input/documentWheelInteraction';
import {
    createWheelGestureStream,
    WHEEL_GESTURE_IDLE_MS,
    type IWheelGesturePacket,
} from '@app/modules/document-viewer/input/createWheelGestureStream';
import { documentViewportScrollActivity } from '@app/modules/document-viewer/runtime/documentViewportScrollActivity';

export interface IDocumentViewportIntentFence {
    readonly intentId: string;
    /** The source the intent was begun for; it cannot land on another. */
    readonly source: object | null;
    readonly interactionEpoch: number;
    readonly sequence: number;
}

export interface IDocumentViewportWrite {
    intent: IDocumentViewportIntentFence;
    reason: string;
    left?: number;
    top?: number;
}

export interface IDocumentViewportWritePort {
    beginIntent(intentId: string): IDocumentViewportIntentFence;
    apply(container: HTMLElement, write: IDocumentViewportWrite): boolean;
    consumeAuthorityScroll(container: HTMLElement): boolean;
    /**
     * The view's only physical-interaction epoch. It advances on reader input
     * and reader commands, never on the viewer's own writes, their echoes,
     * clamps or the residue of a superseded gesture.
     */
    getInteractionEpoch(): number;
    /** The same epoch as a reactive value, for effects that re-run on reader input. */
    readonly interactionEpochSignal: Readonly<Ref<number>>;
    observeUserInteraction(container?: HTMLElement): void;
    observeUserScroll(container: HTMLElement): void;
    /** A zoom wheel packet: the start of a zoom gesture is one reader interaction. */
    observeZoomPacket(packet: IWheelGesturePacket, container?: HTMLElement): void;
    /**
     * Declares an explicit command newer than any wheel gesture still emitting
     * packets. That gesture becomes residue: it can neither cancel the command
     * nor move the viewport.
     */
    fenceCommandAgainstLiveGesture(nowMs?: number): void;
    /** Classifies a scroll-intent wheel packet against the command fence. */
    observeWheelPacket(packet: IWheelGesturePacket): TDocumentWheelPacketOwner;
    isCommandResidueLive(): boolean;
    /** True while residue must not scroll the viewport. */
    readonly userScrollSuppressed: Readonly<Ref<boolean>>;
    /**
     * The view is gone. Stops every pending frame and timer, settles, and
     * refuses later writes without throwing, so late callers stay harmless.
     */
    retire(): void;
}

export interface IDocumentViewportWritePortOptions {
    /** The source this port writes for. Omitted for ports with one fixed content. */
    readSource?: () => object | null;
}

/**
 * `adopted-user-input` is user input the viewer has to scroll by hand, because
 * its sequence began while user scrolling was suppressed.
 */
export type TDocumentWheelPacketOwner = 'command-residue' | 'user-input' | 'adopted-user-input';

const DOCUMENT_VIEWPORT_PANE_RELOCATION_SCROLL_FENCE_ATTRIBUTE = 'data-document-viewport-pane-relocation-scroll-fence';

/**
 * Marks a pane before its persistent DOM subtree is moved by Teleport.
 * Browsers can emit a trusted scroll event for the native offset reset caused
 * by that move, before the workspace can restore the semantic position.
 */
export function fenceDocumentViewportPaneRelocationScroll(element: HTMLElement) {
    element.setAttribute(DOCUMENT_VIEWPORT_PANE_RELOCATION_SCROLL_FENCE_ATTRIBUTE, '');
}

export function clearDocumentViewportPaneRelocationScrollFence(element: HTMLElement) {
    element.removeAttribute(DOCUMENT_VIEWPORT_PANE_RELOCATION_SCROLL_FENCE_ATTRIBUTE);
}

export function consumeDocumentViewportPaneRelocationScrollFence(element: HTMLElement) {
    const fence = element.closest<HTMLElement>(`[${DOCUMENT_VIEWPORT_PANE_RELOCATION_SCROLL_FENCE_ATTRIBUTE}]`);
    if (!fence) {
        return false;
    }
    clearDocumentViewportPaneRelocationScrollFence(fence);
    return true;
}

function resolveAuthoredOffset(value: number | undefined, current: number, scrollSize: number, clientSize: number) {
    if (value === undefined) {
        return current;
    }
    const maxOffset = scrollSize - clientSize;
    if (!Number.isFinite(maxOffset)) {
        return value;
    }
    return Math.min(Math.max(0, value), Math.max(0, maxOffset));
}

/**
 * The sole programmatic viewport writer shared by every document source and
 * rendering feature pack mounted in DocumentViewerChassis.
 */
/**
 * How long a restored viewport is still treated as not natively scrollable,
 * on top of two animation frames. No event reports when the compositor has
 * applied the style, and adopting a gesture needlessly only costs smoothness,
 * while missing one leaves it dead.
 */
const SCROLL_RESTORE_SETTLE_FLOOR_MS = 120;

export function createDocumentViewportWritePort(options: IDocumentViewportWritePortOptions = {}): IDocumentViewportWritePort {
    const readSource = options.readSource ?? (() => null);
    let retired = false;
    let interactionEpoch = 0;
    // Writes read the plain counter so they never subscribe an effect.
    const interactionEpochSignal = shallowRef(0);
    let sequence = 0;
    let activeIntent: IDocumentViewportIntentFence | null = null;
    const authorityWrites = new WeakMap<
        HTMLElement,
        {
            left: number;
            top: number;
        }
    >();
    // Intent is ordered by when the user expressed it, not by when its packets
    // arrive. A fling is expressed at finger lift, so a command issued during
    // its inertial tail is the newer intent even though tail packets keep
    // arriving after it. Wheel packets stop being cancelable after the first
    // of a sequence, so the tail cannot be swallowed; suppressing user
    // scrolling is the only way to stop it from displacing the command.
    const wheelGestures = createWheelGestureStream();
    const userScrollSuppressed = ref(false);
    // Ownership: packets of this gesture are residue of a superseded intent.
    // It ends when a packet of another gesture arrives, never on a timer. Late
    // delivery and sparse timestamps are both unbounded on a busy machine, and
    // a residue packet that outlived its ownership would cancel a command that
    // has not landed yet.
    let fencedGestureId: number | null = null;
    // When the latest command was accepted. Chromium keeps one wheel packet in
    // flight and queues the rest in the browser, so a click can overtake
    // packets the user produced before it. A gesture whose first packet is
    // older than the command is residue too, whatever order it arrives in.
    let commandAtMs = Number.NEGATIVE_INFINITY;
    // A scroll sequence that begins while the viewport is not user-scrollable
    // is bound to nothing and stays dead until it ends. Restoring scrolling
    // inside its first event is already too late, because the compositor
    // judges the sequence against a copy that learns of the change a frame
    // later. That first event is cancelable, though, and preventing it keeps
    // the whole sequence cancelable, so the viewer scrolls this one by hand.
    let adoptedGestureId: number | null = null;
    // Restoring scrolling only changes a style. The compositor picks it up a
    // frame or more later, longer on a slow machine, and a sequence that begins
    // before then is as dead as one that began while suppressed.
    let scrollRestoreSettling = false;
    let scrollRestoreToken = 0;
    // The current stage of the restore settle chain, so it can be cancelled.
    let cancelRestoreSettleStage: (() => void) | null = null;
    let residueReleaseTimer: ReturnType<typeof setTimeout> | null = null;

    function suppressUserScroll() {
        if (userScrollSuppressed.value) {
            return;
        }
        scrollRestoreToken += 1;
        scrollRestoreSettling = false;
        userScrollSuppressed.value = true;
    }

    function cancelRestoreSettle() {
        cancelRestoreSettleStage?.();
        cancelRestoreSettleStage = null;
    }

    function settleAfterFrame(run: () => void) {
        const frame = requestAnimationFrame(run);
        cancelRestoreSettleStage = () => cancelAnimationFrame(frame);
    }

    function settleAfterDelay(run: () => void, delayMs: number) {
        const timer = setTimeout(run, delayMs);
        cancelRestoreSettleStage = () => clearTimeout(timer);
    }

    function restoreUserScroll() {
        if (!userScrollSuppressed.value) {
            return;
        }
        userScrollSuppressed.value = false;
        if (retired) {
            return;
        }
        scrollRestoreSettling = true;
        // An earlier chain is already stale by its token. Cancel it so the
        // one handle always names the live chain.
        cancelRestoreSettle();
        const token = ++scrollRestoreToken;
        const restoredAtMs = performance.now();
        const settle = () => {
            if (token === scrollRestoreToken) {
                scrollRestoreSettling = false;
            }
        };
        const settleAfterFloor = () => {
            const remainingMs = SCROLL_RESTORE_SETTLE_FLOOR_MS - (performance.now() - restoredAtMs);
            if (remainingMs > 0) {
                settleAfterDelay(settle, remainingMs);
                return;
            }
            settle();
        };
        if (typeof requestAnimationFrame === 'function') {
            settleAfterFrame(() => settleAfterFrame(settleAfterFloor));
            return;
        }
        settleAfterDelay(settle, SCROLL_RESTORE_SETTLE_FLOOR_MS);
    }

    function clearResidueReleaseTimer() {
        if (residueReleaseTimer !== null) {
            clearTimeout(residueReleaseTimer);
            residueReleaseTimer = null;
        }
    }

    function releaseCommandFence() {
        clearResidueReleaseTimer();
        fencedGestureId = null;
        restoreUserScroll();
    }

    /**
     * True while residue can still move the viewport, which is exactly while
     * user scrolling is suppressed. Once scrolling is back, a scroll is the
     * user's again even though ownership of late packets continues.
     */
    function isCommandResidueLive() {
        return fencedGestureId !== null && wheelGestures.getGestureId() === fencedGestureId && userScrollSuppressed.value;
    }

    /**
     * The idle timer only ever restores scrolling; it never ends ownership. A
     * residue packet that arrives afterwards suppresses scrolling again.
     */
    function restoreUserScrollOnceGestureIdle() {
        clearResidueReleaseTimer();
        if (retired) {
            return;
        }
        residueReleaseTimer = setTimeout(() => {
            residueReleaseTimer = null;
            restoreUserScroll();
        }, WHEEL_GESTURE_IDLE_MS);
    }

    const observeUserInteraction = (container?: HTMLElement) => {
        if (retired) {
            return;
        }
        interactionEpoch += 1;
        interactionEpochSignal.value = interactionEpoch;
        activeIntent = null;
        if (container) {
            authorityWrites.delete(container);
        }
    };

    return {
        beginIntent(intentId) {
            if (!intentId) {
                throw new Error('Viewport intents require an intentId');
            }
            const intent = Object.freeze({
                intentId,
                source: readSource(),
                interactionEpoch,
                sequence: ++sequence,
            });
            // A retired port hands out fences that can never become active.
            if (!retired) {
                activeIntent = intent;
            }
            return intent;
        },
        apply(container, write) {
            if (
                retired ||
                write.intent !== activeIntent ||
                write.intent.source !== readSource() ||
                write.intent.interactionEpoch !== interactionEpoch
            ) {
                return false;
            }
            // Register the expected coordinate before each DOM assignment.
            // Browsers can dispatch a scroll event while a setter is still on
            // the stack, before the assignment returns. The event must see
            // the same authority fence as the write that caused it.
            const isUserGestureWrite = write.reason.includes('drag') || write.reason.includes('pinch');
            const isTransientScrollOrZoomWrite =
                isUserGestureWrite ||
                write.reason.includes('segment') ||
                write.reason.includes('zoom') ||
                write.reason.includes('relayout') ||
                write.reason.includes('resize');
            const targetLeft = resolveAuthoredOffset(write.left, container.scrollLeft, container.scrollWidth, container.clientWidth);
            const targetTop = resolveAuthoredOffset(write.top, container.scrollTop, container.scrollHeight, container.clientHeight);
            if (write.left !== undefined) {
                authorityWrites.set(container, {
                    left: targetLeft,
                    top: container.scrollTop,
                });
                if (!isUserGestureWrite) {
                    documentViewportScrollActivity.recordAuthoredScroll(container, targetLeft, container.scrollTop);
                }
                container.scrollLeft = targetLeft;
            }
            if (write.top !== undefined) {
                authorityWrites.set(container, {
                    left: container.scrollLeft,
                    top: targetTop,
                });
                if (!isUserGestureWrite) {
                    documentViewportScrollActivity.recordAuthoredScroll(container, container.scrollLeft, targetTop);
                }
                container.scrollTop = targetTop;
            }
            authorityWrites.set(container, {
                left: container.scrollLeft,
                top: container.scrollTop,
            });
            if (!isUserGestureWrite) {
                documentViewportScrollActivity.recordAuthoredScroll(container, container.scrollLeft, container.scrollTop);
            }
            if (!isTransientScrollOrZoomWrite) {
                documentViewportScrollActivity.flushSettled(container);
            }
            return true;
        },
        consumeAuthorityScroll(container) {
            const authored = authorityWrites.get(container);
            if (retired || !authored) {
                return false;
            }
            if (authored.left !== container.scrollLeft || authored.top !== container.scrollTop) {
                if (isCommandResidueLive()) {
                    // A command that lands within a frame of its fence can be
                    // displaced by a residue delta the compositor applied
                    // before suppression reached it. Suppression stops any
                    // further one, so this restores the write at most twice.
                    container.scrollLeft = authored.left;
                    container.scrollTop = authored.top;
                    return true;
                }
                authorityWrites.delete(container);
                return false;
            }
            // A single DOM scroll write may produce multiple trusted scroll
            // events. Keep the origin fence while the browser remains at the
            // exact authored coordinates; a real user scroll diverges from
            // them and is rejected by the branch above.
            return true;
        },
        getInteractionEpoch: () => interactionEpoch,
        interactionEpochSignal: shallowReadonly(interactionEpochSignal),
        observeUserInteraction,
        observeZoomPacket(packet, container) {
            if (retired) {
                return;
            }
            const previousGestureId = wheelGestures.getGestureId();
            if (wheelGestures.observe(packet).gestureId !== previousGestureId) {
                observeUserInteraction(container);
            }
        },
        observeUserScroll(container) {
            observeUserInteraction(container);
        },
        fenceCommandAgainstLiveGesture(nowMs = performance.now()) {
            if (retired) {
                return;
            }
            commandAtMs = nowMs;
            if (!wheelGestures.hasPackets()) {
                return;
            }
            // Command ordering does not depend on delivery latency. Even an
            // apparently idle gesture may still have packets queued in the
            // renderer. Retain ownership of that gesture; only a new gesture
            // can supersede this command.
            fencedGestureId = wheelGestures.getGestureId();
            if (!wheelGestures.isLive(nowMs)) {
                // Liveness decides whether to suppress native scrolling now,
                // never whether queued packets may cancel the command. If an
                // unended tail arrives later, observeWheelPacket suppresses it.
                return;
            }
            suppressUserScroll();
            restoreUserScrollOnceGestureIdle();
        },
        observeWheelPacket(packet) {
            if (retired) {
                // Nothing left to protect, and nothing to scroll by hand.
                return 'user-input';
            }
            const nativeScrollUnavailable = userScrollSuppressed.value || scrollRestoreSettling;
            const previousGestureId = wheelGestures.getGestureId();
            const { gestureId } = wheelGestures.observe(packet);
            if (gestureId !== previousGestureId && packet.timeStamp < commandAtMs) {
                fencedGestureId = gestureId;
            }
            if (fencedGestureId !== null) {
                if (gestureId === fencedGestureId) {
                    // The tail is evidently still going.
                    suppressUserScroll();
                    restoreUserScrollOnceGestureIdle();
                    return 'command-residue';
                }
                releaseCommandFence();
            }
            if (gestureId !== previousGestureId && nativeScrollUnavailable && packet.cancelable) {
                adoptedGestureId = gestureId;
            }
            // A non-cancelable packet belongs to a sequence Chromium scrolls
            // natively, so adopting it would scroll twice.
            return gestureId === adoptedGestureId && packet.cancelable ? 'adopted-user-input' : 'user-input';
        },
        isCommandResidueLive,
        userScrollSuppressed: readonly(userScrollSuppressed),
        retire() {
            retired = true;
            activeIntent = null;
            clearResidueReleaseTimer();
            cancelRestoreSettle();
            scrollRestoreSettling = false;
            userScrollSuppressed.value = false;
        },
    };
}

/**
 * The single verdict on who owns a wheel packet. Residue of a gesture that a
 * newer command superseded is not user interaction, so it must not advance the
 * interaction epoch that fences the command's pending authored write.
 */
export function observeDocumentViewportWheelInteraction(
    port: IDocumentViewportWritePort,
    interaction: {
        readonly intent: TDocumentWheelIntent;
        readonly deltaPx: number;
        readonly event: IWheelGesturePacket & { preventDefault(): void };
    },
    container?: HTMLElement,
): TDocumentWheelPacketOwner {
    // Zoom gestures need the layout lifecycle's anchor restore; bumping the
    // epoch on every streamed zoom tick would cancel that restore one frame
    // after it was captured. A gesture counts once, as it starts, before the
    // renderer captures its first anchor.
    if (interaction.intent === 'zoom') {
        port.observeZoomPacket(interaction.event, container);
        return 'user-input';
    }
    const owner = port.observeWheelPacket(interaction.event);
    if (owner === 'command-residue') {
        // Residue must not move the viewport the command owns. A cancelable
        // packet is stopped here; the suppressed overflow holds the rest.
        if (interaction.event.cancelable) {
            interaction.event.preventDefault();
        }
        return owner;
    }
    port.observeUserInteraction(container);
    if (owner === 'adopted-user-input' && container) {
        // Deliberately not an authored write: this is the user scrolling, so
        // the scroll it causes must read as physical input downstream.
        interaction.event.preventDefault();
        container.scrollLeft += interaction.event.deltaX;
        container.scrollTop += interaction.deltaPx;
    }
    return owner;
}
