import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    createPageShortcutDeps as createDeps,
    pressShortcut,
    resetPageShortcutsTest,
    restorePageShortcutsTest,
} from '@tests/helpers/usePageShortcutsTestFixtures';

describe('usePageShortcuts', () => {
    beforeEach(resetPageShortcutsTest);
    afterEach(restorePageShortcutsTest);

    it('pages the document with PageUp/PageDown/Home/End through the workspace navigation chain', async () => {
        const deps = createDeps();
        const { usePageShortcuts } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts(deps);

        expect(pressShortcut('PageDown')).toHaveBeenCalledOnce();
        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(1, 4, { navigationSource: 'toolbar' });

        expect(pressShortcut('PageUp')).toHaveBeenCalledOnce();
        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(2, 2, { navigationSource: 'toolbar' });

        expect(pressShortcut('Home')).toHaveBeenCalledOnce();
        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(3, 1, { navigationSource: 'toolbar' });

        expect(pressShortcut('End')).toHaveBeenCalledOnce();
        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(4, 10, { navigationSource: 'toolbar' });
    });

    it('steps a whole spread in facing view modes', async () => {
        const deps = createDeps();
        deps.viewMode.value = 'facing';
        const { usePageShortcuts } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts(deps);

        pressShortcut('PageDown');
        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(1, 5, { navigationSource: 'toolbar' });

        pressShortcut('PageUp');
        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(2, 1, { navigationSource: 'toolbar' });
    });

    it('composes rapid paging from the pending navigation page, not the settled page', async () => {
        const deps = createDeps();
        const { usePageShortcuts } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts(deps);

        pressShortcut('PageDown');
        deps.navigationPage.value = 4;
        pressShortcut('PageDown');

        expect(deps.handleGoToPage).toHaveBeenNthCalledWith(2, 5, { navigationSource: 'toolbar' });
    });

    it('keeps paging keys inert while typing in editable controls', async () => {
        const deps = createDeps();
        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        const fakeNoteEditor = {
            isContentEditable: true,
            closest: () => null,
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);
        Object.setPrototypeOf(fakeNoteEditor, HTMLElement.prototype);
        const { usePageShortcuts } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts(deps);

        for (const target of [fakeInput, fakeNoteEditor]) {
            for (const key of ['PageDown', 'PageUp', 'Home', 'End']) {
                expect(pressShortcut(key, { target })).not.toHaveBeenCalled();
            }
        }
        expect(deps.handleGoToPage).not.toHaveBeenCalled();
    });
});
