<template>
    <aside
        ref="shellRef"
        class="app-sidebar-shell"
        :style="shellStyle"
    >
        <TabsRoot
            :model-value="modelValue"
            class="app-sidebar-shell__tabs"
            @update:model-value="handleTabUpdate"
        >
            <TabsList class="app-sidebar-shell__tabs-list">
                <TabsTrigger
                    v-for="item in tabs"
                    :key="item.value"
                    :value="item.value"
                    class="app-sidebar-shell__tabs-trigger"
                    :class="{ 'is-compact': isCompact }"
                >
                    <AppTooltip
                        v-if="isCompact"
                        :text="item.title"
                        :delay-duration="300"
                    >
                        <AppIcon
                            :name="item.icon"
                            class="app-sidebar-shell__tabs-icon app-sidebar-shell__tab-icon"
                        />
                    </AppTooltip>
                    <AppIcon
                        v-else
                        :name="item.icon"
                        class="app-sidebar-shell__tabs-icon"
                    />
                    <!-- The localized label stays in the DOM when the compact
                         layout hides it: it is the tab's accessible name. -->
                    <span :class="isCompact ? 'app-visually-hidden' : 'app-sidebar-shell__tabs-label'">{{ item.label }}</span>
                </TabsTrigger>
            </TabsList>
        </TabsRoot>
        <div
            ref="tabFitProbeRef"
            class="app-sidebar-shell__tab-fit-probe"
            aria-hidden="true"
        >
            <span
                v-for="item in tabs"
                :key="item.value"
                class="app-sidebar-shell__tab-fit-probe-tab"
            >
                <AppIcon
                    :name="item.icon"
                    class="app-sidebar-shell__tabs-icon"
                />{{ item.title }}
            </span>
        </div>
        <header
            v-if="activeTab"
            class="app-sidebar-shell__heading"
        >
            <h2 class="app-sidebar-shell__title">{{ activeTab.title }}</h2>
            <span
                v-if="summary"
                class="app-sidebar-shell__summary"
                >{{ summary }}</span
            >
        </header>
        <div
            class="app-sidebar-shell__content app-scrollbar app-scroll-region--balanced app-panel-scroll"
            :class="{ 'app-sidebar-shell__content--no-outer-scroll': !outerScroll }"
        >
            <slot />
        </div>
    </aside>
</template>

<script setup lang="ts">
import { useResizeObserver } from '@vueuse/core';
import { TabsList, TabsRoot, TabsTrigger } from 'reka-ui';

interface IAppSidebarShellTab {
    value: string;
    label: string;
    title: string;
    icon: string;
}

const {
    modelValue,
    outerScroll = false,
    summary = undefined,
    tabs,
    widthPx = undefined,
} = defineProps<{
    modelValue: string;
    summary?: string | undefined;
    tabs: IAppSidebarShellTab[];
    outerScroll?: boolean | undefined;
    widthPx?: number | undefined;
}>();
const emit = defineEmits<{ 'update:model-value': [value: string] }>();
const shellRef = useTemplateRef<HTMLElement>('shellRef');
const tabFitProbeRef = useTemplateRef<HTMLElement>('tabFitProbeRef');
const isCompact = ref(true);
const activeTab = computed(() => tabs.find((tab) => tab.value === modelValue));
const shellStyle = computed(() => (widthPx === undefined ? undefined : { width: `${widthPx}px` }));
function updateTabFitMode() {
    const shell = shellRef.value;
    const probe = tabFitProbeRef.value;
    if (!shell || !probe) {
        return;
    }
    // Fractional widths matter at non-100 % UI scales: compare unrounded boxes.
    isCompact.value = probe.getBoundingClientRect().width > shell.getBoundingClientRect().width;
}

function handleTabUpdate(value: string | number | bigint | Record<string, unknown> | null) {
    emit('update:model-value', String(value));
}

useResizeObserver(shellRef, updateTabFitMode);
useResizeObserver(tabFitProbeRef, updateTabFitMode);
onMounted(updateTabFitMode);
watch(
    () => tabs,
    () => {
        updateTabFitMode();
    },
    { flush: 'post' },
);
</script>

<style scoped>
/* The hidden tab probe can be wider than the sidebar. Clip it so focusing
   a thumbnail cannot scroll the shell sideways and dismiss its menu. */
.app-sidebar-shell {
    position: relative;
    display: flex;
    flex: 1;
    height: 100%;
    min-width: 0;
    max-width: 100%;
    flex-direction: column;
    overflow: clip;
    background: var(--app-sidebar-bg);
}

.app-sidebar-shell__tabs {
    display: flex;
    flex-shrink: 0;
    flex-direction: column;
}

