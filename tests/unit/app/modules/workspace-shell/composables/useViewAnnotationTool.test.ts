import {describe, expect, it, vi} from 'vitest';
import {ref} from 'vue';
import {useViewAnnotationTool} from '@app/modules/workspace-shell/composables/useViewAnnotationTool';

function createHarness() {
    const viewer = {prepareAnnotationToolChange: vi.fn<() => void | Promise<void>>()};
    const keepActive = ref(true);
    const menuOpen = ref(true);
    const deps = {
        pdfViewerRef: ref(viewer),
        dragMode: ref(true),
        showSidebar: ref(false),
        sidebarTab: ref<'thumbnails' | 'annotations'>('thumbnails'),
        annotationKeepActive: keepActive,
        closeAnnotationContextMenu: () => {
            menuOpen.value = false;
        },
    };

    return {
        viewer,
        deps,
        keepActive,
        menuOpen,
        tools: useViewAnnotationTool(deps),
    };
}

describe('useViewAnnotationTool', () => {
    it.each([true, false])('exits note placement after creation with Keep active=%s', (setting) => {
        const {keepActive, tools} = createHarness();
        keepActive.value = setting;
        tools.handleAnnotationToolChange('note');
        tools.handleAnnotationToolAutoReset();
        expect(tools.annotationTool.value).toBe('select');
        expect(keepActive.value).toBe(setting);
    });
    it.each([true, false])('waits for text protection before changing the tool (accepted: %s)', async (accepted) => {
        const {viewer, deps, menuOpen, tools} = createHarness();
        const protection = Promise.withResolvers<undefined>();
        viewer.prepareAnnotationToolChange.mockReturnValue(protection.promise);
        tools.annotationTool.value = 'text';
        const changing = tools.handleAnnotationToolChange('rectangle');
        expect.soft(tools.annotationTool.value).toBe('text');
        expect.soft(deps.dragMode.value).toBe(true);
        expect.soft(menuOpen.value).toBe(true);
        if (accepted) {
            protection.resolve(undefined);
        } else {
            protection.reject(new Error('ENOSPC'));
        }
        expect(await changing).toBe(accepted);
        expect(tools.annotationTool.value).toBe(accepted ? 'rectangle' : 'text');
        expect(deps.dragMode.value).toBe(!accepted);
        expect(menuOpen.value).toBe(!accepted);
    });
});
