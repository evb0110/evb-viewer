import type {TWheelDirection} from '@app/modules/document-viewer/single-page-wheel/singlePageWheelTypes';
import {createWheelGestureStream} from '@app/modules/document-viewer/input/createWheelGestureStream';
import {WHEEL_DELTA_LINE_MODE, WHEEL_DELTA_PAGE_MODE} from '@app/modules/document-viewer/input/documentWheelInteraction';

const COOLDOWN_MS = 180;
const RENEWED_INTERVAL_MS = 260;
const RENEWED_DELTA_MIN_PX = 40;
const RENEWED_DELTA_RATIO = 0.75;
const VALLEY_PEAK_RATIO = 0.35;
const REBOUND_RATE_RATIO = 1.5;
const REBOUND_DELTA_RATIO = 1.25;
const REBOUND_GAIN_PX = 4;
const REBOUND_MIN_RATE = 0.4;
const DEFAULT_DT_MS = 16;

interface IWheelFlipGatePacket {
    readonly timeStamp: number;
    readonly deltaY: number;
    readonly deltaMode?: number | undefined;
    readonly cancelable?: boolean | undefined;
    readonly hostSequenceOpen?: boolean | undefined;
}

export interface IWheelFlipGateOptions {
    /** Optional viewport write port source for host wheel sequence state. */
    readonly isWheelSequenceOpen?: (() => boolean) | undefined;
}

/**
 * Keeps one wheel gesture's inertial tail or mid-gesture jitter bounded to one
 * page in non-continuous mode while allowing reversals, follow-up flicks after
 * proven decay, and sustained full-strength notched-wheel spinning.
 */
