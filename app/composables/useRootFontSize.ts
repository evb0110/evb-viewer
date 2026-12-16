import { useEventListener, useMutationObserver } from '@vueuse/core';
import { BASE_ROOT_FONT_SIZE_PX, readRootFontSizePx } from '@app/utils/rootFontSize';

/**
 * Reactive pixel size of one rem.
 *
 * `useUiScale` applies the scale by writing `--app-ui-scale` inline on the
 * document element, so watching that element's `style` attribute is the exact
 * signal for a preset change; `resize` covers browser and OS zoom. Everything
 * that has to line rem-sized layout up with pixel arithmetic reads this instead
 * of hardcoding 16.
 */
function readRootFontStyleSignature() {
    if (typeof document === 'undefined') {
        return null;
    }
    const { style } = document.documentElement;
    return `${style.getPropertyValue('--app-ui-scale')}\0${style.fontSize}`;
}

export const useRootFontSize = () => {
    const rootFontSizePx = ref(BASE_ROOT_FONT_SIZE_PX);
    const documentElement = computed(() => (typeof document === 'undefined' ? null : document.documentElement));
    let lastObservedStyleSignature = readRootFontStyleSignature();

    function measureRootFontSize() {
        lastObservedStyleSignature = readRootFontStyleSignature();
        rootFontSizePx.value = readRootFontSizePx();
    }

    function handleRootStyleMutation() {
        const nextStyleSignature = readRootFontStyleSignature();
        if (nextStyleSignature === lastObservedStyleSignature) {
            return;
        }
        lastObservedStyleSignature = nextStyleSignature;
        rootFontSizePx.value = readRootFontSizePx();
    }

    onMounted(measureRootFontSize);
    useMutationObserver(documentElement, handleRootStyleMutation, {
        attributeFilter: ['style'],
        attributes: true,
    });
    useEventListener('resize', measureRootFontSize);

    return { rootFontSizePx };
};
