<template>
    <main
        ref="workspaceMainRef"
        class="workspace-main"
    >
        <!-- Phone widths only: the open sidebar covers the page, and a tap
        beside it closes it. -->
        <div
            v-if="showSidebar"
            class="sidebar-scrim"
            aria-hidden="true"
            @click="emit('dismiss')"
        />
        <div
            ref="sidebarWrapperRef"
            class="sidebar-wrapper"
            :class="{
                'is-closed': !showSidebar,
                'is-resizing': isResizingSidebar,
                'is-sliding': isSliding,
            }"
            :style="sidebarPresentationStyle"
            :aria-hidden="showSidebar ? undefined : 'true'"
            :inert="showSidebar ? undefined : true"
            @transitionend="handleWrapperTransitionEnd"
        >
            <div
                class="sidebar-wrapper__content"
                :style="sidebarContentStyle"
            >
                <slot name="sidebar" />
            </div>
            <div
                v-show="showSidebar || isSliding"
                class="sidebar-resizer"
                :class="{'is-active': isResizingSidebar}"
                role="separator"
                tabindex="0"
                aria-orientation="vertical"
                :aria-label="resizeAriaLabel"
                :aria-valuemin="SIDEBAR.MIN_WIDTH"
                :aria-valuemax="Math.round(sidebarMaxWidth)"
                :aria-valuenow="Math.round(sidebarContentWidth)"
                @pointerdown.prevent="handleResizeStart"
                @keydown="handleResizeKeyDown"
            />
        </div>
        <div class="workspace-main__viewer">
            <slot />
        </div>
    </main>
</template>

<script setup lang="ts">
import type {CSSProperties} from 'vue';
import {useResizeObserver, useTimeoutFn} from '@vueuse/core';
import {SIDEBAR_SLIDE_END_FALLBACK_MARGIN_MS} from '@app/constants/timeouts';
import {BrowserLogger} from '@app/utils/browserLogger';
import {SIDEBAR} from '@app/constants/pdfLayout';

const {
    isResizingSidebar,
    showSidebar,
    sidebarContentWidth,
    sidebarMaxWidth,
    sidebarWrapperStyle = undefined,
} = defineProps<{
    showSidebar: boolean;
    sidebarContentWidth: number;
    sidebarMaxWidth: number;
    sidebarWrapperStyle?: CSSProperties | null;
    isResizingSidebar: boolean;
    resizeAriaLabel: string;
}>();

const emit = defineEmits<{
    'resize-start': [event: PointerEvent];
    'resize-by': [delta: number];
    'container-resize': [width: number];
    'slide-start': [];
    'slide-end': [];
    dismiss: [];
}>();
const workspaceMainRef = useTemplateRef<HTMLElement>('workspaceMainRef');
const sidebarWrapperRef = useTemplateRef<HTMLElement>('sidebarWrapperRef');
const sidebarPresentationStyle = computed<CSSProperties>(() => {
    const {width, ...rest} = sidebarWrapperStyle ?? {};
    return showSidebar
        ? {
              ...rest,
              ...(width !== undefined ? {width} : {}),
          }
        : rest;
});
/**
 * The wrapper animates its width and clips the panel, so the panel is revealed
 * and covered like a curtain. The panel itself takes its open width at once and
 * only collapses after the closing slide, so the tab bar and thumbnail rail lay
 * out once per toggle instead of on every frame, and a closed panel cannot
 * measure as visible.
 */
const sidebarContentStyle = computed<CSSProperties>(() => (showSidebar ? {width: `${String(sidebarContentWidth)}px`} : {}));

/**
 * A transition that never fires `transitionend` (a hidden host, a display
 * change) must still release the viewer, so the slide also ends on a timer
 * derived from the same CSS. The margin keeps the timer from winning against a
 * late `transitionend`; settling the viewer early would fix its fit scale to a
 * width the sidebar had not finished leaving.
 */