export function createWheelFlipGate(options: IWheelFlipGateOptions = {}) {
    let wheelGestures = createWheelGestureStream();
    let lastPacket: IWheelFlipGatePacket | null = null;
    let flippedGestureId: number | null = null;
    let lastFlipAtMs = 0;
    let lastFlipDirection: TWheelDirection | 0 = 0;
    let lastVerticalAtMs: number | null = null;
    let peakDelta = 0;
    let valleyDelta = 0;
    let lastDelta = 0;
    let peakMetric = 0;
    let valleyMetric = 0;
    let lastMetric = 0;
    let decaySteps = 0;
    let reboundSteps = 0;
    let scrolledInside = false;

    function clearMetrics(delta = 0, metric = 0, atMs: number | null = null) {
        lastVerticalAtMs = atMs;
        peakDelta = valleyDelta = lastDelta = delta;
        peakMetric = valleyMetric = lastMetric = metric;
        decaySteps = reboundSteps = 0;
    }

    function observeVerticalGesture(packet: IWheelFlipGatePacket, deltaY = packet.deltaY) {
        const observation = wheelGestures.observe({
            timeStamp: packet.timeStamp,
            deltaX: 0,
            deltaY,
            cancelable: packet.cancelable ?? true,
            hostSequenceOpen: packet.hostSequenceOpen ?? options.isWheelSequenceOpen?.(),
        });
        lastPacket = packet;
        if (observation.gestureId !== flippedGestureId) {
            flippedGestureId = null;
            clearMetrics();
        }
        return observation;
    }

    /** Records horizontal/zero jitter so mid-gesture wobble stays in the active flip gesture. */
    function consumeGestureJitter(packet: IWheelFlipGatePacket) {
        const observation = observeVerticalGesture(packet, 0);
        return flippedGestureId !== null && observation.gestureId === flippedGestureId;
    }

    function shouldBlockFlip(direction: TWheelDirection, packet: IWheelFlipGatePacket) {
        const delta = Math.abs(packet.deltaY);
        const prevDelta = lastDelta;
        const prevMetric = lastMetric;
        const dt = lastVerticalAtMs !== null ? packet.timeStamp - lastVerticalAtMs : DEFAULT_DT_MS;
        const rate = delta / (dt > 0 ? Math.max(dt, 4) : DEFAULT_DT_MS);
        const observation = observeVerticalGesture(packet);
        const sinceFlip = packet.timeStamp - lastFlipAtMs;
        const inCooldown =
            lastFlipAtMs > 0 && lastFlipDirection === direction && !scrolledInside && sinceFlip >= 0 && sinceFlip < COOLDOWN_MS;
        const inSameGesture =
            flippedGestureId !== null && observation.gestureId === flippedGestureId && lastFlipDirection === direction && !scrolledInside;
        const isDiscrete = packet.deltaMode === WHEEL_DELTA_LINE_MODE || packet.deltaMode === WHEEL_DELTA_PAGE_MODE;
        const metric = isDiscrete ? delta : rate;
        const stableValley = Math.max(prevMetric, metric);

        const hasProvenDecay = decaySteps >= 2 && valleyMetric <= peakMetric * VALLEY_PEAK_RATIO;
        const aboveRebound =
            metric >= valleyMetric * REBOUND_RATE_RATIO &&
            delta >= valleyDelta * REBOUND_DELTA_RATIO &&
            (isDiscrete || (delta - valleyDelta >= REBOUND_GAIN_PX && rate >= REBOUND_MIN_RATE));
        const nextRebound = hasProvenDecay && aboveRebound ? reboundSteps + 1 : 0;

        if (inSameGesture) {
            if (delta > peakDelta) {
                peakDelta = delta;
            }
            if (metric > peakMetric && (inCooldown || !hasProvenDecay)) {
                peakMetric = valleyMetric = metric;
                valleyDelta = delta;
                decaySteps = reboundSteps = 0;
            } else {
                if (delta < valleyDelta) {
                    valleyDelta = delta;
                }
                if (stableValley < valleyMetric) {
                    valleyMetric = stableValley;
                    decaySteps += 1;
                    reboundSteps = 0;
                } else {
                    if (metric < prevMetric) {
                        decaySteps += 1;
                    }
                    reboundSteps = nextRebound;
                }
            }
            lastDelta = delta;
            lastMetric = metric;
            lastVerticalAtMs = packet.timeStamp;
        }

        if (inCooldown) {
            return true;
        }
        if (!inSameGesture) {
            return false;
        }
        if (packet.cancelable === false) {
            return true;
        }
        if (nextRebound >= 2) {
            return false;
        }
        if (sinceFlip < RENEWED_INTERVAL_MS) {
            return true;
        }

        const peakFloor = peakDelta * RENEWED_DELTA_RATIO;
        const floor = isDiscrete ? peakFloor : Math.max(RENEWED_DELTA_MIN_PX, peakFloor);
        const strengthening = prevDelta <= 0 || delta > prevDelta;
        const steadyAtPeak = delta >= prevDelta && delta >= peakDelta;
        return !(delta > 0 && delta >= floor && (strengthening || steadyAtPeak));
    }

    function recordFlip(direction: TWheelDirection, packet: IWheelFlipGatePacket) {
        const observation =
            lastPacket === packet && wheelGestures.hasPackets()
                ? {gestureId: wheelGestures.getGestureId()}
                : observeVerticalGesture(packet);
        const delta = Math.abs(packet.deltaY);
        const isDiscrete = packet.deltaMode === WHEEL_DELTA_LINE_MODE || packet.deltaMode === WHEEL_DELTA_PAGE_MODE;
        flippedGestureId = observation.gestureId;
        lastFlipAtMs = packet.timeStamp;
        lastFlipDirection = direction;
        clearMetrics(delta, isDiscrete ? delta : lastMetric || delta / DEFAULT_DT_MS, packet.timeStamp);
        scrolledInside = false;
    }

    function recordInteriorScroll(packet?: IWheelFlipGatePacket) {
        if (packet) {
            observeVerticalGesture(packet);
        }
        scrolledInside = true;
        flippedGestureId = null;
    }

    function reset() {
        wheelGestures = createWheelGestureStream();
        lastPacket = null;
        flippedGestureId = null;
        lastFlipAtMs = 0;
        lastFlipDirection = 0;
        clearMetrics();
        scrolledInside = false;
    }

    return {consumeGestureJitter, shouldBlockFlip, recordFlip, recordInteriorScroll, reset};
}
