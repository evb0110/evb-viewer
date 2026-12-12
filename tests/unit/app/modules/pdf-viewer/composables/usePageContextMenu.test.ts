// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { effectScope, nextTick } from 'vue';
import { usePageContextMenu } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePageContextMenu';

describe('usePageContextMenu', () => {
    it('closes the thumbnail menu when the window resizes instead of leaving it stranded', async () => {
        const scope = effectScope();
        const contextMenu = scope.run(() => usePageContextMenu())!;

        try {
            contextMenu.showPageContextMenu({
                clientX: 40,
                clientY: 60,
                clickedPage: 2,
                pages: [2],
                selection: null,
            });
            await nextTick();
            expect(contextMenu.pageContextMenu.value.visible).toBe(true);

            window.dispatchEvent(new Event('resize'));

            expect(contextMenu.pageContextMenu.value.visible).toBe(false);
        } finally {
            scope.stop();
        }
    });
});
