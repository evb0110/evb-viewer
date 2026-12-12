import {
    getUnprovenNativeTerminationDetail,
    hasNativeErrorCode,
    isNativeErrorEnvelope,
    markUnprovenNativeTermination,
} from '@contracts/nativeErrors';
import { describe, expect, it } from 'vitest';

describe('native error envelopes', () => {
    it('rejects unknown and message-only failures', () => {
        expect(
            isNativeErrorEnvelope({
                code: 'search-failed',
                message: 'detail',
            }),
        ).toBe(false);
        expect(hasNativeErrorCode({ message: 'encrypted document' })).toBe(false);
    });

    it('unwraps unproven native termination details across SuppressedError, AggregateError, and cycles', () => {
        const markedPrimary = markUnprovenNativeTermination(new Error('primary'), 'primary child alive');
        const markedDisposer = markUnprovenNativeTermination(new Error('disposer'), 'disposer child alive');
        const plain = new Error('plain');

        expect(getUnprovenNativeTerminationDetail(new SuppressedError(plain, markedPrimary))).toBe('primary child alive');
        expect(getUnprovenNativeTerminationDetail(new SuppressedError(markedDisposer, plain))).toBe('disposer child alive');
        expect(getUnprovenNativeTerminationDetail(new SuppressedError(markedDisposer, markedPrimary))).toBe('primary child alive');
        expect(
            getUnprovenNativeTerminationDetail(
                new SuppressedError(plain, new AggregateError([plain, new SuppressedError(markedDisposer, plain)], 'joined')),
            ),
        ).toBe('disposer child alive');

        const cyclicAggregate = new AggregateError([], 'cyclic');
        cyclicAggregate.errors.push(cyclicAggregate);
        expect(getUnprovenNativeTerminationDetail(cyclicAggregate)).toBeUndefined();

        const cyclicSuppressed = new SuppressedError(plain, plain);
        cyclicSuppressed.suppressed = cyclicSuppressed;
        cyclicSuppressed.error = cyclicSuppressed;
        expect(getUnprovenNativeTerminationDetail(cyclicSuppressed)).toBeUndefined();

        expect(getUnprovenNativeTerminationDetail(new Error('wrapped', { cause: markedPrimary }))).toBe('primary child alive');
        expect(getUnprovenNativeTerminationDetail(new Error('outer', { cause: new Error('inner', { cause: markedDisposer }) }))).toBe(
            'disposer child alive',
        );
        expect(
            getUnprovenNativeTerminationDetail(new Error('outer', { cause: new AggregateError([plain, markedPrimary], 'joined') })),
        ).toBe('primary child alive');

        const cyclicCause = new Error('cyclic cause');
        cyclicCause.cause = cyclicCause;
        expect(getUnprovenNativeTerminationDetail(cyclicCause)).toBeUndefined();
    });
});
