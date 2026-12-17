<template>
    <div
        class="snip-live-region app-visually-hidden"
        role="status"
        aria-live="polite"
        aria-atomic="true"
    >
        {{ badgePosition ? copiedLabel : '' }}
    </div>
    <div
        v-if="shouldRender"
        ref="overlayRef"
        class="snip-overlay"
        :class="{ 'is-active': active, 'is-clean': keyboardController?.state.value === 'capturing' }"
        :role="active ? 'dialog' : undefined"
        :aria-modal="active ? 'true' : undefined"
        :aria-label="active ? hintLabel : undefined"
        :tabindex="active ? 0 : -1"
        @pointerdown="handlePointerDown"
        @pointermove="handlePointerMove"
        @pointerup="handlePointerUp"
        @pointercancel="cancelSelection"
        @contextmenu="handleContextMenu"
        @wheel="handleWheel"
        @keydown="handleKeyboardKey"
    >
        <div
            v-if="selectionRect"
            :ref="setCropTarget"
            class="snip-selection"
            :style="selectionStyle"
        />
        <div
            v-if="flashRect"
            class="snip-flash"
            :style="flashStyle"
        />
        <div
            v-if="badgePosition"
            ref="badgeRef"
            class="snip-badge"
            :style="badgeStyle"
        >
            {{ copiedLabel }}
        </div>
        <div
            v-if="active && keyboardController?.state.value !== 'selecting'"
            class="snip-controls"
            @pointerdown.stop
            @pointerup.stop
            @keydown.stop
        >
            <span role="status">{{ stageLabel }} {{ elapsed }}</span>
            <template v-if="keyboardController?.state.value === 'confirming'">
                <span v-if="!hasElectronAPI()">{{ t('toolbar.captureConsent') }}</span>
                <AppButton
                    data-capture-confirm
                    @click="keyboardController.confirmCapture()"
                    >{{ t('toolbar.captureConfirm') }}</AppButton
                >
            </template>
            <AppButton
                :disabled="keyboardController?.state.value === 'copying'"
                variant="outline"
                @click="cancelSelection"
                >{{ t('common.cancel') }}</AppButton
            >
        </div>
        <div
            v-if="active && !selectionRect"
            class="snip-hint"
            @pointerdown.stop
            @pointerup.stop
        >
            <span>{{ hintLabel }}</span>
            <AppButton
                type="button"
                variant="outline"
                color="neutral"
                size="xs"
                @click.stop="cancelSelection"
                >{{ t('common.cancel') }}</AppButton
            >
        </div>
    </div>
</template>

