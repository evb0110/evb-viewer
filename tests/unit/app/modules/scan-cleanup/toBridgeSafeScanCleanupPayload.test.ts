import { describe, expect, it } from 'vitest';
import { reactive } from 'vue';
import { toBridgeSafeScanCleanupPayload } from '@app/modules/scan-cleanup/runtime/toBridgeSafeScanCleanupPayload';

describe('toBridgeSafeScanCleanupPayload', () => {
    it('converts reactive Maps and Sets and drops undefined values', () => {
        const safe = toBridgeSafeScanCleanupPayload({
            classifications: reactive(new Map([[1, { kind: 'spread' }]])),
            pages: new Set([1, 2]),
            skip: undefined,
        });
        expect(() => structuredClone(safe)).not.toThrow();
        expect(safe).toEqual({
            classifications: { '1': { kind: 'spread' } },
            pages: [1, 2],
        });
    });

    it('rejects non-plain class instances loudly', () => {
        class Exotic {
            value = 1;
        }
        expect(() => toBridgeSafeScanCleanupPayload({ value: new Exotic() })).toThrow(/non-plain object/);
    });
});
