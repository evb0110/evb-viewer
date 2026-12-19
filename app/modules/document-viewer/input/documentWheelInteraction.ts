import { ZOOM } from '@app/constants/pdfLayout';
import { isMacClientPlatform } from '@app/utils/clientPlatform';
import { clampDocumentManualZoom } from '@app/modules/document-viewer/zoomPolicy';
import type { IZoomStateAccess, TPdfZoomState } from '@contracts/shared';

const DOCUMENT_WHEEL_ZOOM_SENSITIVITY = 0.0016;
/**
 * Command-wheel is a deliberate zoom from a wheel or a two-finger scroll, so
 * it covers more scale per pixel than a pinch, whose fingers track the page.
 * Ctrl-wheel keeps the pinch rate: Windows and Linux touchpads send their
 * pinch as Ctrl-wheel, and macOS leaves Ctrl-wheel to the system.
 */
export const DOCUMENT_COMMAND_WHEEL_ZOOM_GAIN = 2.5;
const WHEEL_ZOOM_CLAMP_REBASE_EPSILON = 0.001;
const WHEEL_ZOOM_COMMIT_DEADZONE = 0.001;
export const DOCUMENT_WHEEL_ZOOM_GESTURE_GRACE_MS = 180;
const WHEEL_LINE_DELTA_PX = 16;
export const WHEEL_DELTA_LINE_MODE = 1;
export const WHEEL_DELTA_PAGE_MODE = 2;

export type TDocumentWheelIntent = 'scroll' | 'platform-scroll' | 'zoom';

const DOCUMENT_WHEEL_ZOOM_MODIFIER_KEYS = new Set(['Alt', 'AltGraph', 'Control', 'Meta', 'Shift']);

export function isDocumentWheelZoomSessionBoundaryKey(event: Pick<KeyboardEvent, 'key' | 'repeat'>) {
    return !event.repeat && !DOCUMENT_WHEEL_ZOOM_MODIFIER_KEYS.has(event.key);
}

export function shouldResetDocumentWheelZoomSession(
    isInteractionActive: boolean,
    event?: Pick<Event, 'type'> & Partial<Pick<KeyboardEvent, 'key' | 'repeat'>>,
) {
    if (!isInteractionActive) {
        return false;
    }
    return (
        event?.type !== 'keydown' ||
        isDocumentWheelZoomSessionBoundaryKey({
            key: event.key ?? '',
            repeat: event.repeat === true,
        })
    );
}

/**
 * The renderer-facing subset of the physical wheel event. Modifier keys and
 * deltaZ deliberately stay behind the shared intent resolver so consumers
 * cannot reclassify the gesture and recreate presentation-policy drift.
 */
export interface IDocumentWheelSourceEvent {
    readonly cancelable: boolean;
    readonly clientX: number;
    readonly clientY: number;
    readonly defaultPrevented: boolean;
    readonly deltaMode?: number;
    readonly deltaX: number;
    readonly deltaY: number;
    readonly momentum?: boolean;
    readonly timeStamp: number;
    preventDefault(): void;
}

export interface IDocumentWheelInteraction {
    readonly deltaPx: number;
    readonly event: IDocumentWheelSourceEvent;
    readonly intent: TDocumentWheelIntent;
    /** Present while the viewer owns both fingers. The signal ends with the gesture. */
    readonly pinch?: {
        readonly signal: AbortSignal;
        readonly panBy: { readonly x: number; readonly y: number };
    };
}

interface IDocumentWheelZoomTarget {
    clamped: boolean;
    cumulativeDelta: number;
    nextEffectiveZoom: number;
    nextZoom: number;
    valid: true;
    zoomFactor: number;
}

interface IDocumentWheelZoomInvalidTarget {
    cumulativeDelta: number;
    reason?: 'below-manual-min-zoom-out';
    valid: false;
    zoomFactor: number;
}

interface IDocumentWheelZoomSink {
    effectiveZoom: number;
    emitZoom: (value: number) => void;
}

interface IReadonlyValue<TValue> {
    readonly value: TValue;
}

interface IDocumentWheelZoomHandlerOptions {
    beforeZoom?: (interaction: IDocumentWheelInteraction, packetAt: number, startsNewSession: boolean) => void;
}

interface IDocumentWheelZoomAccumulator {
    cumulativeDelta: number;
    startZoom: number;
}

interface IDocumentWheelZoomConsumeOptions extends IDocumentWheelZoomHandlerOptions {
    accumulator?: IDocumentWheelZoomAccumulator;
}

