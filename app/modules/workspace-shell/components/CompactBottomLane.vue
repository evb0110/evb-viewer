<template>
    <div
        ref="lane"
        class="compact-bottom-lane"
        :class="{ 'is-obscured': inertOverlay }"
        :inert="inertOverlay"
    >
        <div
            id="compact-bottom-chips-host"
            :hidden="keyboardOpen"
        />
        <div id="compact-bottom-modebar-host" />
    </div>
</template>

<script setup lang="ts">
import { defaultWindow, useEventListener, useResizeObserver } from '@vueuse/core';

const { inertOverlay } = defineProps<{ inertOverlay: boolean }>();
const { isCompactViewport } = useCompactViewport();
const lane = useTemplateRef<HTMLElement>('lane');
const keyboardOpen = ref(false);
const height = ref(0);
const viewport = defaultWindow?.visualViewport;
useEventListener(viewport, 'resize', () => {
    keyboardOpen.value = (defaultWindow?.innerHeight ?? 0) - (viewport?.height ?? 0) > 150;
});
useResizeObserver(lane, ([entry]) => {
    height.value = entry?.borderBoxSize?.[0]?.blockSize ?? lane.value?.offsetHeight ?? 0;
});
const style = defaultWindow?.document.documentElement.style;
const inset = '--app-bottom-lane-inset';
watch([isCompactViewport, () => inertOverlay, height], ([compact, obscured, blockSize]) => {
    if (compact && !obscured && blockSize > 0) {
        style?.setProperty(inset, `${Math.ceil(blockSize)}px`);
    } else {
        style?.removeProperty(inset);
    }
});
onScopeDispose(() => style?.removeProperty(inset));
</script>

<style scoped>
.compact-bottom-lane {
    display: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .compact-bottom-lane {
        position: absolute;
        z-index: var(--app-z-floating-chrome);
        left: env(safe-area-inset-left, 0);
        right: env(safe-area-inset-right, 0);
        inset-block-end: 0;
        display: flex;
        flex-direction: column;
        gap: 0;
        padding-block-end: env(safe-area-inset-bottom, 0);
        pointer-events: none;
    }
}

.compact-bottom-lane.is-obscured {
    visibility: hidden;
}

#compact-bottom-chips-host:not(:empty, [hidden]) {
    display: flex;
    justify-content: center;
    padding: var(--app-compact-bottom-lane-gutter);
}

#compact-bottom-chips-host > :deep(*),
#compact-bottom-modebar-host > :deep(*) {
    pointer-events: auto;
}
</style>
