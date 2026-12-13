<template>
    <div class="raw-preview">
        <img
            v-if="pixelSwap.outgoingUrl"
            :key="pixelSwap.outgoingUrl"
            class="preview-pixel is-outgoing"
            :src="pixelSwap.outgoingUrl"
            alt=""
        />
        <img
            v-if="pixelSwap.currentUrl"
            :key="pixelSwap.currentUrl"
            class="preview-pixel"
            :class="{ 'is-entering': pixelSwap.entering }"
            :src="pixelSwap.currentUrl"
            :alt="alt"
            @transitionend="handleCurrentTransitionEnd"
            @transitioncancel="handleCurrentTransitionEnd"
        />
        <img
            v-if="pixelSwap.incomingUrl"
            :key="pixelSwap.incomingUrl"
            class="preview-pixel is-incoming"
            :src="pixelSwap.incomingUrl"
            alt=""
            @load="handleIncomingLoad"
        />
        <span
            v-for="(style, index) in cropOverlayStyles"
            :key="`lossless-crop-${String(index)}`"
            class="lossless-crop-overlay"
            :style="style"
            aria-hidden="true"
        />
    </div>
</template>

<script setup lang="ts">
import type { CSSProperties } from 'vue';
import type { IScanCleanupPreviewImageSwap } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewFrameOwner';

defineProps<{
    alt: string;
    cropOverlayStyles: CSSProperties[];
    pixelSwap: IScanCleanupPreviewImageSwap;
}>();
const emit = defineEmits<{
    complete: [url: string];
    load: [url: string];
}>();

function readImageEventUrl(event: Event): string {
    const target = event.currentTarget;
    return target instanceof HTMLImageElement ? (target.getAttribute('src') ?? '') : '';
}

function handleCurrentTransitionEnd(event: Event) {
    const url = readImageEventUrl(event);
    if (url) {
        emit('complete', url);
    }
}

function handleIncomingLoad(event: Event) {
    const url = readImageEventUrl(event);
    if (url) {
        emit('load', url);
    }
}
</script>
