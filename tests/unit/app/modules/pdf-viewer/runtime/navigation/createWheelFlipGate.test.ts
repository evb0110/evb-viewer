import {describe, expect, it} from 'vitest';
import {createWheelFlipGate} from '@app/modules/document-viewer/single-page-wheel/createWheelFlipGate';

interface IWheelSample {
    readonly timeStamp: number;
    readonly deltaY: number;
    readonly deltaMode?: number | undefined;
    readonly cancelable?: boolean | undefined;
    readonly momentum?: boolean | undefined;
}

function countFlips(samples: readonly IWheelSample[]) {
    const gate = createWheelFlipGate();
    let flips = 0;
    for (const sample of samples) {
        const packet = {cancelable: true, ...sample};
        if (!gate.shouldBlockFlip(packet)) {
            gate.recordFlip(packet);
            flips += 1;
        }
    }
    return flips;
}

describe('createWheelFlipGate', () => {
    it('blocks same-direction flips inside the initial hold window and flips after an idle gap', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 10, deltaY: 120});

        expect(gate.shouldBlockFlip({timeStamp: 40, deltaY: 120})).toBe(true);
        // After a quiet gap (>= 200ms) a new gesture flips immediately.
        expect(gate.shouldBlockFlip({timeStamp: 240, deltaY: 120})).toBe(false);
    });

    it('allows immediate flips after direction changes', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 10, deltaY: 120});
        expect(gate.shouldBlockFlip({timeStamp: 40, deltaY: -40})).toBe(false);
    });

    it('blocks decaying inertia tails of any length for both small and large smooth scrolls', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 10, deltaY: 36});
        for (let step = 1; step <= 30; step += 1) {
            const deltaY = Math.max(1, Math.round(36 * Math.exp(-0.12 * step)));
            expect(gate.shouldBlockFlip({timeStamp: 10 + step * 30, deltaY})).toBe(true);
        }

        // After a quiet pause (>= 200ms), the next scroll starts a new gesture and flips.
        expect(gate.shouldBlockFlip({timeStamp: 1_150, deltaY: 36})).toBe(false);
    });

    it('tracks the peak delta of an ease-in smooth scroll so its decaying tail stays blocked', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 0, deltaY: 8});
        expect(gate.shouldBlockFlip({timeStamp: 16, deltaY: 24})).toBe(true);
        expect(gate.shouldBlockFlip({timeStamp: 32, deltaY: 52})).toBe(true);
        for (const [timeStamp, deltaY] of [
            [120, 34],
            [200, 20],
            [280, 12],
            [360, 6],
        ] as const) {
            expect(gate.shouldBlockFlip({timeStamp, deltaY})).toBe(true);
        }
    });

    it('blocks decaying non-cancelable tails while allowing steady non-cancelable notches and new cancelable sequences', () => {
        const decayingGate = createWheelFlipGate();
        decayingGate.recordFlip({timeStamp: 0, deltaY: 120, cancelable: true});
        for (const [timeStamp, deltaY] of [
            [40, 90],
            [80, 60],
            [160, 30],
            [280, 15],
            [400, 8],
        ] as const) {
            expect(decayingGate.shouldBlockFlip({timeStamp, deltaY, cancelable: false})).toBe(true);
        }
        // A new cancelable packet after a non-cancelable sequence starts a new gesture immediately.
        expect(decayingGate.shouldBlockFlip({timeStamp: 440, deltaY: 120, cancelable: true})).toBe(false);

        // Steady non-cancelable wheel packets renew after the initial hold.
        expect(
            countFlips(
                Array.from({length: 12}, (_, index) => ({
                    timeStamp: index * 40,
                    deltaY: 120,
                    cancelable: index === 0,
                })),
            ),
        ).toBeGreaterThanOrEqual(5);
    });

    it('absorbs mid-gesture horizontal or diagonal jitter without resetting or falsely reversing the flip gate', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 10, deltaY: 80});
        expect(gate.consumeGestureJitter({timeStamp: 30, deltaY: -1})).toBe(true);
        expect(gate.shouldBlockFlip({timeStamp: 50, deltaY: 20})).toBe(true);
        expect(gate.consumeGestureJitter({timeStamp: 300, deltaY: 0})).toBe(false);
    });

    it.each([180, -180])('accepts a sustained %ipx notch every 40ms after the initial hold', (deltaY) => {
        const gate = createWheelFlipGate();
        const acceptedAt: number[] = [];

        for (let timeStamp = 0; timeStamp <= 920; timeStamp += 40) {
            const sample = {timeStamp, deltaY, cancelable: true};
            if (!gate.shouldBlockFlip(sample)) {
                gate.recordFlip(sample);
                acceptedAt.push(timeStamp);
            }
        }
        expect(acceptedAt).toEqual([0, 280, 320, 360, 400, 440, 480, 520, 560, 600, 640, 680, 720, 760, 800, 840, 880, 920]);
    });

    it('keeps accepting sustained 100px notches after the initial hold', () => {
        // Sustained 100px/40ms spinning over 2s turns at ~20+ pages/s instead of ~3.8 pages/s.
        const sustainedFlips = countFlips(
            Array.from({length: 50}, (_, index) => ({
                timeStamp: index * 40,
                deltaY: 100,
            })),
        );
        expect(sustainedFlips).toBeGreaterThanOrEqual(40);
    });

    it('keeps blocking a rounded decaying plateau below peak while allowing steady line-mode notches', () => {
        const decayingGate = createWheelFlipGate();
        decayingGate.recordFlip({timeStamp: 0, deltaY: 120, cancelable: true});
        for (const [timeStamp, deltaY] of [
            [90, 112],
            [180, 100],
            [270, 100],
        ] as const) {
            expect(decayingGate.shouldBlockFlip({timeStamp, deltaY, cancelable: true})).toBe(true);
        }

        // Normalized 3-line wheel notches (3 * 16 = 48 px, deltaMode: 1) renew cleanly at steady cadence.
        const lineModeGate = createWheelFlipGate();
        lineModeGate.recordFlip({timeStamp: 0, deltaY: 48, deltaMode: 1, cancelable: true});
        expect(lineModeGate.shouldBlockFlip({timeStamp: 140, deltaY: 48, deltaMode: 1, cancelable: true})).toBe(true);
        expect(lineModeGate.shouldBlockFlip({timeStamp: 280, deltaY: 48, deltaMode: 1, cancelable: true})).toBe(false);
    });

    it('allows the next active edge flip after interior page scrolling while still blocking momentum at the edge', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 10, deltaY: 120});
        gate.recordInteriorScroll({timeStamp: 40, deltaY: 30});
        expect(gate.shouldBlockFlip({timeStamp: 60, deltaY: 30, momentum: true})).toBe(true);
        expect(gate.shouldBlockFlip({timeStamp: 200, deltaY: 30, momentum: false})).toBe(false);
    });

    it('clears gate state on reset', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({timeStamp: 10, deltaY: 120});
        gate.reset();
        expect(gate.shouldBlockFlip({timeStamp: 40, deltaY: 120})).toBe(false);
    });

    it('allows repeated 1-line, 2-line, and small page-mode notches rapidly after the hold while blocking decaying line tails', () => {
        const oneLineFlips = countFlips(
            Array.from({length: 16}, (_, index) => ({
                timeStamp: index * 100,
                deltaY: 16,
                deltaMode: 1,
            })),
        );
        expect(oneLineFlips).toBeGreaterThanOrEqual(12);

        const twoLineFlips = countFlips(
            Array.from({length: 10}, (_, index) => ({
                timeStamp: index * 100,
                deltaY: 32,
                deltaMode: 1,
            })),
        );
        expect(twoLineFlips).toBeGreaterThanOrEqual(7);

        const pageModeGate = createWheelFlipGate();
        pageModeGate.recordFlip({timeStamp: 0, deltaY: 24, deltaMode: 2, cancelable: true});
        expect(pageModeGate.shouldBlockFlip({timeStamp: 140, deltaY: 24, deltaMode: 2, cancelable: true})).toBe(true);
        expect(pageModeGate.shouldBlockFlip({timeStamp: 280, deltaY: 24, deltaMode: 2, cancelable: true})).toBe(false);

        const decayingLineGate = createWheelFlipGate();
        decayingLineGate.recordFlip({timeStamp: 0, deltaY: 48, deltaMode: 1, cancelable: true});
        expect(decayingLineGate.shouldBlockFlip({timeStamp: 140, deltaY: 32, deltaMode: 1, cancelable: true})).toBe(true);
        expect(decayingLineGate.shouldBlockFlip({timeStamp: 280, deltaY: 16, deltaMode: 1, cancelable: true})).toBe(true);
    });

    it('blocks native momentum tails completely and turns immediately on post-momentum active contact', () => {
        // Flagged momentum from idle produces zero flips.
        expect(
            countFlips([
                {timeStamp: 0, deltaY: 80, momentum: true},
                {timeStamp: 16, deltaY: 60, momentum: true},
                {timeStamp: 32, deltaY: 40, momentum: true},
            ]),
        ).toBe(0);

        // Single flick with a long flagged momentum tail -> exactly 1 flip.
        expect(
            countFlips([
                {timeStamp: 0, deltaY: 20, momentum: false},
                {timeStamp: 16, deltaY: 45, momentum: false},
                {timeStamp: 32, deltaY: 60, momentum: false},
                {timeStamp: 48, deltaY: 40, momentum: false},
                ...Array.from({length: 60}, (_, index) => ({
                    timeStamp: 64 + index * 16,
                    deltaY: Math.max(2, Math.round(50 * Math.exp(-index / 15))),
                    momentum: true,
                })),
            ]),
        ).toBe(1);

        // Rapid flagged re-flicks every 120ms, 200ms, and 300ms each flip once immediately.
        for (const spacingMs of [120, 200, 300]) {
            const samples: IWheelSample[] = [];
            for (let flick = 0; flick < 6; flick += 1) {
                const t0 = flick * spacingMs;
                samples.push({timeStamp: t0, deltaY: 30, momentum: false});
                samples.push({timeStamp: t0 + 16, deltaY: 40, momentum: false});
                samples.push({timeStamp: t0 + 32, deltaY: 24, momentum: false});
                for (let tail = 48; tail < spacingMs; tail += 16) {
                    samples.push({timeStamp: t0 + tail, deltaY: 12, momentum: true});
                }
            }
            expect(countFlips(samples)).toBe(6);
        }

        // Zero-delta packets after momentum (such as Mac Mouse Fix MayBegin/Cancelled)
        // must not break coasting or start a spurious gesture.
        const gate = createWheelFlipGate();
        const first = {timeStamp: 0, deltaY: 30, momentum: false};
        expect(gate.shouldBlockFlip(first)).toBe(false);
        gate.recordFlip(first);
        expect(gate.shouldBlockFlip({timeStamp: 32, deltaY: 16, momentum: true})).toBe(true);
        expect(gate.consumeGestureJitter({timeStamp: 64, deltaY: 0, momentum: false})).toBe(true);
        expect(gate.shouldBlockFlip({timeStamp: 96, deltaY: 10, momentum: true})).toBe(true);
        // Active moving packet after the zero-delta packet still starts a new gesture and flips.
        expect(gate.shouldBlockFlip({timeStamp: 120, deltaY: 25, momentum: false})).toBe(false);
    });

    it('turns rapidly on Mac Mouse Fix-shaped notches/strokes, fluctuating macOS wheel spins, and 60Hz/120Hz constant drags', () => {
        // Single Mac Mouse Fix-shaped notch: 220ms active base curve + flagged momentum tail -> 1 flip.
        const singleMmfNotch: IWheelSample[] = [
            ...Array.from({length: 13}, (_, index) => ({
                timeStamp: index * 16,
                deltaY: Math.max(4, Math.round(18 * (1 - index / 14))),
                momentum: false,
            })),
            ...Array.from({length: 12}, (_, index) => ({
                timeStamp: 208 + index * 16,
                deltaY: Math.max(1, Math.round(6 * Math.exp(-index / 4))),
                momentum: true,
            })),
        ];
        expect(countFlips(singleMmfNotch)).toBe(1);

        // Slow Mac Mouse Fix notches 250ms and 400ms apart (momentum tail bridges 200ms idle gap) -> 1 flip per notch.
        for (const periodMs of [250, 400]) {
            const samples: IWheelSample[] = [];
            for (let notch = 0; notch < 6; notch += 1) {
                const t0 = notch * periodMs;
                for (let step = 0; step < 8; step += 1) {
                    samples.push({timeStamp: t0 + step * 16, deltaY: 12, momentum: false});
                }
                for (let t = 128; t < periodMs; t += 16) {
                    samples.push({timeStamp: t0 + t, deltaY: 4, momentum: true});
                }
            }
            expect(countFlips(samples)).toBe(6);
        }

        // Fluctuating macOS-accelerated wheel spin (120, 80, 90, 75, 110, 85 @ 16ms over 1s).
        const pattern = [120, 80, 90, 75, 110, 85];
        const fluctuatingFlips = countFlips(
            Array.from({length: 62}, (_, index) => ({
                timeStamp: index * 16,
                deltaY: pattern[index % pattern.length]!,
                momentum: false,
            })),
        );
        expect(fluctuatingFlips).toBeGreaterThanOrEqual(15);

        // Equal-speed 60Hz and 120Hz constant drags both turn fast (120Hz is no longer blocked below 40px/packet)
        // and stay closely matched in throughput.
        const drag60HzMedium = countFlips(
            Array.from({length: 62}, (_, index) => ({
                timeStamp: index * 16,
                deltaY: 24,
                momentum: false,
            })),
        );
        const drag120HzMedium = countFlips(
            Array.from({length: 124}, (_, index) => ({
                timeStamp: index * 8,
                deltaY: 12,
                momentum: false,
            })),
        );
        expect(drag60HzMedium).toBeGreaterThanOrEqual(9);
        expect(Math.abs(drag60HzMedium - drag120HzMedium)).toBeLessThanOrEqual(1);

        const drag120HzFast = countFlips(
            Array.from({length: 124}, (_, index) => ({
                timeStamp: index * 8,
                deltaY: 20,
                momentum: false,
            })),
        );
        expect(drag120HzFast).toBeGreaterThanOrEqual(16);

        // Steady ~30px drag every 30ms over 600ms (1 px/ms active constant scroll) turns multiple pages.
        const steadyDragFlips = countFlips(
            Array.from({length: 20}, (_, index) => ({
                timeStamp: index * 30,
                deltaY: 28 + (index % 4),
                momentum: false,
            })),
        );
        expect(steadyDragFlips).toBeGreaterThanOrEqual(3);
    });

    it('keeps ramps with dips, long ramps, coalesced tail bumps, rate steps, and slow micro-creep bounded to one flip', () => {
        const tupleSamples = (tuples: ReadonlyArray<readonly [timeStamp: number, deltaY: number, deltaMode?: number]>) =>
            tuples.map(([timeStamp, deltaY, deltaMode]) => ({timeStamp, deltaY, deltaMode}));

        // Finger ramp with a mid-ramp dip followed by decay -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 6],
                    [16, 14],
                    [32, 11],
                    [48, 22],
                    [64, 30],
                    [96, 24],
                    [140, 16],
                    [200, 10],
                    [260, 5],
                ]),
            ),
        ).toBe(1);

        // Long ramp with a single deep dip near hold -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 6],
                    [40, 20],
                    [104, 40],
                    [168, 18],
                    [184, 25],
                    [200, 34],
                    [216, 42],
                    [232, 35],
                    [264, 19],
                    [300, 8],
                ]),
            ),
        ).toBe(1);

        // Monotone ramp longer than 160ms then decays -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 6],
                    [32, 12],
                    [64, 18],
                    [96, 24],
                    [128, 30],
                    [160, 36],
                    [192, 39],
                    [224, 24],
                    [280, 10],
                ]),
            ),
        ).toBe(1);

        // Long plateau ramp with a mid-ramp dip to 19 -> 1 flip.
        expect(
            countFlips(
                [6, 14, 23, 29, 36, 40, 41, 41, 41, 40, 32, 19, 26, 30, 35, 37, 31, 24, 17, 9].map((deltaY, index) => ({
                    timeStamp: index * 16,
                    deltaY,
                })),
            ),
        ).toBe(1);

        // Decaying late coalesced tail -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 60],
                    [16, 45],
                    [32, 32],
                    [48, 22],
                    [64, 18],
                    [80, 17],
                    [96, 16],
                    [192, 90],
                    [208, 14],
                    [272, 52],
                    [288, 12],
                ]),
            ),
        ).toBe(1);

        // Decaying tail delivered in coalesced 1, 2, then 4-sample batches -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 140],
                    [16, 100],
                    [32, 70],
                    [48, 48],
                    [64, 34],
                    [80, 24],
                    [96, 19],
                    [112, 17],
                    [128, 16],
                    [144, 16],
                    [160, 16],
                    [176, 16],
                    [192, 16],
                    [224, 30],
                    [288, 54],
                    [304, 12],
                ]),
            ),
        ).toBe(1);

        // Two long 192ms coalesced tail batches (96px then 92px) use actual elapsed time -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 140],
                    [16, 100],
                    [32, 70],
                    [48, 48],
                    [64, 34],
                    [80, 24],
                    [96, 19],
                    [112, 17],
                    [128, 16],
                    [144, 13],
                    [160, 10],
                    [176, 8],
                    [192, 8],
                    [384, 96],
                    [576, 92],
                ]),
            ),
        ).toBe(1);

        // Decaying tail with one coalesced pair -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 140],
                    [60, 80],
                    [120, 40],
                    [180, 20],
                    [196, 38],
                    [212, 18],
                    [228, 14],
                    [244, 10],
                ]),
            ),
        ).toBe(1);

        // Decaying tail where event rate halves (16ms -> 32ms, 2x step then decays) -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 140],
                    [16, 110],
                    [32, 80],
                    [48, 55],
                    [64, 38],
                    [80, 26],
                    [96, 20],
                    [112, 18],
                    [128, 17],
                    [144, 16],
                    [160, 15],
                    [176, 14],
                    [208, 26],
                    [240, 24],
                    [272, 22],
                    [304, 20],
                ]),
            ),
        ).toBe(1);

        // Single dropped-frame stutter during flat low tail -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 140],
                    [16, 90],
                    [32, 50],
                    [48, 24],
                    [64, 16],
                    [160, 16],
                    [192, 15],
                    [208, 16],
                    [224, 16],
                ]),
            ),
        ).toBe(1);

        // Slow 1-3px micro-creep over 800ms -> 1 flip.
        expect(countFlips(Array.from({length: 25}, (_, index) => ({timeStamp: index * 32, deltaY: (index % 3) + 1})))).toBe(1);

        // Decaying discrete line-mode tail with a single bump -> 1 flip.
        expect(
            countFlips(
                tupleSamples([
                    [0, 48, 1],
                    [100, 16, 1],
                    [200, 32, 1],
                    [300, 16, 1],
                ]),
            ),
        ).toBe(1);
    });
});
