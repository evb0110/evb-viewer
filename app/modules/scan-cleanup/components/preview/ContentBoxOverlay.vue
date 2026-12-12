<template>
    <div
        v-for="output in outputs"
        :key="`content-${output.metadata.half}`"
        class="content-overlay"
        :class="{ 'is-pass-through': passThrough }"
        :style="output.style"
        tabindex="0"
        role="group"
        :aria-label="groupLabels[output.metadata.half]"
        @dblclick.stop="emit('reset', output.metadata.half)"
    >
        <!-- Pointer down, hover move and up bubble to the tooltip trigger:
             hovering opens the hint, pointer down cancels a pending hover open,
             and pointer up reaches its cleanup. Moves with a button held stop
             here so a drag never opens the hint. The preview pan ignores buttons. -->
        <AppTooltip
            v-for="handle in handles"
            :key="handle"
            :text="handleLabels[output.metadata.half]?.[handle] ?? ''"
            usefulness="always"
        >
            <button
                type="button"
                class="content-handle"
                :class="`is-${handle}`"
                :aria-label="handleLabels[output.metadata.half]?.[handle]"
                @pointerdown="emit('start', $event, output, handle)"
                @pointermove="handlePointerMove($event)"
                @pointerup="emit('finish', $event)"
                @pointercancel.stop="emit('abort', $event)"
                @lostpointercapture.stop="emit('lost-pointer-capture', $event)"
                @keydown.esc.stop.prevent="emit('cancel')"
                @keydown="emit('nudge', $event, output, handle)"
            />
        </AppTooltip>
    </div>
</template>

<script setup lang="ts">
import type { TScanCleanupOutputHalf } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {
    IScanCleanupContentOverlayOutput,
    TScanCleanupContentHandle,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreviewPresentation';

defineProps<{
    groupLabels: Partial<Record<TScanCleanupOutputHalf, string>>;
    handleLabels: Partial<Record<TScanCleanupOutputHalf, Partial<Record<TScanCleanupContentHandle, string>>>>;
    handles: readonly TScanCleanupContentHandle[];
    /** The interior hands pointer input to the placement drag beneath it. */
    passThrough: boolean;
    outputs: IScanCleanupContentOverlayOutput[];
}>();
const emit = defineEmits<{
    abort: [event: PointerEvent];
    cancel: [];
    finish: [event: PointerEvent];
    'lost-pointer-capture': [event: PointerEvent];
    move: [event: PointerEvent];
    nudge: [event: KeyboardEvent, output: IScanCleanupContentOverlayOutput, handle: TScanCleanupContentHandle];
    reset: [half: TScanCleanupOutputHalf];
    start: [event: PointerEvent, output: IScanCleanupContentOverlayOutput, handle: TScanCleanupContentHandle];
}>();

function handlePointerMove(event: PointerEvent) {
    if (event.buttons !== 0) {
        event.stopPropagation();
    }
    emit('move', event);
}
</script>
