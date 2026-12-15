<template>
    <!-- Plain elements, not USkeleton, and one pulse on .inner rather than one
    per line: a fast scroll mounts a dozen pages per frame, and a component and
    an animation for each of their hundreds of lines made every such frame a
    long task. -->
    <div
        class="document-page-skeleton"
        :class="{ 'is-deferred': isDeferred, 'is-opening': opening }"
        :style="paddingStyle"
        aria-hidden="true"
    >
        <div class="inner flex flex-col">
            <div class="header flex flex-col">
                <div class="title-line"></div>
                <div class="subtitle-line"></div>
            </div>

            <div class="paragraph flex flex-col">
                <div class="line"></div>
                <div class="line"></div>
                <div class="line is-short"></div>
            </div>

            <div class="paragraph flex flex-col">
                <div class="line"></div>
                <div class="line"></div>
                <div class="line is-short"></div>
            </div>

            <div class="formula-block">
                <div class="formula"></div>
                <div class="formula-inline-row">
                    <div class="formula-inline"></div>
                    <div class="formula-inline"></div>
                </div>
            </div>

            <div
                v-for="i in repeatParagraphs"
                :key="`document-page-skeleton-paragraph-${i}`"
                class="paragraph flex flex-col"
            >
                <div class="line"></div>
                <div class="line"></div>
                <div class="line is-short"></div>
            </div>
        </div>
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
     * widen the deferred reveal delay so quick opens do not flash skeleton
     * lines for a single frame.
     */
    opening?: boolean;
}

// Mirrors the desktop ceiling of the `--skeleton-*` container-query rules below.
const ROOT_FONT_SIZE_PX = 16;
const REFERENCE_PAGE_HEIGHT_PX = 760;
const MIN_HEIGHT_SCALE = 0.38;
const MAX_REPEAT_PARAGRAPHS = 8;
const SKELETON_LAYOUT_REM = {
    innerGap: 1.15,
    headerGap: 0.4,
    headerMarginBottom: 0.55,
    titleHeight: 0.8,
    subtitleHeight: 0.52,
    paragraphGap: 0.45,
    lineTallHeight: 0.52,
    lineHeight: 0.48,
    lineShortHeight: 0.44,
    formulaMarginTop: 0.38,
    formulaHeight: 0.9,
    formulaInlineMarginTop: 0.36,
} as const;

const HEADER_HEIGHT_REM = SKELETON_LAYOUT_REM.titleHeight + SKELETON_LAYOUT_REM.headerGap + SKELETON_LAYOUT_REM.subtitleHeight;
const PARAGRAPH_HEIGHT_REM =
    SKELETON_LAYOUT_REM.lineTallHeight +
    SKELETON_LAYOUT_REM.paragraphGap +
    SKELETON_LAYOUT_REM.lineHeight +
    SKELETON_LAYOUT_REM.paragraphGap +
    SKELETON_LAYOUT_REM.lineShortHeight;
const FORMULA_BLOCK_HEIGHT_REM =
    SKELETON_LAYOUT_REM.formulaHeight + SKELETON_LAYOUT_REM.formulaInlineMarginTop + SKELETON_LAYOUT_REM.lineHeight;
const FIXED_RESERVED_HEIGHT_PX =
    (HEADER_HEIGHT_REM +
        SKELETON_LAYOUT_REM.headerMarginBottom +
        SKELETON_LAYOUT_REM.innerGap +
        PARAGRAPH_HEIGHT_REM +
        SKELETON_LAYOUT_REM.innerGap +
        PARAGRAPH_HEIGHT_REM +
        SKELETON_LAYOUT_REM.innerGap +
        SKELETON_LAYOUT_REM.formulaMarginTop +
        FORMULA_BLOCK_HEIGHT_REM) *
    ROOT_FONT_SIZE_PX;
const PARAGRAPH_STRIDE_PX = (SKELETON_LAYOUT_REM.innerGap + PARAGRAPH_HEIGHT_REM) * ROOT_FONT_SIZE_PX;

const { padding, contentHeight, deferred = false, opening = false } = defineProps<IProps>();

const isDeferred = ref(deferred);
watch(
    () => deferred,
    (value) => {
        if (!value) {
            isDeferred.value = false;
        }
    },
);

const paddingStyle = computed(() =>
    padding ? { padding: `${padding.top}px ${padding.right}px ${padding.bottom}px ${padding.left}px` } : undefined,
);

