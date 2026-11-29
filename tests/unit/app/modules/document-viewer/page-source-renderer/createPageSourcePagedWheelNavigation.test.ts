import {describe, expect, it, vi} from 'vitest';
import {createPageSourcePagedWheelNavigation} from '@app/modules/document-viewer/page-source-renderer/createPageSourcePagedWheelNavigation';

function createContainer() {
    return {
        clientHeight: 800,
        scrollTop: 0,
    } as HTMLElement;
}

function createWheelEvent(deltaY: number) {
    const preventDefault = vi.fn();
    return {
        event: {
            deltaX: 0,
            deltaY,
            preventDefault,
        },
        preventDefault,
    };
}

describe('createPageSourcePagedWheelNavigation', () => {
    it('advances sustained wheel packets from its durable cursor while the current-page prop lags', () => {
        let now = 0;
        vi.spyOn(performance, 'now').mockImplementation(() => now);
        const navigation = createPageSourcePagedWheelNavigation(20);
        const container = createContainer();
        const targets: number[] = [];

        for (let packet = 0; packet < 8; packet += 1) {
            now += 220;
            const {event, preventDefault} = createWheelEvent(180);
            const target = navigation.handle(event, {
                container,
                continuousScroll: false,
                currentPage: 1,
                pageCount: 20,
                pageHeights: Array.from({length: 20}, () => 760),
                viewMode: 'single',
            });
            if (target !== null) {
                targets.push(target);
            }
            expect(preventDefault).toHaveBeenCalledOnce();
        }

        expect(targets).toEqual([2, 3, 4, 5, 6, 7, 8, 9]);
        vi.restoreAllMocks();
    });

    it('preserves interior scrolling and resets the navigation cursor for explicit commands', () => {
        let now = 1_000;
        vi.spyOn(performance, 'now').mockImplementation(() => now);
        const navigation = createPageSourcePagedWheelNavigation(20);
        const container = createContainer();
        container.scrollTop = 100;
        const {event: interiorEvent, preventDefault} = createWheelEvent(180);

        expect(
            navigation.handle(interiorEvent, {
                container,
                continuousScroll: false,
                currentPage: 4,
                pageCount: 20,
                pageHeights: Array.from({length: 20}, () => 1_200),
                viewMode: 'single',
            }),
        ).toBeNull();
        expect(preventDefault).not.toHaveBeenCalled();

        navigation.reset();
        container.scrollTop = 0;
        now += 1_000;
        expect(
            navigation.handle(createWheelEvent(-180).event, {
                container,
                continuousScroll: false,
                currentPage: 4,
                pageCount: 20,
                pageHeights: Array.from({length: 20}, () => 760),
                viewMode: 'single',
            }),
        ).toBe(3);
        vi.restoreAllMocks();
    });

    it('flips by only one page on a single small smooth inertial scroll with diagonal jitter', () => {
        const navigation = createPageSourcePagedWheelNavigation(20);
        const container = createContainer();
        const state = {
            container,
            continuousScroll: false,
            currentPage: 1,
            pageCount: 20,
            pageHeights: Array.from({length: 20}, () => 760),
            viewMode: 'single' as const,
        };
        const targets: number[] = [];

        // Decaying smooth burst lasting 360ms (> 180ms cooldown) plus mid-gesture diagonal jitter.
        const packets = [
            {timeStamp: 0, deltaX: 0, deltaY: 36},
            {timeStamp: 20, deltaX: 10, deltaY: 2},
            {timeStamp: 40, deltaX: 0, deltaY: 28},
            {timeStamp: 120, deltaX: 0, deltaY: 16},
            {timeStamp: 200, deltaX: 0, deltaY: 8},
            {timeStamp: 280, deltaX: 0, deltaY: 4},
            {timeStamp: 360, deltaX: 0, deltaY: 2},
        ];
        for (const packet of packets) {
            const preventDefault = vi.fn();
            const target = navigation.handle(
                {
                    ...packet,
                    cancelable: true,
                    preventDefault,
                },
                state,
            );
            if (target !== null) {
                targets.push(target);
            }
            expect(preventDefault).toHaveBeenCalledOnce();
        }
        expect(targets).toEqual([2]);

        // After a quiet gap (>= 200ms), another small scroll flips to page 3.
        const nextPreventDefault = vi.fn();
        expect(
            navigation.handle(
                {
                    timeStamp: 600,
                    deltaX: 0,
                    deltaY: 36,
                    cancelable: true,
                    preventDefault: nextPreventDefault,
                },
                state,
            ),
        ).toBe(3);
        expect(nextPreventDefault).toHaveBeenCalledOnce();
    });

    it('ignores horizontal-dominant line-mode wheel input when normalized vertical pixels exceed raw deltaX', () => {
        const navigation = createPageSourcePagedWheelNavigation(20);
        const container = createContainer();
        const preventDefault = vi.fn();

        // Line mode: deltaX=2 lines, deltaY=1 line -> normalized vertical deltaPx=16.
        // Raw axis comparison must classify this as horizontal-dominant and not turn a page.
        expect(
            navigation.handle(
                {
                    cancelable: true,
                    deltaMode: 1,
                    deltaX: 2,
                    deltaY: 1,
                    timeStamp: 100,
                    preventDefault,
                },
                {
                    container,
                    continuousScroll: false,
                    currentPage: 1,
                    pageCount: 20,
                    pageHeights: Array.from({length: 20}, () => 760),
                    viewMode: 'single',
                },
                16,
            ),
        ).toBeNull();
        expect(preventDefault).not.toHaveBeenCalled();
    });

    it('advances pages on repeated 1-line wheel notches spaced 100ms apart', () => {
        const navigation = createPageSourcePagedWheelNavigation(20);
        const container = createContainer();
        const state = {
            container,
            continuousScroll: false,
            currentPage: 1,
            pageCount: 20,
            pageHeights: Array.from({length: 20}, () => 760),
            viewMode: 'single' as const,
        };
        const targets: number[] = [];

        for (let index = 0; index < 16; index += 1) {
            const target = navigation.handle(
                {
                    cancelable: true,
                    deltaMode: 1,
                    deltaX: 0,
                    deltaY: 1,
                    timeStamp: index * 100,
                    preventDefault: vi.fn(),
                },
                state,
                16,
            );
            if (target !== null) {
                targets.push(target);
            }
        }
        expect(targets.length).toBeGreaterThanOrEqual(5);
    });

    it('blocks native momentum tails at the page edge and flips immediately on post-momentum active input', () => {
        const navigation = createPageSourcePagedWheelNavigation(20);
        const container = createContainer();
        container.scrollTop = 0;

        const makeEvent = (timeStamp: number, deltaY: number, momentum: boolean) => ({
            cancelable: true,
            deltaMode: 0,
            deltaX: 0,
            deltaY,
            momentum,
            timeStamp,
            preventDefault: vi.fn(),
        });

        // 1. Interior scroll on a tall page.
        const interiorEvent = makeEvent(0, 40, false);
        expect(
            navigation.handle(
                interiorEvent,
                {
                    container,
                    continuousScroll: false,
                    currentPage: 1,
                    pageCount: 20,
                    pageHeights: Array.from({length: 20}, () => 1_200),
                    viewMode: 'single',
                },
                40,
            ),
        ).toBeNull();

        // 2. Native momentum arriving at the edge is blocked (even after interior scroll).
        container.scrollTop = 440;
        const momentumEdgeEvent = makeEvent(40, 60, true);
        expect(
            navigation.handle(
                momentumEdgeEvent,
                {
                    container,
                    continuousScroll: false,
                    currentPage: 1,
                    pageCount: 20,
                    pageHeights: Array.from({length: 20}, () => 1_200),
                    viewMode: 'single',
                },
                60,
            ),
        ).toBeNull();
        expect(momentumEdgeEvent.preventDefault).toHaveBeenCalledOnce();

        // 3. Active input after momentum flips immediately to page 2.
        const flipEvent = makeEvent(80, 120, false);
        expect(
            navigation.handle(
                flipEvent,
                {
                    container,
                    continuousScroll: false,
                    currentPage: 1,
                    pageCount: 20,
                    pageHeights: Array.from({length: 20}, () => 1_200),
                    viewMode: 'single',
                },
                120,
            ),
        ).toBe(2);

        // 4. Native momentum tail stays blocked across a >200ms gap, then active input flips immediately to page 3.
        const delayedTailEvent = makeEvent(340, 60, true);
        expect(
            navigation.handle(
                delayedTailEvent,
                {
                    container,
                    continuousScroll: false,
                    currentPage: 2,
                    pageCount: 20,
                    pageHeights: Array.from({length: 20}, () => 760),
                    viewMode: 'single',
                },
                60,
            ),
        ).toBeNull();
        expect(delayedTailEvent.preventDefault).toHaveBeenCalledOnce();

        const nextActiveEvent = makeEvent(380, 40, false);
        expect(
            navigation.handle(
                nextActiveEvent,
                {
                    container,
                    continuousScroll: false,
                    currentPage: 2,
                    pageCount: 20,
                    pageHeights: Array.from({length: 20}, () => 760),
                    viewMode: 'single',
                },
                40,
            ),
        ).toBe(3);
    });
});
