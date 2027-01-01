import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { effectScope, nextTick, ref } from 'vue';
import { useViewAnnotationTool } from '@app/modules/workspace-shell/composables/useViewAnnotationTool';

function createHarness() {
    const viewer = {
        prepareAnnotationToolChange: vi.fn<() => void | Promise<void>>(),
        cancelCropSelection: vi.fn(),
        cancelRegionCapture: vi.fn(),
    };
    const keepActive = ref(true);
    const isMutationLocked = ref(false);
    const menuOpen = ref(true);
    const deps = {
        pdfViewerRef: ref(viewer),
        dragMode: ref(true),
        showSidebar: ref(false),
        sidebarTab: ref<'thumbnails' | 'annotations'>('thumbnails'),
        annotationKeepActive: keepActive,
        isMutationLocked,
        closeAnnotationContextMenu: () => {
            menuOpen.value = false;
        },
    };

    const scope = effectScope();
    const tools = scope.run(() => useViewAnnotationTool(deps))!;
    onTestFinished(() => scope.stop());

    return {
        viewer,
        deps,
        keepActive,
        isMutationLocked,
        menuOpen,
        tools,
    };
}

describe('useViewAnnotationTool', () => {
    it.each([true, false])('exits note placement after creation with Keep active=%s', (setting) => {
        const { keepActive, tools } = createHarness();
        keepActive.value = setting;
        tools.handleAnnotationToolChange('note');
        tools.handleAnnotationToolAutoReset();
        expect(tools.annotationTool.value).toBe('select');
        expect(keepActive.value).toBe(setting);
    });
    it('keeps every tool, the note tool included, in pen tablet mode', () => {
        const { deps, tools } = createHarness();
        const scope = effectScope();
        const penTools = scope.run(() =>
            useViewAnnotationTool({ ...deps, annotationKeepActive: ref(false), keepEveryToolActive: ref(true) }),
        )!;
        onTestFinished(() => scope.stop());
        for (const tool of ['note', 'draw', 'text'] as const) {
            penTools.handleAnnotationToolChange(tool);
            penTools.handleAnnotationToolAutoReset();
            expect(penTools.annotationTool.value).toBe(tool);
        }
        expect(tools.annotationTool.value).toBe('none');
    });
    it.each([true, false])('waits for text protection before changing the tool (accepted: %s)', async (accepted) => {
        const { viewer, deps, menuOpen, tools } = createHarness();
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

    it('clears an active authoring tool immediately when the document becomes mutation-locked', async () => {
        const { isMutationLocked, menuOpen, tools, viewer } = createHarness();
        expect(tools.handleAnnotationToolChange('rectangle')).toBe(true);
        expect(tools.annotationTool.value).toBe('rectangle');
        menuOpen.value = true;
        viewer.prepareAnnotationToolChange.mockClear();

        isMutationLocked.value = true;
        await nextTick();

        expect(tools.annotationTool.value).toBe('none');
        expect(menuOpen.value).toBe(false);
        expect(viewer.prepareAnnotationToolChange).not.toHaveBeenCalled();
    });

    it('allows canceling or clearing to none while mutation-locked, but rejects activating authoring tools', () => {
        const { isMutationLocked, tools } = createHarness();
        isMutationLocked.value = true;

        expect(tools.handleAnnotationToolChange('highlight')).toBe(false);
        expect(tools.handleAnnotationToolChange('select')).toBe(false);
        expect(tools.annotationTool.value).toBe('none');

        tools.annotationTool.value = 'text';
        expect(tools.handleAnnotationToolCancel()).toBe(true);
        expect(tools.annotationTool.value).toBe('none');

        tools.annotationTool.value = 'rectangle';
        expect(tools.handleAnnotationToolChange('none')).toBe(true);
        expect(tools.annotationTool.value).toBe('none');
    });

    it('cancels active crop and region capture when activating an authoring tool', () => {
        const { tools, viewer } = createHarness();

        expect(tools.handleAnnotationToolChange('select')).toBe(true);
        expect(tools.handleAnnotationToolChange('none')).toBe(true);
        expect(viewer.cancelCropSelection).not.toHaveBeenCalled();
        expect(viewer.cancelRegionCapture).not.toHaveBeenCalled();

        expect(tools.handleAnnotationToolChange('draw')).toBe(true);
        expect(viewer.cancelCropSelection).toHaveBeenCalledOnce();
        expect(viewer.cancelRegionCapture).toHaveBeenCalledOnce();
    });
});
