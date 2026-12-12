import { createWheelGestureStream } from '@app/modules/document-viewer/input/createWheelGestureStream';
import { WHEEL_DELTA_LINE_MODE, WHEEL_DELTA_PAGE_MODE } from '@app/modules/document-viewer/input/documentWheelInteraction';

const HOLD_MS = 250;
const STEP_PX = 100;
const MIN_FLIP_MS = 40;
const SMOOTH_MS = 50;
const PEAK_MS = 150;
const DRIVEN_RATIO = 0.9;
const MIN_ELAPSED_MS = 4;

interface IWheelFlipEvent {
    readonly timeStamp?: number | undefined;
    readonly deltaY: number;
    readonly deltaMode?: number | undefined;
    readonly cancelable?: boolean | undefined;
    readonly momentum?: boolean | undefined;
}

/**
 * Keeps one wheel gesture's inertial tail or mid-gesture jitter bounded to one
 * page in non-continuous mode while allowing native post-momentum flicks,
 * reversals, and fast sustained wheel or trackpad scrolling.
 */
export function createWheelFlipGate() {
    let wheelGestures = createWheelGestureStream();
    let lastEvent: IWheelFlipEvent | null = null;
    let eventAtMs = 0;
    let flippedGestureId: number | null = null;
    let gestureFlipAtMs = 0;
    let lastFlipAtMs = 0;
    let lastAtMs = 0;
    let speed = 0;
    let peak = 0;
    let travel = 0;

    function observe(event: IWheelFlipEvent, deltaPx: number) {
        if (event !== lastEvent) {
            lastEvent = event;
            eventAtMs = event.timeStamp ?? performance.now();
            wheelGestures.observe({
                timeStamp: eventAtMs,
                deltaX: 0,
                deltaY: deltaPx,
                cancelable: event.cancelable ?? true,
                momentum: event.momentum,
            });
        }
        return wheelGestures.getGestureId() === flippedGestureId;
    }

    /** Records horizontal/zero jitter so mid-gesture wobble stays in the active flip gesture. */
    function consumeGestureJitter(event: IWheelFlipEvent) {
        return observe(event, 0);
    }

    function shouldBlockFlip(event: IWheelFlipEvent, deltaPx = event.deltaY) {
        const inFlippedGesture = observe(event, deltaPx);
        if (event.momentum === true) {
            return true;
        }
        if (!inFlippedGesture) {
            return false;
        }
        const delta = Math.abs(deltaPx);
        const elapsedMs = Math.max(eventAtMs - lastAtMs, MIN_ELAPSED_MS);
        const rate = delta / elapsedMs;
        const kept = Math.exp(-elapsedMs / SMOOTH_MS);
        const holding = eventAtMs - gestureFlipAtMs < HOLD_MS;
        speed = speed === 0 ? rate : rate + (speed - rate) * kept;
        const driven = speed >= peak * DRIVEN_RATIO;
        peak = Math.max(speed, holding ? peak : speed + (peak - speed) * Math.exp(-elapsedMs / PEAK_MS));
        const isDiscrete = event.deltaMode === WHEEL_DELTA_LINE_MODE || event.deltaMode === WHEEL_DELTA_PAGE_MODE;
        travel = driven ? travel + (isDiscrete ? STEP_PX : delta) : travel * kept;
        lastAtMs = eventAtMs;
        return holding || !driven || travel < STEP_PX || eventAtMs - lastFlipAtMs < MIN_FLIP_MS;
    }

    function recordFlip(event: IWheelFlipEvent, deltaPx = event.deltaY) {
        if (!observe(event, deltaPx)) {
            flippedGestureId = wheelGestures.getGestureId();
            gestureFlipAtMs = lastAtMs = eventAtMs;
            speed = peak = 0;
        }
        lastFlipAtMs = eventAtMs;
        travel = 0;
    }

    function recordInteriorScroll(event: IWheelFlipEvent, deltaPx = event.deltaY) {
        observe(event, deltaPx);
        flippedGestureId = null;
    }

    function reset() {
        wheelGestures = createWheelGestureStream();
        lastEvent = null;
        flippedGestureId = null;
    }

    return { consumeGestureJitter, shouldBlockFlip, recordFlip, recordInteriorScroll, reset };
}
