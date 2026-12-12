import { describe, expect, it } from 'vitest';
import { isTimeoutError } from '@contracts/isTimeoutError';

describe('isTimeoutError', () => {
    it('recognizes the legacy Error-based timeout shape', () => {
        const error = new Error('Timed out');
        error.name = 'TimeoutError';

        expect(isTimeoutError(error)).toBe(true);
    });

    it('does not classify unrelated errors as timeouts', () => {
        expect(isTimeoutError(new Error('The operation failed'))).toBe(false);
        expect(isTimeoutError(null)).toBe(false);
    });
});
