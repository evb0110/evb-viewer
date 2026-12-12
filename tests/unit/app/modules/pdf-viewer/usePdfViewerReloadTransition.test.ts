import { describe, expect, it } from 'vitest';
import { usePdfViewerReloadTransition } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerReloadTransition';

describe('usePdfViewerReloadTransition', () => {
    it('keeps a newer visual reload active when the older reload ends', () => {
        const transition = usePdfViewerReloadTransition({});
        const firstToken = transition.beginVisualReloadTransition('first');
        const secondToken = transition.beginVisualReloadTransition('second');

        transition.endVisualReloadTransition(firstToken, 'stale');
        expect(transition.isVisualReloadTransitionActive.value).toBe(true);

        transition.endVisualReloadTransition(secondToken, 'complete');
        expect(transition.isVisualReloadTransitionActive.value).toBe(false);
    });
});
