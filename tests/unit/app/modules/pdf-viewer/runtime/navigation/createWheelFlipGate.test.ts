import {describe, expect, it} from 'vitest';
import {createWheelFlipGate} from '@app/modules/document-viewer/single-page-wheel/createWheelFlipGate';

describe('createWheelFlipGate', () => {
    it('blocks same-direction flips inside the cooldown window', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 10,
            deltaY: 120,
        });

        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 40,
                deltaY: 120,
            }),
        ).toBe(true);
        // After a quiet gap (>= 200ms) a new gesture flips immediately.
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 240,
                deltaY: 120,
            }),
        ).toBe(false);
    });

    it('allows immediate flips after direction changes', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 10,
            deltaY: 120,
        });

        expect(
            gate.shouldBlockFlip(-1, {
                timeStamp: 40,
                deltaY: -40,
            }),
        ).toBe(false);
    });

    it('blocks decaying inertia tails of any length for both small and large smooth scrolls', () => {
        const gate = createWheelFlipGate();

        // Small smooth scroll starting at deltaY=36 and decaying over 900ms.
        gate.recordFlip(1, {
            timeStamp: 10,
            deltaY: 36,
        });
        for (let step = 1; step <= 30; step += 1) {
            const deltaY = Math.max(1, Math.round(36 * Math.exp(-0.12 * step)));
            expect(
                gate.shouldBlockFlip(1, {
                    timeStamp: 10 + step * 30,
                    deltaY,
                }),
            ).toBe(true);
        }

        // After a quiet pause (>= 200ms), the next scroll starts a new gesture and flips.
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 1_150,
                deltaY: 36,
            }),
        ).toBe(false);
    });

    it('tracks the peak delta of an ease-in smooth scroll so its decaying tail stays blocked', () => {
        const gate = createWheelFlipGate();

        // Smooth scroll ramps up (8 -> 24 -> 52) then decays (34 -> 20 -> 10 -> 4).
        gate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 8,
        });
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 16,
                deltaY: 24,
            }),
        ).toBe(true);
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 32,
                deltaY: 52,
            }),
        ).toBe(true);
        for (const [timeStamp, deltaY] of [
            [120, 34],
            [200, 20],
            [280, 12],
            [360, 6],
        ] as const) {
            expect(
                gate.shouldBlockFlip(1, {
                    timeStamp,
                    deltaY,
                }),
            ).toBe(true);
        }
    });

    it('blocks non-cancelable native inertia packets regardless of spacing', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 120,
            cancelable: true,
        });

        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 350,
                deltaY: 120,
                cancelable: false,
            }),
        ).toBe(true);
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 800,
                deltaY: 120,
                cancelable: false,
            }),
        ).toBe(true);
        // A new cancelable packet after a non-cancelable sequence starts a new gesture.
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 850,
                deltaY: 120,
                cancelable: true,
            }),
        ).toBe(false);
    });

    it('absorbs mid-gesture horizontal or diagonal jitter without resetting or falsely reversing the flip gate', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 10,
            deltaY: 80,
        });
        // Diagonal jitter (even with a tiny opposing deltaY wobble) belongs to the active flip gesture.
        expect(
            gate.consumeGestureJitter({
                timeStamp: 30,
                deltaY: -1,
            }),
        ).toBe(true);
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 50,
                deltaY: 20,
            }),
        ).toBe(true);

        // Once the gesture goes quiet, jitter is no longer absorbed.
        expect(
            gate.consumeGestureJitter({
                timeStamp: 300,
                deltaY: 0,
            }),
        ).toBe(false);
    });

    it('allows sustained full-strength cancelable notched-wheel spinning at a steady cadence', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 180,
            cancelable: true,
        });
        for (const timeStamp of [40, 80, 120, 160, 200, 240]) {
            expect(
                gate.shouldBlockFlip(1, {
                    timeStamp,
                    deltaY: 180,
                    cancelable: true,
                }),
            ).toBe(true);
        }
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 280,
                deltaY: 180,
                cancelable: true,
            }),
        ).toBe(false);
    });

    it('keeps blocking a slowly decreasing same-direction tail even above the delta floor', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 120,
            cancelable: true,
        });
        for (const [timeStamp, deltaY] of [
            [70, 116],
            [140, 112],
            [210, 108],
            [280, 104],
        ] as const) {
            expect(
                gate.shouldBlockFlip(1, {
                    timeStamp,
                    deltaY,
                    cancelable: true,
                }),
            ).toBe(true);
        }
    });

    it('keeps blocking a rounded decaying plateau below peak while allowing steady full-strength line-mode notches', () => {
        const decayingGate = createWheelFlipGate();
        decayingGate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 120,
            cancelable: true,
        });
        for (const [timeStamp, deltaY] of [
            [90, 112],
            [180, 100],
            [270, 100],
        ] as const) {
            expect(
                decayingGate.shouldBlockFlip(1, {
                    timeStamp,
                    deltaY,
                    cancelable: true,
                }),
            ).toBe(true);
        }

        // Normalized 3-line wheel notches (3 * 16 = 48 px) renew cleanly at steady cadence.
        const lineModeGate = createWheelFlipGate();
        lineModeGate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 48,
            cancelable: true,
        });
        expect(
            lineModeGate.shouldBlockFlip(1, {
                timeStamp: 140,
                deltaY: 48,
                cancelable: true,
            }),
        ).toBe(true);
        expect(
            lineModeGate.shouldBlockFlip(1, {
                timeStamp: 280,
                deltaY: 48,
                cancelable: true,
            }),
        ).toBe(false);
    });

    it('allows the next edge flip after interior page scrolling', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 10,
            deltaY: 120,
        });
        gate.recordInteriorScroll({
            timeStamp: 40,
            deltaY: 30,
        });

        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 200,
                deltaY: 30,
            }),
        ).toBe(false);
    });

    it('clears gate state on reset', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip(1, {
            timeStamp: 10,
            deltaY: 120,
        });
        gate.reset();

        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 40,
                deltaY: 120,
            }),
        ).toBe(false);
    });

    it('keeps blocking strictly decreasing and rounded decaying tails above 90% of peak over 280ms', () => {
        for (const samples of [
            [
                [56, 118],
                [112, 116],
                [168, 114],
                [224, 112],
                [280, 110],
            ],
            [
                [56, 118],
                [112, 116],
                [168, 114],
                [224, 112],
                [280, 112],
            ],
        ] as const) {
            const gate = createWheelFlipGate();
            gate.recordFlip(1, {
                timeStamp: 0,
                deltaY: 120,
                cancelable: true,
            });
            for (const [timeStamp, deltaY] of samples) {
                expect(
                    gate.shouldBlockFlip(1, {
                        timeStamp,
                        deltaY,
                        cancelable: true,
                    }),
                ).toBe(true);
            }
        }
    });

    it('keeps a cancelable tail fenced across a >200ms gap while the host wheel sequence remains open', () => {
        let hostSequenceOpen = true;
        const gate = createWheelFlipGate({isWheelSequenceOpen: () => hostSequenceOpen});

        gate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 120,
            cancelable: true,
        });
        // 250ms delivery gap exceeds the 200ms timing fallback, but the host
        // sequence has not ended yet so this decaying tail must stay blocked.
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 250,
                deltaY: 80,
                cancelable: true,
            }),
        ).toBe(true);
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 500,
                deltaY: 40,
                cancelable: true,
            }),
        ).toBe(true);

        // Once the host closes the sequence, a new gesture flips after the gap.
        hostSequenceOpen = false;
        expect(
            gate.shouldBlockFlip(1, {
                timeStamp: 750,
                deltaY: 120,
                cancelable: true,
            }),
        ).toBe(false);
    });

    it('allows repeated 1-line, 2-line, and small page-mode notches below 40px after cooldown', () => {
        // Sixteen 1-line packets (16 px) spaced 100ms apart should keep turning pages.
        const oneLineGate = createWheelFlipGate();
        let oneLineFlips = 0;
        for (let index = 0; index < 16; index += 1) {
            const packet = {
                timeStamp: index * 100,
                deltaY: 16,
                deltaMode: 1,
                cancelable: true,
            };
            if (!oneLineGate.shouldBlockFlip(1, packet)) {
                oneLineGate.recordFlip(1, packet);
                oneLineFlips += 1;
            }
        }
        expect(oneLineFlips).toBeGreaterThanOrEqual(5);

        // Repeated 2-line packets (32 px) spaced 100ms apart also renew cleanly.
        const twoLineGate = createWheelFlipGate();
        let twoLineFlips = 0;
        for (let index = 0; index < 10; index += 1) {
            const packet = {
                timeStamp: index * 100,
                deltaY: 32,
                deltaMode: 1,
                cancelable: true,
            };
            if (!twoLineGate.shouldBlockFlip(1, packet)) {
                twoLineGate.recordFlip(1, packet);
                twoLineFlips += 1;
            }
        }
        expect(twoLineFlips).toBeGreaterThanOrEqual(3);

        // Repeated page-mode notches (even in a tiny viewport < 40px) also renew.
        const pageModeGate = createWheelFlipGate();
        pageModeGate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 24,
            deltaMode: 2,
            cancelable: true,
        });
        expect(
            pageModeGate.shouldBlockFlip(1, {
                timeStamp: 140,
                deltaY: 24,
                deltaMode: 2,
                cancelable: true,
            }),
        ).toBe(true);
        expect(
            pageModeGate.shouldBlockFlip(1, {
                timeStamp: 280,
                deltaY: 24,
                deltaMode: 2,
                cancelable: true,
            }),
        ).toBe(false);

        // A decaying line-mode sequence stays blocked.
        const decayingLineGate = createWheelFlipGate();
        decayingLineGate.recordFlip(1, {
            timeStamp: 0,
            deltaY: 48,
            deltaMode: 1,
            cancelable: true,
        });
        expect(
            decayingLineGate.shouldBlockFlip(1, {
                timeStamp: 140,
                deltaY: 32,
                deltaMode: 1,
                cancelable: true,
            }),
        ).toBe(true);
        expect(
            decayingLineGate.shouldBlockFlip(1, {
                timeStamp: 280,
                deltaY: 16,
                deltaMode: 1,
                cancelable: true,
            }),
        ).toBe(true);
    });

    it('renews rapid follow-up flicks after proven decay even when weaker than the first flick or gentle', () => {
        function countFlips(samples: ReadonlyArray<readonly [timeStamp: number, deltaY: number, deltaMode?: number]>) {
            const gate = createWheelFlipGate();
            let flips = 0;
            for (const [timeStamp, deltaY, deltaMode] of samples) {
                const packet = {timeStamp, deltaY, deltaMode, cancelable: true};
                if (!gate.shouldBlockFlip(1, packet)) {
                    gate.recordFlip(1, packet);
                    flips += 1;
                }
            }
            return flips;
        }

        // Second weaker flick during first flick's decaying tail -> exactly 2 flips.
        expect(
            countFlips([
                [0, 140],
                [32, 100],
                [64, 65],
                [96, 40],
                [128, 22],
                [160, 10],
                [192, 22],
                [208, 42],
                [224, 56],
                [256, 36],
                [288, 20],
                [320, 8],
            ]),
        ).toBe(2);

        // Four rapid flicks each starting during the prior tail, including gentle 30px-peak flicks -> exactly 4 flips.
        expect(
            countFlips([
                // Flick 1 (peak 140)
                [0, 140],
                [60, 60],
                [120, 24],
                [170, 8],
                // Flick 2 (peak 56)
                [190, 20],
                [206, 40],
                [222, 56],
                [280, 26],
                [340, 10],
                [380, 6],
                // Flick 3 (gentle peak 30)
                [400, 14],
                [416, 24],
                [432, 30],
                [490, 14],
                [560, 5],
                // Flick 4 (gentle peak 28)
                [600, 12],
                [616, 20],
                [632, 28],
                [690, 12],
                [760, 4],
            ]),
        ).toBe(4);

        // Stronger second flick starting after proven decay -> exactly 2 flips.
        expect(
            countFlips([
                [0, 30],
                [60, 18],
                [120, 12],
                [160, 10],
                [190, 40],
                [206, 55],
                [260, 32],
                [320, 12],
            ]),
        ).toBe(2);

        // Deliberate 30px follow-up after decaying to 16px valley -> exactly 2 flips.
        expect(
            countFlips([
                [0, 140],
                [16, 110],
                [48, 80],
                [96, 45],
                [160, 24],
                [192, 16],
                [208, 21],
                [224, 26],
                [240, 30],
                [256, 22],
                [272, 14],
            ]),
        ).toBe(2);

        // Sharp 8 -> 30 -> 24 follow-up flick at both 16ms and 50ms cadence -> exactly 2 flips.
        expect(
            countFlips([
                [0, 140],
                [32, 90],
                [64, 50],
                [112, 24],
                [160, 12],
                [192, 8],
                [208, 30],
                [224, 24],
                [240, 16],
                [256, 10],
            ]),
        ).toBe(2);
        expect(countFlips([140, 90, 50, 24, 12, 8, 30, 24, 16, 10].map((deltaY, index) => [index * 50, deltaY] as const))).toBe(2);

        // 120Hz trackpad gentle follow-up (10 -> 14 -> 12 at 8ms cadence) -> exactly 2 flips.
        expect(
            countFlips([
                [0, 60],
                [8, 45],
                [16, 32],
                [24, 22],
                [32, 16],
                [48, 9],
                [64, 6],
                [96, 4],
                [144, 3],
                [176, 3],
                [184, 10],
                [192, 14],
                [200, 12],
                [208, 8],
            ]),
        ).toBe(2);
    });

    it('keeps ramps with dips, long ramps, coalesced tail bumps, rate steps, and drags bounded to one flip', () => {
        function countFlips(samples: ReadonlyArray<readonly [timeStamp: number, deltaY: number, deltaMode?: number]>) {
            const gate = createWheelFlipGate();
            let flips = 0;
            for (const [timeStamp, deltaY, deltaMode] of samples) {
                const packet = {timeStamp, deltaY, deltaMode, cancelable: true};
                if (!gate.shouldBlockFlip(1, packet)) {
                    gate.recordFlip(1, packet);
                    flips += 1;
                }
            }
            return flips;
        }

        // Finger ramp with a mid-ramp dip followed by decay -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Long ramp with a single deep dip near cooldown -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Monotone ramp longer than cooldown (160ms) -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Long plateau ramp with a mid-ramp dip to 19 -> 1 flip.
        expect(
            countFlips(
                [6, 14, 23, 29, 36, 40, 41, 41, 41, 40, 32, 19, 26, 30, 35, 37, 31, 24, 17, 9].map(
                    (deltaY, index) => [index * 16, deltaY] as const,
                ),
            ),
        ).toBe(1);

        // Decaying late coalesced tail (60 -> 16/16ms -> 90/96ms -> 14/16ms -> 52/64ms) -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Decaying tail delivered in coalesced 1, 2, then 4-sample batches (16, 30, 54) -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Single late packet before coalesced 2- and 4-sample batches still stays bounded to 1 flip.
        expect(
            countFlips([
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
                [192, 16],
                [224, 30],
                [288, 54],
                [304, 12],
            ]),
        ).toBe(1);

        // Two long 192ms coalesced tail batches (96px then 92px) use actual elapsed time -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Decaying tail with one coalesced pair -> 1 flip.
        expect(
            countFlips([
                [0, 140],
                [60, 80],
                [120, 40],
                [180, 20],
                [196, 38],
                [212, 18],
                [228, 14],
                [244, 10],
            ]),
        ).toBe(1);

        // Decaying tail where event rate halves (16ms -> 32ms, 2x step then decays) -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Single dropped-frame stutter during flat low tail -> 1 flip.
        expect(
            countFlips([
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
        ).toBe(1);

        // Slow 1-3px drag over 800ms -> 1 flip.
        expect(countFlips(Array.from({length: 25}, (_, index) => [index * 32, (index % 3) + 1] as const))).toBe(1);

        // Steady ~30px drag over 600ms -> 1 flip.
        expect(countFlips(Array.from({length: 20}, (_, index) => [index * 30, 28 + (index % 4)] as const))).toBe(1);

        // Decaying discrete line-mode tail with a single bump -> 1 flip.
        expect(
            countFlips([
                [0, 48, 1],
                [100, 16, 1],
                [200, 32, 1],
                [300, 16, 1],
            ]),
        ).toBe(1);
    });
});
