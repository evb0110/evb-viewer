import type * as TViMockOriginalModule from '@app/constants/storageKeys';

import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@app/constants/storageKeys', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    STORAGE_KEYS: {
        HIGHLIGHT_MODE: 'pdfHighlightMode',
    },
}));

const { clearHighlightAPIForLayer, createCssHighlightState, updateHighlightAPI, registerHighlightRange, getHighlightMode } =
    await import('@app/modules/pdf-viewer/engine/search/pdfSearchHighlightCss');

beforeEach(() => {
    vi.unstubAllGlobals();
});

function stubHighlightApi() {
    vi.stubGlobal('CSS', { highlights: new Map() });
    vi.stubGlobal(
        'Highlight',
        vi.fn(() => ({ enabled: true })),
    );
}

describe('linked-view CSS registry ownership', () => {
    it('retains both viewers and removes only the clearing layer contribution', () => {
        const registry = new Map<string, Highlight>();
        vi.stubGlobal('CSS', { highlights: registry });
        vi.stubGlobal(
            'Highlight',
            class extends Set<Range> {
                constructor(...ranges: Range[]) {
                    super(ranges);
                }
            },
        );
        const first = createCssHighlightState();
        const second = createCssHighlightState();
        const firstLayer = {} as HTMLElement;
        const secondLayer = {} as HTMLElement;
        const firstRange = {} as Range;
        const secondRange = {} as Range;
        // Linked views may use the same local ID; Range identity owns registry membership.
        registerHighlightRange(first, firstLayer, firstRange, true, 'same-id');
        registerHighlightRange(second, secondLayer, secondRange, true, 'same-id');
        updateHighlightAPI(first, 'normal', 'current');
        updateHighlightAPI(second, 'normal', 'current');
        expect([...registry.get('current')!]).toEqual([firstRange, secondRange]);
        clearHighlightAPIForLayer(first, firstLayer, 'normal', 'current');
        expect([...registry.get('current')!]).toEqual([secondRange]);
        clearHighlightAPIForLayer(second, secondLayer, 'normal', 'current');
        expect(registry.has('current')).toBe(false);
    });
});

describe('getHighlightMode', () => {
    it('falls back to dom when reading highlight mode throws', () => {
        stubHighlightApi();
        vi.stubGlobal('window', {
            localStorage: {
                getItem: vi.fn(() => {
                    throw new Error('storage blocked');
                }),
            },
        });

        expect(getHighlightMode()).toBe('dom');
    });
});
