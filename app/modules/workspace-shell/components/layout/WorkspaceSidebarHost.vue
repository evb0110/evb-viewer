<template>
    <main
        ref="workspaceMainRef"
        class="workspace-main"
        :class="{ 'is-overlay': isOverlay }"
    >
        <div
            v-if="showSidebar && isOverlay"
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
            :role="isOverlayDialogActive ? 'dialog' : undefined"
            :aria-modal="isOverlayDialogActive ? 'true' : undefined"
            :aria-label="isOverlayDialogActive ? t('sidebar.panelLabel') : undefined"
            :aria-hidden="showSidebar ? undefined : 'true'"
            :inert="showSidebar ? undefined : true"
            tabindex="-1"
            @keydown="handleOverlayKeydown"
            @transitionend="handleWrapperTransitionEnd"
        >
            <div
                class="sidebar-wrapper__content"
                :style="sidebarContentStyle"
            >
                <!-- Over the page the panel is a full-screen page of its own: Close leads
                     its title, as on every other phone page. -->
                <div
                    v-if="isOverlay"
                    class="sidebar-overlay-header"
                >
                    <UButton
                        class="sidebar-close"
                        type="button"
                        icon="i-ph-x"
                        variant="ghost"
                        color="neutral"
                        square
                        :ui="{ leadingIcon: 'compact-topbar-icon' }"
                        :aria-label="t('common.close')"
                        :title="t('common.close')"
                        @click="emit('dismiss')"
                    />
                    <span
                        class="sidebar-overlay-title"
                        aria-hidden="true"
                        >{{ t('mobile.pagesAndBookmarks') }}</span
                    >
                </div>
                <slot name="sidebar" />
            </div>
            <AppResizeSash
                v-if="!isOverlay"
                v-show="showSidebar || isSliding"
                class="sidebar-resizer"
                edge="end"
                :active="isResizingSidebar"
                :label="resizeAriaLabel"
                :value-min="SIDEBAR.MIN_WIDTH"
                :value-max="sidebarMaxWidth"
                :value-now="sidebarContentWidth"
                @resize-start="emit('resize-start', $event)"
                @resize-by="emit('resize-by', $event)"
            />
        </div>
        <div
            class="workspace-main__viewer"
            :inert="isOverlayDialogActive ? true : undefined"
        >
            <slot />
        </div>
    </main>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import type { CSSProperties } from 'vue';
import { useResizeObserver, useTimeoutFn } from '@vueuse/core';
import { useOverlaySidebarDialog } from '@app/modules/workspace-shell/composables/useOverlaySidebarDialog';
import { SIDEBAR_SLIDE_END_FALLBACK_MARGIN_MS } from '@app/constants/timeouts';
import { BrowserLogger } from '@app/utils/browserLogger';
import { SIDEBAR } from '@app/constants/pdfLayout';
import AppResizeSash from '@app/components/AppResizeSash.vue';