/* The live tab list and its inert width probe share every inline measurement
   (list padding and gap, trigger padding, border and gap, icon size), so the
   probe overflows exactly when a full-label tab would clip. */
.app-sidebar-shell__tabs-list,
.app-sidebar-shell__tab-fit-probe {
    gap: var(--app-space-sm);
    padding-inline: var(--app-space-sm);
}

.app-sidebar-shell__tabs-trigger,
.app-sidebar-shell__tab-fit-probe-tab {
    gap: var(--app-sidebar-row-gap);
    padding-inline: var(--app-sidebar-row-padding-inline);
    border: 1px solid transparent;
    font-size: var(--app-sidebar-row-font-size);
    font-weight: var(--app-font-weight-medium);
    white-space: nowrap;
}

.app-sidebar-shell__tabs-list {
    position: relative;
    display: flex;
    width: 100%;
    padding-block: var(--app-space-sm);
    border-bottom: var(--app-hairline-height) solid var(--app-sidebar-border);
}

.app-sidebar-shell__tabs-trigger {
    position: relative;
    display: inline-flex;
    align-items: center;
    outline-color: var(--app-primary);
    transition: color var(--app-duration-standard) var(--app-ease-standard);
    flex: 1 1 auto;
    min-width: fit-content;
    justify-content: center;
    height: var(--app-control-height-md);
    padding-block: 0;
    border-radius: var(--app-control-radius);
}

/* The phone's tabs are 48px targets with icons the size of the top bar's. The
   rule hangs off the shell, so the scope attribute lands on the trigger and
   not on <html>, where it never matched. */
html[data-shell-layout='compact'] .app-sidebar-shell {
    & .app-sidebar-shell__tabs-trigger {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }
}

html[data-shell-layout='compact'] .app-sidebar-shell__tab-icon {
    inline-size: var(--app-compact-topbar-icon-size);
    block-size: var(--app-compact-topbar-icon-size);
}

.app-sidebar-shell__tabs-trigger.is-compact {
    flex: 1 1 0%;
    min-width: 0;
}

.app-sidebar-shell__tabs-trigger[data-state='active'] {
    color: var(--app-primary);
}

.app-sidebar-shell__tabs-trigger[data-state='active']::before {
    position: absolute;
    inset-inline: var(--app-space-sm);
    inset-block-end: calc(-1 * var(--app-space-sm));
    border-bottom: var(--app-drop-indicator-height) solid currentcolor;
    content: '';
}

.app-sidebar-shell__tabs-trigger:focus-visible {
    outline-style: solid;
    outline-width: var(--app-focus-ring-width);
}

@media (forced-colors: active) {
    .app-sidebar-shell__tabs-trigger[data-state='active']::before {
        border-color: currentcolor;
    }
}

.app-sidebar-shell__tabs-trigger[data-state='inactive'] {
    color: var(--app-text-muted);
}

.app-sidebar-shell__tabs-trigger[data-state='inactive']:hover {
    background: var(--app-sidebar-control-hover-bg);
    color: var(--app-text);
}

.app-sidebar-shell__tabs-label {
    overflow: visible;
    white-space: nowrap;
}

.app-sidebar-shell__tabs-icon {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
    flex-shrink: 0;
}

.app-sidebar-shell__heading {
    display: flex;
    flex: none;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--app-space-sm) var(--app-space-3xl);
    padding: var(--app-space-9xl) var(--app-space-12xl) var(--app-space-sm);
    overflow-wrap: anywhere;
}

.app-sidebar-shell__title {
    margin: 0;
    color: var(--app-text-highlighted);
    font-family: var(--app-font-display);
    font-size: var(--app-text-size-title-lg);
    font-weight: var(--app-font-weight-medium);
    line-height: 1.25;
}

.app-sidebar-shell__summary {
    color: var(--app-text-muted);
    font-size: var(--app-sidebar-row-font-size);
    font-variant-numeric: tabular-nums;
}

.app-sidebar-shell__content {
    position: relative;
    display: flex;
    flex: 1;
    min-height: 0;
}

.app-sidebar-shell__content > :slotted(*) {
    width: 100%;
}

.app-sidebar-shell__content--no-outer-scroll {
    overflow: hidden;
    scrollbar-gutter: auto;
}

.app-sidebar-shell__tab-fit-probe {
    position: absolute;
    visibility: hidden;
    pointer-events: none;
    display: flex;
    box-sizing: border-box;
    width: max-content;
}

.app-sidebar-shell__tab-fit-probe-tab {
    display: inline-flex;
    flex: none;
    align-items: center;
}
</style>