const repeatParagraphs = computed(() => {
    const height = contentHeight ?? 0;
    const scale = Math.max(MIN_HEIGHT_SCALE, height / REFERENCE_PAGE_HEIGHT_PX);
    const paddingY = (padding?.top ?? 0) + (padding?.bottom ?? 0);
    const availableHeight = Math.max(height - paddingY - FIXED_RESERVED_HEIGHT_PX * scale, 0);
    return Math.min(MAX_REPEAT_PARAGRAPHS, Math.max(0, Math.floor(availableHeight / (PARAGRAPH_STRIDE_PX * scale))));
});
</script>

<style scoped>
.document-page-skeleton {
    --document-page-skeleton-default-padding: clamp(0.625rem, 8.5cqh, 6.5rem) clamp(0.625rem, 8.5cqw, 6.5rem);
    --skeleton-gap: clamp(0.42rem, 2.8cqw, 3rem);
    --skeleton-header-margin: clamp(0.2rem, 1.4cqw, 1.5rem);
    --skeleton-title-height: clamp(0.28rem, 1.9cqw, 2.2rem);
    --skeleton-subtitle-height: clamp(0.2rem, 1.25cqw, 1.5rem);
    --skeleton-paragraph-gap: clamp(0.16rem, 1.1cqw, 1.25rem);
    --skeleton-line-tall-height: clamp(0.2rem, 1.25cqw, 1.5rem);
    --skeleton-line-height: clamp(0.18rem, 1.15cqw, 1.35rem);
    --skeleton-line-short-height: clamp(0.16rem, 1.05cqw, 1.25rem);
    --skeleton-formula-margin: clamp(0.14rem, 0.95cqw, 1.1rem);
    --skeleton-formula-height: clamp(0.32rem, 2.2cqw, 2.5rem);
    --skeleton-inline-gap: clamp(0.18rem, 1.3cqw, 1.5rem);
    --skeleton-inline-margin: clamp(0.14rem, 0.9cqw, 1.1rem);

    position: absolute;
    inset: 0;
    z-index: var(--app-z-document-page-skeleton);
    contain: strict;
    container-type: size;
    display: flex;
    box-sizing: border-box;
    align-items: flex-start;
    justify-content: center;
    padding: var(--document-page-skeleton-default-padding);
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

.inner {
    position: relative;
    gap: var(--skeleton-gap);
    width: 100%;
    max-width: 100%;
    height: 100%;
    padding: 0;
    box-sizing: border-box;
    mask-image: linear-gradient(to bottom, #000 0%, #000 88%, transparent 100%);
    animation: document-page-skeleton-pulse 1.4s ease-in-out infinite;
}

.inner > * {
    position: relative;
    z-index: var(--app-z-document-pending-image);
}

.header {
    gap: clamp(0.16rem, 1cqw, 0.4rem);
    margin-bottom: var(--skeleton-header-margin);
}

.title-line,
.subtitle-line,
.line,
.formula,
.formula-inline {
    border-radius: clamp(2px, 0.45cqw, 4px);
    background: color-mix(in oklab, var(--ui-text-muted) 11%, var(--app-document-page-bg) 89%);
}

.title-line {
    width: 54%;
    height: var(--skeleton-title-height);
    background: color-mix(in oklab, var(--ui-text-muted) 16%, var(--app-document-page-bg) 84%);
}

.subtitle-line {
    width: 36%;
    height: var(--skeleton-subtitle-height);
    opacity: 0.85;
}

.paragraph {
    gap: var(--skeleton-paragraph-gap);
}

.line {
    width: 100%;
    height: var(--skeleton-line-height);
}

.paragraph .line:nth-child(1) {
    height: var(--skeleton-line-tall-height);
}

.paragraph .line:nth-child(2) {
    height: var(--skeleton-line-height);
}

.paragraph .line:nth-child(3) {
    height: var(--skeleton-line-short-height);
}

.is-short {
    width: 78%;
}

.formula-block {
    margin-top: var(--skeleton-formula-margin);
}

.formula {
    width: 100%;
    height: var(--skeleton-formula-height);
}

.formula-inline-row {
    display: flex;
    gap: var(--skeleton-inline-gap);
    margin-top: var(--skeleton-inline-margin);
}

.formula-inline {
    flex: 1;
    height: var(--skeleton-line-height);
}

@keyframes document-page-skeleton-reveal {
    from {
        opacity: 0;
    }

    to {
        opacity: 1;
    }
}

@keyframes document-page-skeleton-pulse {
    0%,
    100% {
        opacity: 0.55;
    }

    50% {
        opacity: 1;
    }
}

html.app-low-graphics .inner {
    animation: none;
}

html.app-low-graphics .is-deferred {
    animation-timing-function: step-start;
}

@media (prefers-reduced-motion: reduce) {
    .inner {
        animation: none;
    }

    /* Keep the delay that spares a quick page the flash; drop the fade. */
    .is-deferred {
        animation-timing-function: step-start;
    }
}
</style>
