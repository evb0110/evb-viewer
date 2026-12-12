import { describe, expect, it } from 'vitest';
import { createWheelFlipGate } from '@app/modules/document-viewer/single-page-wheel/createWheelFlipGate';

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
        const packet = { cancelable: true, ...sample };
        if (!gate.shouldBlockFlip(packet)) {
            gate.recordFlip(packet);
            flips += 1;
        }
    }
    return flips;
}

describe('createWheelFlipGate', () => {
    it('blocks decaying inertia tails of any length for both small and large smooth scrolls', () => {
        const gate = createWheelFlipGate();

        gate.recordFlip({ timeStamp: 10, deltaY: 36 });
        for (let step = 1; step <= 30; step += 1) {
            const deltaY = Math.max(1, Math.round(36 * Math.exp(-0.12 * step)));
            expect(gate.shouldBlockFlip({ timeStamp: 10 + step * 30, deltaY })).toBe(true);
        }

        // After a quiet pause (>= 200ms), the next scroll starts a new gesture and flips.
        expect(gate.shouldBlockFlip({ timeStamp: 1_150, deltaY: 36 })).toBe(false);
    });

    it('blocks native momentum tails completely and turns immediately on post-momentum active contact', () => {
        // Flagged momentum from idle produces zero flips.
        expect(
            countFlips([
                { timeStamp: 0, deltaY: 80, momentum: true },
                { timeStamp: 16, deltaY: 60, momentum: true },
                { timeStamp: 32, deltaY: 40, momentum: true },
            ]),
        ).toBe(0);

        // Single flick with a long flagged momentum tail -> exactly 1 flip.
        expect(
            countFlips([
                { timeStamp: 0, deltaY: 20, momentum: false },
                { timeStamp: 16, deltaY: 45, momentum: false },
                { timeStamp: 32, deltaY: 60, momentum: false },
                { timeStamp: 48, deltaY: 40, momentum: false },
                ...Array.from({ length: 60 }, (_, index) => ({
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
                samples.push({ timeStamp: t0, deltaY: 30, momentum: false });
                samples.push({ timeStamp: t0 + 16, deltaY: 40, momentum: false });
                samples.push({ timeStamp: t0 + 32, deltaY: 24, momentum: false });
                for (let tail = 48; tail < spacingMs; tail += 16) {
                    samples.push({ timeStamp: t0 + tail, deltaY: 12, momentum: true });
                }
            }
            expect(countFlips(samples)).toBe(6);
        }

        // Zero-delta packets after momentum (such as Mac Mouse Fix MayBegin/Cancelled)
        // must not break coasting or start a spurious gesture.
        const gate = createWheelFlipGate();
        const first = { timeStamp: 0, deltaY: 30, momentum: false };
        expect(gate.shouldBlockFlip(first)).toBe(false);
        gate.recordFlip(first);
        expect(gate.shouldBlockFlip({ timeStamp: 32, deltaY: 16, momentum: true })).toBe(true);
        expect(gate.consumeGestureJitter({ timeStamp: 64, deltaY: 0, momentum: false })).toBe(true);
        expect(gate.shouldBlockFlip({ timeStamp: 96, deltaY: 10, momentum: true })).toBe(true);
        // Active moving packet after the zero-delta packet still starts a new gesture and flips.
        expect(gate.shouldBlockFlip({ timeStamp: 120, deltaY: 25, momentum: false })).toBe(false);
    });
});