function normalizeWheelDelta(value: number, deltaMode: number, viewport: HTMLElement) {
    if (deltaMode === WHEEL_DELTA_LINE_MODE) {
        return value * WHEEL_LINE_DELTA_PX;
    }
    if (deltaMode === WHEEL_DELTA_PAGE_MODE) {
        return value * Math.max(viewport.clientHeight, 1);
    }
    return value;
}

function resolveWheelDeltaPx(event: WheelEvent, viewport: HTMLElement) {
    const primaryDelta = normalizeWheelDelta(event.deltaY, event.deltaMode, viewport);
    if (Math.abs(primaryDelta) >= Number.EPSILON || Math.abs(event.deltaZ) <= Number.EPSILON) {
        return primaryDelta;
    }
    return normalizeWheelDelta(event.deltaZ, event.deltaMode, viewport);
}

export function resolveDocumentWheelIntent(event: WheelEvent, isMac = isMacClientPlatform()): TDocumentWheelIntent {
    if (isMac && event.ctrlKey && !event.metaKey) {
        return 'platform-scroll';
    }
    if (event.ctrlKey || event.metaKey || Math.abs(event.deltaZ) > Number.EPSILON) {
        return 'zoom';
    }
    return 'scroll';
}

export function resolveDocumentWheelInteraction(
    event: WheelEvent,
    viewport: HTMLElement,
    isMac = isMacClientPlatform(),
): IDocumentWheelInteraction {
    const intent = resolveDocumentWheelIntent(event, isMac);
    const deltaPx = resolveWheelDeltaPx(event, viewport);
    return {
        deltaPx: intent === 'zoom' && event.metaKey ? deltaPx * DOCUMENT_COMMAND_WHEEL_ZOOM_GAIN : deltaPx,
        event,
        intent,
    };
}

/**
 * A two-finger pinch feeds the same zoom path as a trackpad pinch: the change
 * in finger distance becomes the wheel delta that zooms by the same factor.
 */
export function resolveDocumentPinchZoomDeltaPx(previousSpan: number, nextSpan: number) {
    if (!(previousSpan > 0) || !(nextSpan > 0)) {
        return 0;
    }
    return -Math.log(nextSpan / previousSpan) / DOCUMENT_WHEEL_ZOOM_SENSITIVITY;
}

function resolveDocumentWheelCumulativeDelta(startZoom: number, targetZoom: number) {
    if (!Number.isFinite(startZoom) || startZoom <= 0 || !Number.isFinite(targetZoom) || targetZoom <= 0) {
        return null;
    }

    return -Math.log(targetZoom / startZoom) / DOCUMENT_WHEEL_ZOOM_SENSITIVITY;
}

export function resolveDocumentWheelZoomTarget(
    startZoom: number,
    cumulativeDelta: number,
    deltaPx: number,
    limits: {
        maximumZoom?: number;
        minimumZoom?: number;
    } = {},
): IDocumentWheelZoomTarget | IDocumentWheelZoomInvalidTarget {
    const minimumZoom = limits.minimumZoom ?? ZOOM.MIN;
    const maximumZoom = limits.maximumZoom ?? ZOOM.MAX;
    let nextCumulativeDelta = cumulativeDelta + deltaPx;
    let zoomFactor = Math.exp(-nextCumulativeDelta * DOCUMENT_WHEEL_ZOOM_SENSITIVITY);
    if (!Number.isFinite(zoomFactor) || zoomFactor <= 0) {
        return {
            cumulativeDelta: nextCumulativeDelta,
            valid: false,
            zoomFactor,
        };
    }

    const rawNextEffectiveZoom = startZoom * zoomFactor;
    if (startZoom < minimumZoom && rawNextEffectiveZoom <= startZoom) {
        return {
            cumulativeDelta: 0,
            reason: 'below-manual-min-zoom-out',
            valid: false,
            zoomFactor: 1,
        };
    }

    const nextEffectiveZoom =
        limits.minimumZoom === undefined && limits.maximumZoom === undefined
            ? clampDocumentManualZoom(rawNextEffectiveZoom)
            : Math.min(maximumZoom, Math.max(minimumZoom, rawNextEffectiveZoom));
    const clamped = Math.abs(rawNextEffectiveZoom - nextEffectiveZoom) > Number.EPSILON;
    if (Math.abs(rawNextEffectiveZoom - nextEffectiveZoom) >= WHEEL_ZOOM_CLAMP_REBASE_EPSILON) {
        const clampedCumulativeDelta = resolveDocumentWheelCumulativeDelta(startZoom, nextEffectiveZoom);
        if (clampedCumulativeDelta !== null) {
            nextCumulativeDelta = clampedCumulativeDelta;
            zoomFactor = nextEffectiveZoom / startZoom;
        }
    }

    return {
        clamped,
        cumulativeDelta: nextCumulativeDelta,
        nextEffectiveZoom,
        nextZoom: nextEffectiveZoom,
        valid: true,
        zoomFactor,
    };
}

