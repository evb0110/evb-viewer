<template>
    <div
        class="app-progress-bar"
        :class="`app-progress-bar--${variant}`"
        data-slot="root"
    >
        <div
            role="progressbar"
            :aria-valuemin="0"
            :aria-valuemax="100"
            :aria-valuenow="normalizedValue ?? undefined"
            :aria-label="valueLabel"
            :data-state="progressState"
            :data-value="normalizedValue ?? undefined"
            data-max="100"
            class="app-progress-bar__track"
            data-slot="base"
        >
            <div
                class="app-progress-bar__indicator"
                :data-state="progressState"
                :data-value="normalizedValue ?? undefined"
                data-max="100"
                :style="indicatorStyle"
                data-slot="indicator"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import { clamp } from 'es-toolkit/math';

/**
 * `inline` sits inside a card, dialog or panel. `edge` runs along the top
 * edge of a surface as a hairline, under chrome that already has a border.
 */
type TAppProgressBarVariant = 'inline' | 'edge';

const { value = null, variant = 'inline' } = defineProps<{
    value?: number | null;
    variant?: TAppProgressBarVariant;
}>();

const normalizedValue = computed(() => {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        return null;
    }
    return clamp(Math.round(value), 0, 100);
});

const progressState = computed<'indeterminate' | 'complete' | 'loading'>(() => {
    if (normalizedValue.value === null) {
        return 'indeterminate';
    }
    return normalizedValue.value === 100 ? 'complete' : 'loading';
});

const valueLabel = computed(() => (normalizedValue.value === null ? undefined : `${normalizedValue.value}%`));

// A determinate bar slides its full-width indicator in from the start edge.
const indicatorStyle = computed(() =>
    normalizedValue.value === null ? undefined : { transform: `translateX(-${100 - normalizedValue.value}%)` },
);
</script>

<style scoped>
.app-progress-bar {
    --app-progress-edge-track: color-mix(in oklab, var(--app-primary) 10%, transparent);
}

html.dark .app-progress-bar {
    --app-progress-edge-track: color-mix(in oklab, var(--app-primary) 14%, transparent);
}

.app-progress-bar__track {
    position: relative;
    overflow: hidden;
    height: var(--app-range-track-height);
    border-radius: var(--app-radius-full);
    transform: translateZ(0);
}

.app-progress-bar--edge .app-progress-bar__track {
    height: var(--app-drop-indicator-height);
}

.app-progress-bar__indicator {
    width: 100%;
    height: 100%;
    border-radius: var(--app-radius-full);
    transition: transform var(--app-duration-overlay) var(--app-ease-out);
}

@media (prefers-reduced-motion: no-preference) {
    .app-progress-bar__indicator[data-state='indeterminate'] {
        animation: app-progress-carousel 2s linear infinite;
    }

    .app-progress-bar__indicator[data-state='indeterminate']:dir(rtl) {
        animation-name: app-progress-carousel-rtl;
    }
}

@keyframes app-progress-carousel {
    from {
        width: 50%;
        transform: translateX(-100%);
    }

    to {
        width: 50%;
        transform: translateX(200%);
    }
}

@keyframes app-progress-carousel-rtl {
    from {
        width: 50%;
        transform: translateX(100%);
    }

    to {
        width: 50%;
        transform: translateX(-200%);
    }
}

.app-progress-bar .app-progress-bar__track {
    background: var(--app-progress-track);
}

.app-progress-bar .app-progress-bar__indicator {
    background: var(--app-progress-indicator);
}

.app-progress-bar--edge .app-progress-bar__track {
    border-radius: 0;
    background: var(--app-progress-edge-track);
}

.app-progress-bar--edge .app-progress-bar__indicator {
    border-radius: 0;
}

.app-progress-bar--edge .app-progress-bar__indicator[data-state='indeterminate'] {
    background: var(--app-progress-edge-sweep);
}

@media (prefers-reduced-motion: reduce) {
    .app-progress-bar .app-progress-bar__indicator {
        transition: none;
    }

    .app-progress-bar .app-progress-bar__indicator[data-state='indeterminate'] {
        background: var(--app-progress-indicator);
        animation: none;
        opacity: var(--app-opacity-muted);
    }
}

@media (forced-colors: active) {
    .app-progress-bar .app-progress-bar__track {
        border: var(--app-hairline-height) solid CanvasText;
        background: Canvas;
        forced-color-adjust: none;
    }

    .app-progress-bar--edge .app-progress-bar__track {
        border: 0;
        background: linear-gradient(to bottom, Canvas 50%, CanvasText 50%);
    }

    .app-progress-bar .app-progress-bar__indicator,
    .app-progress-bar--edge .app-progress-bar__indicator[data-state='indeterminate'] {
        background: Highlight;
        forced-color-adjust: none;
    }
}

@media (forced-colors: active) and (prefers-reduced-motion: reduce) {
    .app-progress-bar .app-progress-bar__indicator[data-state='indeterminate'] {
        background: repeating-linear-gradient(
            90deg,
            Highlight 0 var(--app-space-3xl),
            transparent var(--app-space-3xl) calc(var(--app-space-3xl) + var(--app-space-sm))
        );
        opacity: 1;
    }
}
</style>
