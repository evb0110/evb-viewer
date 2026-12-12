import { describe, expect, it } from 'vitest';
import { useMultiSelection } from '@app/composables/useMultiSelection';

describe('useMultiSelection', () => {
    it('uses a fallback anchor for an initial shift range selection', () => {
        const selection = useMultiSelection<number>();

        selection.toggle(3, [1, 2, 3, 4], {
            shift: true,
            fallbackAnchor: 1,
        });

        expect([...selection.selected.value]).toEqual([1, 2, 3]);
        expect(selection.anchor.value).toBe(1);
    });
});
