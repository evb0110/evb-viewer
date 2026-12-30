import { describe, expect, it } from 'vitest';
import { MAX_IPC_PATH_LENGTH, assertNonEmptyString } from '@contracts/ipcAssertions';

describe('ipcAssertions', () => {
    it('trims and validates non-empty strings', () => {
        expect(assertNonEmptyString('  abc  ', 'field')).toBe('abc');
        expect(() => assertNonEmptyString('', 'field')).toThrowError('field must not be empty');
        expect(() => assertNonEmptyString('a\0b', 'field')).toThrowError('field must not contain NUL bytes');
    });

    it('enforces max length for strings', () => {
        const tooLong = 'a'.repeat(MAX_IPC_PATH_LENGTH + 1);
        expect(() => assertNonEmptyString(tooLong, 'field')).toThrowError(`field exceeds maximum length (${MAX_IPC_PATH_LENGTH})`);
    });
});
