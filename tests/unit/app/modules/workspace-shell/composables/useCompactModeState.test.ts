import { effectScope, nextTick, ref } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import type { TAnnotationTool } from '@app/types/annotations';
import { useCompactModeState } from '@app/modules/workspace-shell/composables/useCompactModeState';

it('selects the highest-priority surface and cancels conflicting creation modes', async () => {
    const scope = effectScope();
    onTestFinished(() => scope.stop());
    const cleanup = ref(false);
    const crop = ref(false);
    const capture = ref(false);
    const review = ref(false);
    const tool = ref<TAnnotationTool>('none');
    const locked = ref(false);
    const closeDrawers = vi.fn();
    const mode = scope.run(() =>
        useCompactModeState({
            isCleanup: () => cleanup.value,
            isCrop: () => crop.value,
            isCapture: () => capture.value,
            isReview: () => review.value,
            annotationTool: () => tool.value,
            isSearch: () => true,
            isLocked: () => locked.value,
            isCompact: () => true,
            exitCleanup: () => {
                cleanup.value = false;
            },
            cancelCrop: () => {
                crop.value = false;
            },
            cancelCapture: () => {
                capture.value = false;
            },
            exitReview: () => {
                review.value = false;
            },
            changeTool: async (next) => {
                tool.value = next;
                return true;
            },
            exitSearch: vi.fn(),
            closeDrawers,
        }),
    )!;

    expect(mode.activeMode.value).toBe('search');
    review.value = true;
    crop.value = true;
    cleanup.value = true;
    expect(mode.activeMode.value).toBe('scan-cleanup');
    await mode.exitCurrentMode();
    expect(mode.activeMode.value).toBe('crop');
    await mode.pickTool('highlight');
    expect(crop.value).toBe(false);
    expect(review.value).toBe(false);
    expect(tool.value).toBe('highlight');
    expect(mode.activeMode.value).toBe('annotation');
    review.value = true;
    expect(mode.activeMode.value).toBe('text-review');
    await mode.exitCurrentMode();
    expect(mode.activeMode.value).toBe('annotation');
    expect(await mode.prepareSelection('capture')).toBe(true);
    expect(tool.value).toBe('none');
    capture.value = true;
    locked.value = true;
    await nextTick();
    expect(capture.value).toBe(false);
    expect(closeDrawers).toHaveBeenCalled();
});