const { t } = useTypedI18n();
const {
    isActive = true,
    isOverlay,
    isResizingSidebar,
    showSidebar,
    sidebarContentWidth,
    sidebarMaxWidth,
    sidebarWrapperStyle = undefined,
} = defineProps<{
    isActive?: boolean;
    showSidebar: boolean;
    sidebarContentWidth: number;
    sidebarMaxWidth: number;
    sidebarWrapperStyle?: CSSProperties | null;
    isResizingSidebar: boolean;
    isOverlay: boolean;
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
const isOverlayDialogActive = computed(() => isActive && isOverlay && showSidebar);
useBackDismissal(isOverlayDialogActive, () => emit('dismiss'));
const { handleOverlayKeydown } = useOverlaySidebarDialog({
    isDialogActive: isOverlayDialogActive,
    workspaceMainRef,
    sidebarWrapperRef,
    onDismiss: () => emit('dismiss'),
});
const isSliding = ref(false);
const sidebarPresentationStyle = computed<CSSProperties>(() => {
    const { width, ...rest } = sidebarWrapperStyle ?? {};
    const slideWidth = width ?? `${String(sidebarContentWidth + (isOverlay ? 0 : SIDEBAR.RESIZER_WIDTH))}px`;
    return showSidebar || isSliding.value
        ? {
              ...rest,
              ...(width !== undefined ? { width } : {}),
              '--sidebar-slide-width': slideWidth,
          }
        : {
              ...rest,
              '--sidebar-slide-width': slideWidth,
          };
});
/**
 * The wrapper slides purely on the compositor with `transform` instead of
 * animating flex `width`, so toggling the sidebar lays out the viewer once
 * rather than on every frame. The panel keeps its open width through the
 * closing slide and collapses to zero once closed so it cannot measure as
 * visible.
 */
const sidebarContentStyle = computed<CSSProperties>(() =>
    showSidebar || isSliding.value ? { width: `${String(sidebarContentWidth)}px` } : {},
);

/**
 * A transition that never fires `transitionend` (a hidden host, a display
 * change) must still release the viewer, so the slide also ends on a timer
 * derived from the same CSS. The margin keeps the timer from winning against a
 * late `transitionend`.
 */
// The sash travels with the wrapper through the closing slide so the panel
// stays framed behind its border until it leaves the viewport.
let slideEndFallbackDelayMs = SIDEBAR_SLIDE_END_FALLBACK_MARGIN_MS;
const { start: startSlideEndFallback, stop: stopSlideEndFallback } = useTimeoutFn(finishSlide, () => slideEndFallbackDelayMs, {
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

function resolveSlideTransitionMs(style: CSSStyleDeclaration) {
    const properties = style.transitionProperty.split(',').map((property) => property.trim());
    const durations = style.transitionDuration.split(',').map(parseCssTimeMs);
    const delays = style.transitionDelay.split(',').map(parseCssTimeMs);
    // Shorter transition value lists repeat cyclically over the property list.
    return properties.reduce((longest, property, index) => {
        if (property !== 'transform' && property !== 'width' && property !== 'all') {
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
    if (event.target === sidebarWrapperRef.value && (event.propertyName === 'transform' || event.propertyName === 'width')) {
        finishSlide();
    }
}

// Runs before this component re-renders, so the viewer learns a toggle slide is
// starting before the single layout resize reaches its ResizeObserver.
// Applying `is-sliding` before reading computed style ensures only open/close
// toggles animate while respecting reduced motion and pointer drags.
watch(
    () => showSidebar,
    () => {
        if (isOverlay) {
            finishSlide();
            return;
        }
        const wrapper = sidebarWrapperRef.value;
        const hadSlidingClass = wrapper?.classList.contains('is-sliding') ?? false;
        if (wrapper && !hadSlidingClass) {
            wrapper.classList.add('is-sliding');
        }
        const slideMs = wrapper ? resolveSlideTransitionMs(window.getComputedStyle(wrapper)) : 0;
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
    { immediate: true },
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
    transition: transform var(--app-transition-reorder);
    transform: translate3d(0, 0, 0);
    will-change: transform;
}

.sidebar-wrapper__content {
    display: flex;
    height: 100%;
    flex: 0 0 auto;
    overflow: hidden;
}

.sidebar-wrapper.is-closed {
    width: 0;
    pointer-events: none;
    transform: translate3d(calc(-1 * var(--sidebar-slide-width, 0px)), 0, 0);
}

:dir(rtl) .sidebar-wrapper.is-closed {
    transform: translate3d(var(--sidebar-slide-width, 0), 0, 0);
}

.sidebar-wrapper.is-closed.is-sliding {
    position: absolute;
    inset-block: 0;
    inset-inline-start: 0;
    z-index: var(--app-z-workspace-overlay);
}

.sidebar-wrapper.is-closed:not(.is-sliding) .sidebar-wrapper__content {
    width: 0;
}

.sidebar-wrapper.is-resizing,
.sidebar-wrapper.is-resizing .sidebar-wrapper__content {
    transition: none;
    will-change: auto;
}

.sidebar-resizer {
    /* Pinned to the wrapper's clip edge so it travels with the curtain instead
       of being clipped away with the panel while the wrapper is narrower. */
    position: absolute;
    inset-block: 0;
    inset-inline-end: 0;
}

.workspace-main.is-overlay .sidebar-wrapper {
    position: absolute;
    inset-block: 0;
    inset-inline-start: 0;
    z-index: var(--app-z-workspace-overlay);
    box-shadow: var(--shadow-popup);
}

.workspace-main.is-overlay .sidebar-wrapper.is-closed {
    box-shadow: none;
}

.workspace-main.is-overlay .sidebar-wrapper__content {
    flex-direction: column;
}

.sidebar-overlay-header {
    display: flex;
    flex-shrink: 0;
    align-items: center;
    gap: var(--app-space-sm);
    min-block-size: var(--app-compact-topbar-height);
    padding-inline: var(--app-space-sm);
}

.sidebar-close {
    flex-shrink: 0;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .sidebar-close {
        justify-content: center;
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }
}

.sidebar-overlay-title {
    min-inline-size: 0;
    font-weight: var(--app-font-weight-semibold);
    overflow-wrap: anywhere;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .sidebar-overlay-title {
        font-size: var(--app-compact-title-size);
        line-height: 1.2;
    }
}

/* Keep the viewer's crop and snip overlays below the open sidebar. */
.workspace-main.is-overlay .workspace-main__viewer {
    isolation: isolate;
}

.workspace-main.is-overlay .sidebar-scrim {
    position: absolute;
    inset: 0;
    z-index: var(--app-z-workspace-overlay);
    background: var(--app-sidebar-scrim-bg);
}

@media (prefers-reduced-motion: reduce) {
    .sidebar-wrapper.is-sliding {
        transition: none;
        will-change: auto;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .workspace-main.is-overlay .sidebar-wrapper {
        padding-block-start: env(safe-area-inset-top, 0);
    }
}
</style>