// The sash is the visible edge of the curtain. It stays through the closing
// slide so the panel is covered behind a border rather than cut off raw.
const isSliding = ref(false);
let slideEndFallbackDelayMs = SIDEBAR_SLIDE_END_FALLBACK_MARGIN_MS;
const {start: startSlideEndFallback, stop: stopSlideEndFallback} = useTimeoutFn(finishSlide, () => slideEndFallbackDelayMs, {
    immediate: false,
});

function parseCssTimeMs(value: string) {
    const trimmed = value.trim();
    if (trimmed.endsWith('ms')) {
        return Number.parseFloat(trimmed);
    }
    if (trimmed.endsWith('s')) {
        return Number.parseFloat(trimmed) * 1000;
    }
    return 0;
}

function resolveWidthTransitionMs(style: CSSStyleDeclaration) {
    const properties = style.transitionProperty.split(',').map((property) => property.trim());
    const durations = style.transitionDuration.split(',').map(parseCssTimeMs);
    const delays = style.transitionDelay.split(',').map(parseCssTimeMs);
    // Shorter transition value lists repeat cyclically over the property list.
    return properties.reduce((longest, property, index) => {
        if (property !== 'width' && property !== 'all') {
            return longest;
        }
        const duration = durations[index % durations.length] ?? 0;
        const delay = delays[index % delays.length] ?? 0;
        return Math.max(longest, duration + delay);
    }, 0);
}

function finishSlide() {
    if (!isSliding.value) {
        return;
    }
    stopSlideEndFallback();
    isSliding.value = false;
    emit('slide-end');
}

function handleWrapperTransitionEnd(event: TransitionEvent) {
    if (event.target === sidebarWrapperRef.value && event.propertyName === 'width') {
        finishSlide();
    }
}

// Runs before this component re-renders, so the viewer learns it is resizing
// before the first animated frame reaches its ResizeObserver. Applying
// `is-sliding` before reading computed style ensures only open/close toggles
// animate width while respecting reduced motion and pointer drags.
watch(
    () => showSidebar,
    () => {
        const wrapper = sidebarWrapperRef.value;
        const hadSlidingClass = wrapper?.classList.contains('is-sliding') ?? false;
        if (wrapper && !hadSlidingClass) {
            wrapper.classList.add('is-sliding');
        }
        const slideMs = wrapper ? resolveWidthTransitionMs(window.getComputedStyle(wrapper)) : 0;
        if (slideMs <= 0) {
            if (wrapper && !hadSlidingClass) {
                wrapper.classList.remove('is-sliding');
            }
            finishSlide();
            return;
        }
        if (!isSliding.value) {
            isSliding.value = true;
            emit('slide-start');
        }
        slideEndFallbackDelayMs = slideMs + SIDEBAR_SLIDE_END_FALLBACK_MARGIN_MS;
        startSlideEndFallback();
    },
);

onBeforeUnmount(finishSlide);

useResizeObserver(workspaceMainRef, (entries) => {
    const width = entries[0]?.contentRect.width;
    if (width !== undefined && width > 0) {
        emit('container-resize', width);
    }
});

function handleResizeStart(event: PointerEvent) {
    emit('resize-start', event);
}

// Arrows step the width as a drag would; Home and End reach its bounds.
const RESIZE_KEY_DELTAS: Readonly<Record<string, number>> = {
    ArrowLeft: -SIDEBAR.KEYBOARD_STEP,
    ArrowRight: SIDEBAR.KEYBOARD_STEP,
    Home: Number.NEGATIVE_INFINITY,
    End: Number.POSITIVE_INFINITY,
};
function handleResizeKeyDown(event: KeyboardEvent) {
    const delta = RESIZE_KEY_DELTAS[event.key];
    if (delta === undefined || event.altKey || event.ctrlKey || event.metaKey) {
        return;
    }
    event.preventDefault();
    emit('resize-by', delta);
}

