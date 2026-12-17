<template>
    <!-- Single lightweight placeholder surface with one compositor-only shimmer
    sweep so fast scrolling mounts pages without layout/style churn or fake
    text bars clashing with scanned pages and illustrations. -->
    <div
        class="document-page-skeleton"
        :class="{ 'is-deferred': isDeferred, 'is-opening': opening }"
        aria-hidden="true"
    >
        <div class="document-page-skeleton__shimmer"></div>
    </div>
</template>

<script setup lang="ts">
interface IPadding {
    top: number;
    right: number;
    bottom: number;
    left: number;
}

interface IProps {
    padding?: IPadding | undefined;
    contentHeight: number | null;
    /**
     * Stay transparent for a moment after mounting, so a page that paints
     * quickly never flashes the placeholder. Only the mount can start the
     * delay and turning it off ends it for good: a skeleton on screen must
     * never vanish and fade back in, and one that a second navigation
     * claims must show at once.
     */
    deferred?: boolean;
    /**
     * Initial document opens take slightly longer than in-reader page jumps;
     * widen the deferred reveal delay so quick opens do not flash a placeholder
     * for a single frame.
     */
    opening?: boolean;
}

const { deferred = false, opening = false } = defineProps<IProps>();

const isDeferred = ref(deferred);
watch(
    () => deferred,
    (value) => {
        if (!value) {
            isDeferred.value = false;
        }
    },
);
</script>

<style scoped>
.document-page-skeleton {
    --app-document-page-skeleton-reveal-delay: 0.2s;
    --app-document-page-skeleton-reveal-duration: 0.15s;
}

.document-page-skeleton {
    position: absolute;
    inset: 0;
    z-index: var(--app-z-document-page-skeleton);
    contain: strict;
    overflow: hidden;
    pointer-events: none;
    background: inherit;
    border-radius: inherit;
}

.is-deferred {
    animation: document-page-skeleton-reveal var(--app-document-page-skeleton-reveal-duration) ease-out
        var(--app-document-page-skeleton-reveal-delay) both;
}

.is-deferred.is-opening {
    animation-delay: 0.35s;
}

.document-page-skeleton__shimmer {
    position: absolute;
    inset: 0;
    background: linear-gradient(105deg, transparent 25%, color-mix(in oklab, var(--app-text-muted) 6%, transparent) 50%, transparent 75%);
    transform: translateX(-100%);
    will-change: transform;
    animation: document-page-skeleton-shimmer 1.8s ease-in-out infinite;
}

@keyframes document-page-skeleton-reveal {
    from {
        opacity: 0;
    }

    to {
        opacity: 1;
    }
}

@keyframes document-page-skeleton-shimmer {
    0% {
        transform: translateX(-100%);
    }

    100% {
        transform: translateX(100%);
    }
}

/* Without the sweep, a static tint keeps a loading page distinct from a blank one. */
html.app-low-graphics .document-page-skeleton__shimmer {
    animation: none;
    transform: none;
    background: color-mix(in oklab, var(--app-text-muted) 6%, transparent);
}

html.app-low-graphics .is-deferred {
    animation-timing-function: step-start;
}

@media (prefers-reduced-motion: reduce) {
    .document-page-skeleton__shimmer {
        animation: none;
        transform: none;
        background: color-mix(in oklab, var(--app-text-muted) 6%, transparent);
    }

    /* Keep the delay that spares a quick page the flash; drop the fade. */
    .is-deferred {
        animation-timing-function: step-start;
    }
}
</style>
