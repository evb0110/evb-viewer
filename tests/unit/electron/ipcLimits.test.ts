import { describe, expect, it } from 'vitest';
import { normalizeBoundedString } from '@electron/utils/ipcLimits';

describe('ipcLimits', () => {
    it('rejects missing, empty, and oversized strings', () => {
        expect(() => normalizeBoundedString(12, 'requestId')).toThrow('requestId must be a string');
        expect(() => normalizeBoundedString('   ', 'requestId')).toThrow('requestId must not be empty');
        expect(() => normalizeBoundedString('abcdef', 'requestId', 5)).toThrow('requestId exceeds maximum length (5)');
    });
});
