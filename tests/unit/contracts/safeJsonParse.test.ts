import { describe, expect, it } from 'vitest';
import { safeJsonParse } from '@contracts/safeJsonParse';

describe('safeJsonParse', () => {
    it.each([['{"__proto__":{"polluted":true}}'], ['{"constructor":{"prototype":{"polluted":true}}}']])(
        'rejects unsafe JSON key payload %s',
        (source) => {
            expect(() => safeJsonParse(source)).toThrow(SyntaxError);
            expect(({} as Record<string, unknown>).polluted).toBeUndefined();
        },
    );
});