export function consumeDocumentWheelZoomInteraction(
    interaction: IDocumentWheelInteraction,
    sink: IDocumentWheelZoomSink,
    options: IDocumentWheelZoomConsumeOptions & {
        packetAt?: number;
        startsNewSession?: boolean;
    } = {},
) {
    if (interaction.intent !== 'zoom') {
        return false;
    }

    interaction.event.preventDefault();
    const target = resolveDocumentWheelZoomTarget(
        options.accumulator?.startZoom ?? sink.effectiveZoom,
        options.accumulator?.cumulativeDelta ?? 0,
        interaction.deltaPx,
    );
    if (options.accumulator) {
        options.accumulator.cumulativeDelta = target.cumulativeDelta;
    }
    if (!target.valid) {
        return true;
    }
    if (Math.abs(target.nextEffectiveZoom - sink.effectiveZoom) < WHEEL_ZOOM_COMMIT_DEADZONE) {
        if (!target.clamped && Math.abs(target.cumulativeDelta) > Number.EPSILON) {
            options.beforeZoom?.(interaction, options.packetAt ?? performance.now(), options.startsNewSession ?? true);
        }
        return true;
    }
    options.beforeZoom?.(interaction, options.packetAt ?? performance.now(), options.startsNewSession ?? true);
    sink.emitZoom(target.nextZoom);
    return true;
}

/**
 * A gesture starts from the scale shown and writes the view's zoom owner
 * directly, so each packet reads the state the last one wrote. A state the
 * gesture did not write is another command's, and starts a new gesture.
 */
export function createDocumentWheelZoomHandler(
    effectiveZoom: IReadonlyValue<number>,
    readZoom: () => IZoomStateAccess,
    options: IDocumentWheelZoomHandlerOptions & {
        readSessionKey?: () => unknown;
        onNonZoom?: () => void;
    } = {},
) {
    let session:
        | (IDocumentWheelZoomAccumulator & {
              lastPacketAt: number;
              requested: TPdfZoomState;
              sessionKey: unknown;
          })
        | null = null;
    const reset = () => {
        session = null;
    };
    const handleInteraction = (interaction: IDocumentWheelInteraction) => {
        if (interaction.intent !== 'zoom') {
            reset();
            options.onNonZoom?.();
            return false;
        }
        const packetAt = performance.now();
        const zoom = readZoom();
        let activeSession = session;
        if (activeSession !== null && (activeSession.sessionKey !== options.readSessionKey?.() || activeSession.requested !== zoom.state)) {
            activeSession = null;
        }
        let startsNewSession = false;
        if (
            activeSession === null ||
            packetAt < activeSession.lastPacketAt ||
            packetAt - activeSession.lastPacketAt >= DOCUMENT_WHEEL_ZOOM_GESTURE_GRACE_MS
        ) {
            startsNewSession = true;
            activeSession = {
                cumulativeDelta: 0,
                lastPacketAt: packetAt,
                requested: zoom.state,
                sessionKey: options.readSessionKey?.(),
                startZoom: zoom.state.kind === 'custom' ? zoom.state.scale : effectiveZoom.value,
            };
            session = activeSession;
        }
        activeSession.lastPacketAt = packetAt;
        const requested = activeSession.requested;
        return consumeDocumentWheelZoomInteraction(
            interaction,
            {
                // A fit shows the scale its layout computed; a manual request is its scale.
                effectiveZoom: requested.kind === 'custom' ? requested.scale : activeSession.startZoom,
                // A wheel zoom always leaves fit mode: one custom zoom state.
                emitZoom: (scale) => {
                    zoom.set({
                        kind: 'custom',
                        scale,
                    });
                    activeSession.requested = zoom.state;
                },
            },
            {
                accumulator: activeSession,
                packetAt,
                startsNewSession,
                ...(options.beforeZoom ? { beforeZoom: options.beforeZoom } : {}),
            },
        );
    };
    return Object.assign(handleInteraction, { reset });
}