watch(
    () => [showSidebar, sidebarWrapperStyle?.width, isResizingSidebar] as const,
    ([nextShowSidebar, nextWidth, nextResizing], previousState) => {
        const [prevShowSidebar, prevWidth, prevResizing] = previousState ?? [nextShowSidebar, nextWidth, nextResizing];
        if (nextShowSidebar === prevShowSidebar && nextWidth === prevWidth && nextResizing === prevResizing) {
            return;
        }
        BrowserLogger.diagnostic('pdf-nav', `[sidebar-host] show=${nextShowSidebar} width=${String(nextWidth)} resizing=${nextResizing}`, {
            showSidebar: {
                previous: prevShowSidebar,
                next: nextShowSidebar,
            },
            sidebarWidth: {
                previous: prevWidth ?? null,
                next: nextWidth ?? null,
            },
            isResizingSidebar: {
                previous: prevResizing,
                next: nextResizing,
            },
        });
    },
    {immediate: true},
);
</script>

<style scoped>
.workspace-main {
    flex: 1;
    overflow: hidden;
    display: flex;
    position: relative;
    min-width: 0;
    min-height: 0;
}

.workspace-main__viewer {
    flex: 1;
    overflow: hidden;
    min-width: 0;
    min-height: 0;
}

.sidebar-wrapper {
    position: relative;
    display: flex;
    height: 100%;
    min-width: 0;
    max-width: 100%;
    flex-shrink: 0;
    overflow: hidden;
    background: var(--app-sidebar-bg);
}

.sidebar-wrapper.is-sliding {
    transition: width var(--app-transition-reorder);
}

.sidebar-wrapper__content {
    display: flex;
    height: 100%;
    flex: 0 0 auto;
    overflow: hidden;
    transition: width 0s;
}

.sidebar-wrapper.is-closed {
    width: 0;
    pointer-events: none;
}

.sidebar-wrapper.is-closed .sidebar-wrapper__content {
    width: 0;
}

.sidebar-wrapper.is-closed.is-sliding .sidebar-wrapper__content {
    transition: width 0s var(--app-transition-reorder-duration);
}

.sidebar-wrapper.is-resizing,
.sidebar-wrapper.is-resizing .sidebar-wrapper__content {
    transition: none;
}

.sidebar-resizer {
    /* Pinned to the wrapper's clip edge so it travels with the curtain instead
       of being clipped away with the panel while the wrapper is narrower. */
    position: absolute;
    inset-block: 0;
    inset-inline-end: 0;
    width: var(--app-editor-sash-width);
    cursor: col-resize;
    user-select: none;
    touch-action: none;
    background: var(--app-editor-sash-bg);
    transition: background-color var(--app-transition-quick);
}

.sidebar-resizer:hover,
.sidebar-resizer.is-active {
    background: var(--app-editor-sash-bg-hover);
}

.sidebar-scrim {
    display: none;
}

/* Below 548 px the sidebar at its minimum (220 px plus the 8 px sash) cannot
   sit beside the page's 320 px minimum viewer width (SIDEBAR in
   app/constants/pdfLayout.ts): on a phone the page would refit to a sliver.
   There the sidebar opens over the page instead, so the page keeps its size
   and position. */
@media (width < 548px) {
    .sidebar-wrapper {
        position: absolute;
        inset-block: 0;
        inset-inline-start: 0;
        z-index: var(--app-z-workspace-overlay);
        box-shadow: var(--shadow-popup);
    }

    .sidebar-wrapper.is-closed {
        box-shadow: none;
    }

    /* Viewer layers such as the crop and snip overlays stack above the
       workspace overlay level; keep all of them below the open sidebar. */
    .workspace-main__viewer {
        isolation: isolate;
    }

    .sidebar-scrim {
        position: absolute;
        inset: 0;
        z-index: var(--app-z-workspace-overlay);
        display: block;
        background: var(--app-sidebar-scrim-bg);
    }
}

@media (prefers-reduced-motion: reduce) {
    .sidebar-wrapper.is-sliding,
    .sidebar-wrapper.is-closed.is-sliding .sidebar-wrapper__content {
        transition: none;
    }
}
</style>