<script setup lang="ts">
import type { CSSProperties, ComponentPublicInstance } from 'vue';
import { useStageElapsedClock } from '@app/composables/useStageElapsedClock';
import { hasElectronAPI } from '@app/utils/platform';
import type { ILocalRect } from '@app/modules/document-viewer/public/regionGeometry';
import {
    usePdfRegionSelectionOverlay,
    type IRegionSelectionOverlayBaseProps,
    type IRegionSelectionOverlayEmits,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfRegionSelectionOverlay';
import { pdfRegionSnipKeyboardKey } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfRegionSnip';
import { usePdfSelectionOverlayFocus } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfSelectionOverlayFocus';
import { regionRectStyle } from '@app/modules/pdf-viewer/engine/regionRectStyle';
import { clampSnipBadgeCenterX } from '@app/modules/pdf-viewer/engine/pdf-region-capture/clampSnipBadgeCenterX';
import { useResizeObserver } from '@vueuse/core';

interface IProps {
    active: IRegionSelectionOverlayBaseProps['active'];
    selectionRect: IRegionSelectionOverlayBaseProps['selectionRect'];
    hintLabel: IRegionSelectionOverlayBaseProps['hintLabel'];
    flashRect: ILocalRect | null;
    badgePosition: {
        x: number;
        y: number;
    } | null;
    copiedLabel: string;
}

const { active, selectionRect, hintLabel, flashRect, badgePosition, copiedLabel } = defineProps<IProps>();
const emit = defineEmits<IRegionSelectionOverlayEmits>();
const overlayRef = shallowRef<HTMLElement | null>(null);
const keyboardController = inject(pdfRegionSnipKeyboardKey, null);
const { t } = useTypedI18n();
const stage = computed(() => keyboardController?.state.value ?? null);
const elapsed = useStageElapsedClock(stage, new Set(['preparing', 'permission', 'capturing', 'copying']));
const stageLabel = computed(() => {
    switch (stage.value) {
        case 'preparing':
            return t('toolbar.capturePreparing');
        case 'permission':
            return t('toolbar.capturePermission');
        case 'capturing':
            return t('toolbar.captureReading');
        case 'copying':
            return t('toolbar.captureCopying');
        case null:
        case 'idle':
        case 'selecting':
        case 'confirming':
        case 'success':
            return '';
    }
});
function setCropTarget(element: Element | ComponentPublicInstance | null) {
    keyboardController?.setCropTarget(element instanceof Element ? element : null);
}

const { handlePointerDown, handlePointerMove, handlePointerUp, handleContextMenu, handleWheel } = usePdfRegionSelectionOverlay(
    () => active,
    emit,
);

const shouldRender = computed(() => active || Boolean(flashRect) || Boolean(badgePosition));
const selectionStyle = computed(() => regionRectStyle(selectionRect));
const flashStyle = computed(() => regionRectStyle(flashRect));
const badgeRef = useTemplateRef<HTMLElement>('badgeRef');
// The badge's rendered width and the overlay's, read once both are laid out.
const badgeWidth = ref(0);
const overlayWidth = ref(0);

function measureBadge() {
    badgeWidth.value = badgeRef.value?.offsetWidth ?? 0;
    overlayWidth.value = overlayRef.value?.clientWidth ?? 0;
}

watch([badgeRef, () => badgePosition, () => copiedLabel], measureBadge, { flush: 'post' });
useResizeObserver([badgeRef, overlayRef], measureBadge);

const badgeStyle = computed<CSSProperties>(() => {
    if (!badgePosition) {
        return {};
    }
    const centerX = overlayWidth.value > 0 ? clampSnipBadgeCenterX(badgePosition.x, badgeWidth.value, overlayWidth.value) : badgePosition.x;
    return {
        left: `${centerX}px`,
        top: `${badgePosition.y}px`,
    };
});

function cancelSelection() {
    emit('cancel');
}

const { handleKeyboardKey } = usePdfSelectionOverlayFocus({
    isActive: () => active,
    overlayRef,
    keyboardController,
    onCancel: cancelSelection,
});
</script>

<style scoped>
.snip-overlay {
    --app-snip-cutout-fill: color-mix(in oklab, var(--app-bg) 62%, transparent);
    --app-snip-selection-border: color-mix(in oklab, var(--app-primary) 90%, var(--app-bg) 10%);
    --app-snip-selection-border-width: 1.5px;
    --app-snip-selection-radius: 2px;
    --app-snip-flash-fill: color-mix(in oklab, var(--app-bg) 60%, var(--app-primary) 40%);
    --app-snip-flash-glow: color-mix(in oklab, var(--app-primary) 36%, transparent);
    --app-snip-badge-bg: color-mix(in oklab, var(--app-bg) 78%, var(--app-primary) 22%);
    --app-snip-badge-border: color-mix(in oklab, var(--app-primary) 45%, var(--app-border) 55%);
    --app-snip-badge-padding: 0.35rem 0.6rem;
    --app-snip-badge-radius: 999px;
    --app-snip-badge-font-size: 0.74rem;
    --app-snip-hint-bg: color-mix(in oklab, var(--app-bg) 88%, var(--app-border) 12%);
    --app-snip-hint-fg: var(--app-text-muted);
    --app-snip-hint-border: var(--app-border);
    --app-snip-hint-padding: 0.33rem 0.55rem;
    --app-snip-hint-radius: 999px;
    --app-snip-hint-font-size: 0.7rem;
    --app-snip-hint-offset-top: 0.65rem;
}

html.dark .snip-overlay {
    --app-snip-cutout-fill: color-mix(in oklab, var(--app-bg) 55%, transparent);
    --app-snip-flash-fill: color-mix(in oklab, var(--app-bg-elevated) 45%, var(--app-primary) 55%);
    --app-snip-flash-glow: color-mix(in oklab, var(--app-primary) 44%, transparent);
    --app-snip-badge-bg: color-mix(in oklab, var(--app-bg-elevated) 74%, var(--app-primary) 26%);
    --app-snip-badge-border: color-mix(in oklab, var(--app-primary) 52%, var(--app-border) 48%);
    --app-snip-hint-bg: color-mix(in oklab, var(--app-bg-elevated) 86%, var(--app-border) 14%);
    --app-snip-hint-fg: var(--app-text);
    --app-snip-hint-border: color-mix(in oklab, var(--app-border) 80%, var(--app-text-muted) 20%);
}

.snip-overlay.is-clean .snip-selection {
    border-color: transparent;
    box-shadow: none;
}

.snip-overlay.is-clean .snip-hint,
.snip-overlay.is-clean .snip-controls {
    visibility: hidden;
}

.snip-controls,
.snip-hint {
    position: sticky;
    top: var(--app-snip-hint-offset-top);
    display: flex;
    align-items: center;
    justify-content: center;
    flex-wrap: wrap;
    gap: var(--app-space-3xl);
    width: fit-content;
    max-width: calc(100% - var(--app-space-12xl));
    margin-inline: auto;
    padding: var(--app-snip-hint-padding);
    background: var(--app-snip-hint-bg);
    color: var(--app-snip-hint-fg);
    border-radius: var(--app-snip-hint-radius);
    text-align: center;
}

.snip-controls {
    gap: var(--app-snip-hint-offset-top);
}

.snip-overlay {
    position: absolute;
    inset: 0;
    z-index: var(--app-z-pdf-selection-overlay);
    overflow: clip;
    pointer-events: none;
    user-select: none;
    outline: none;
}

.snip-overlay.is-active {
    pointer-events: auto;
    cursor: crosshair;
    touch-action: none;
}

.snip-overlay.is-clean {
    cursor: none;
}

.snip-selection,
.snip-flash {
    position: absolute;
    box-sizing: border-box;
    border-radius: var(--app-snip-selection-radius);
}

.snip-selection {
    border: var(--app-snip-selection-border-width) solid var(--app-snip-selection-border);
    box-shadow: 0 0 0 9999px var(--app-snip-cutout-fill);
}

.snip-flash {
    border: 2px solid var(--app-primary);
    background: var(--app-snip-flash-fill);
    box-shadow: 0 0 12px 2px var(--app-snip-flash-glow);
    animation: snip-flash 400ms ease-out forwards;
    pointer-events: none;
}

.snip-badge {
    /* Matches SNIP_BADGE_EDGE_MARGIN_PX, which clamps the badge's centre. */
    --app-snip-badge-edge-margin: 8px;

    position: absolute;
    transform: translateX(-50%);
    padding: var(--app-snip-badge-padding);
    border-radius: var(--app-snip-badge-radius);
    border: 1px solid var(--app-snip-badge-border);
    background: var(--app-snip-badge-bg);
    color: var(--app-text-highlighted);
    font-size: var(--app-snip-badge-font-size);
    line-height: 1;
    font-weight: 600;
    white-space: nowrap;

    /* A long translation in a narrow pane truncates instead of overflowing. */
    max-inline-size: calc(100% - var(--app-snip-badge-edge-margin) * 2);
    overflow: hidden;
    text-overflow: ellipsis;
    box-sizing: border-box;
    box-shadow: var(--app-shadow-popup);
    animation: snip-badge 200ms ease-out;
    pointer-events: none;
}

.snip-hint {
    border: 1px solid var(--app-snip-hint-border);
    font-size: var(--app-snip-hint-font-size);
    line-height: 1;
    animation: snip-hint-enter 180ms ease-out;
}

@media (prefers-reduced-motion: reduce) {
    .snip-flash {
        background: transparent;
        box-shadow: none;
    }

    .snip-flash,
    .snip-badge,
    .snip-hint {
        animation: none;
    }
}

@keyframes snip-flash {
    0% {
        opacity: 1;
    }

    35% {
        opacity: 0.7;
    }

    100% {
        opacity: 0;
        transform: scale(0.99);
    }
}

@keyframes snip-badge {
    from {
        opacity: 0;
        transform: translateX(-50%) translateY(4px) scale(0.95);
    }

    to {
        opacity: 1;
        transform: translateX(-50%) translateY(0) scale(1);
    }
}

@keyframes snip-hint-enter {
    from {
        opacity: 0;
        transform: translateY(-4px);
    }

    to {
        opacity: 1;
        transform: translateY(0);
    }
}

/* On a phone the mode bar below the page carries the hint and Cancel. */
html[data-shell-layout='compact'] .snip-hint {
    display: none;
}
</style>
