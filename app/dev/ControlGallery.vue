<template>
    <div
        class="app-scrollbar min-h-dvh bg-[var(--ui-bg)] text-[var(--ui-text)]"
        data-dev-control-gallery
    >
        <header
            class="flex flex-wrap items-center justify-between gap-3 border-b border-[var(--ui-border)] bg-[var(--app-chrome)] px-6 py-3"
        >
            <div class="flex items-baseline gap-3">
                <h1 class="gallery-heading m-0">{{ t('app.title') }}</h1>
                <code class="gallery-route">/_dev/controls</code>
            </div>

            <AppSegmentedControl
                class="min-w-[var(--app-progress-bar-width)]"
                :model-value="activeTheme"
                :items="options.theme"
                :group-label="t('settings.theme')"
                @update:model-value="setTheme"
            />
        </header>

        <main class="flex max-w-[var(--app-content-width-lg)] flex-col px-6 pb-6">
            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('scanCleanup.settings.title') }}</h2>

                <div class="border-b border-[var(--ui-border)]">
                    <AppSegmentedControl
                        v-model="scopeTab"
                        variant="tabs"
                        :items="options.scope"
                        :group-label="t('scanCleanup.settings.title')"
                    />
                </div>

                <div class="gallery-inspector-pair grid items-start gap-4">
                    <div
                        class="gallery-inspector-col flex min-w-0 flex-col gap-3"
                        data-gallery-inspector
                    >
                        <div class="app-inspector-row">
                            <span class="gallery-label min-w-0">{{ t('scanCleanup.output.label') }}</span>
                            <USelect
                                v-model="outputMode"
                                :items="options.output"
                                value-key="value"
                                size="sm"
                                class="w-full"
                                :aria-label="t('scanCleanup.output.label')"
                            />
                        </div>

                        <div class="app-inspector-row">
                            <span class="gallery-label min-w-0">{{ t('scanCleanup.settings.rotation') }}</span>
                            <AppSegmentedControl
                                v-model="rotation"
                                :items="options.rotation"
                                :group-label="t('scanCleanup.settings.rotation')"
                            />
                        </div>

                        <div class="app-inspector-row">
                            <span class="gallery-label min-w-0">{{ t('annotationProperties.opacity') }}</span>
                            <div class="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-2">
                                <AppSlider
                                    v-model="opacityPercent"
                                    :min="0"
                                    :max="100"
                                    :step="5"
                                    :aria-label="t('annotations.opacity')"
                                />
                                <output class="gallery-value text-end whitespace-nowrap tabular-nums">{{
                                    t('activity.percent', { percent: opacityPercent })
                                }}</output>
                            </div>
                        </div>

                        <div class="app-inspector-row">
                            <span class="gallery-label min-w-0">{{ t('scanCleanup.margins.title') }}</span>
                            <div class="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-2">
                                <UInputNumber
                                    v-model="marginMm"
                                    :min="0"
                                    :max="50"
                                    size="sm"
                                    class="gallery-number min-w-0"
                                    :aria-label="t('scanCleanup.margins.all')"
                                />
                                <span class="gallery-value text-end whitespace-nowrap">{{ t('scanCleanup.margins.unit') }}</span>
                            </div>
                        </div>

                        <UCheckbox
                            v-model="cropToContent"
                            :label="t('scanCleanup.crop.label')"
                        />

                        <UCollapsible
                            v-model:open="advancedOpen"
                            :unmount-on-hide="false"
                        >
                            <template #default="{ open }">
                                <button
                                    type="button"
                                    class="app-disclosure"
                                    :aria-expanded="open ? 'true' : 'false'"
                                >
                                    <span>{{ t('scanCleanup.advanced.title') }}</span>
                                    <UIcon
                                        name="i-ph-caret-right"
                                        class="size-[var(--app-icon-size-xs)] text-[var(--ui-text-dimmed)] transition-transform motion-reduce:transition-none"
                                        :class="{ 'rotate-90': open }"
                                        aria-hidden="true"
                                    />
                                </button>
                            </template>
                            <template #content>
                                <p class="app-inspector-note pt-3">{{ t('scanCleanup.output.description.auto') }}</p>
                            </template>
                        </UCollapsible>
                    </div>

                    <div
                        class="gallery-inspector-col gallery-inspector-narrow flex min-w-0 flex-col gap-3 ps-4"
                        data-gallery-narrow-inspector
                    >
                        <p class="app-inspector-note">{{ t('scanCleanup.layout.label') }}</p>

                        <div class="app-inspector-row">
                            <span class="gallery-label min-w-0">{{ t('scanCleanup.output.label') }}</span>
                            <USelect
                                v-model="outputMode"
                                :items="options.output"
                                value-key="value"
                                size="sm"
                                class="w-full"
                                :aria-label="t('scanCleanup.output.label')"
                            />
                        </div>
                    </div>
                </div>
            </section>

            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('toolbar.readerToolbar') }}</h2>

                <div class="flex flex-wrap items-center gap-x-4 gap-y-3">
                    <div
                        class="app-toolbar-group"
                        role="toolbar"
                        :aria-label="t('toolbar.readerToolbar')"
                    >
                        <ToolbarButton
                            v-for="tool in options.tools"
                            :key="tool.value"
                            :icon="tool.icon"
                            :tooltip="tool.tooltip"
                            variant="segmented"
                            grouped
                            :active="activeTool === tool.value"
                            @click="activeTool = tool.value"
                        />
                        <ToolbarButton
                            icon="i-ph-crop"
                            :tooltip="t('toolbar.crop')"
                            variant="segmented"
                            grouped
                            disabled
                        />
                    </div>

                    <div
                        class="inline-flex flex-wrap items-center gap-1"
                        role="group"
                        :aria-label="t('zoom.sectionLayout')"
                    >
                        <UButton
                            v-for="option in options.layout"
                            :key="option.value"
                            class="app-choice-toggle"
                            color="neutral"
                            variant="ghost"
                            size="sm"
                            :aria-pressed="layoutChoice === option.value"
                            @click="layoutChoice = option.value"
                        >
                            {{ option.label }}
                        </UButton>
                    </div>

                    <div class="inline-flex flex-wrap items-center gap-1">
                        <UButton
                            color="primary"
                            size="sm"
                            :label="t('toolbar.save')"
                        />
                        <UButton
                            color="neutral"
                            variant="outline"
                            size="sm"
                            disabled
                            :label="t('assistant.stateDisabled')"
                        />
                    </div>
                </div>

                <div class="flex flex-wrap items-center gap-x-4 gap-y-3">
                    <URadioGroup
                        v-model="scaleChoice"
                        :name="scaleRadioGroupName"
                        :legend="t('settings.uiScale')"
                        :items="options.scale"
                        value-key="value"
                        variant="table"
                        orientation="horizontal"
                        indicator="hidden"
                    />

                    <AppSearchInput
                        v-model="searchQuery"
                        class="min-w-[var(--app-start-search-width)] max-w-[var(--app-content-width-xs)]"
                        size="sm"
                        icon="i-ph-magnifying-glass"
                        :placeholder="t('documentSourceSidebar.searchPlaceholder')"
                        :aria-label="t('documentSourceSidebar.searchPlaceholder')"
                    />
                </div>
            </section>

            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('activity.regionLabel') }}</h2>

                <AppProgressBar
                    :value="opacityPercent"
                    variant="inline"
                />

                <div class="grid grid-cols-[auto_auto_minmax(0,1fr)] items-center gap-2">
                    <AppSpinner size="sm" />
                    <span class="gallery-label">{{ t('common.loading') }}</span>
                    <AppProgressBar
                        :value="null"
                        variant="inline"
                    />
                </div>

                <div class="bg-[var(--app-sidebar-bg)]">
                    <AppProgressBar
                        :value="opacityPercent"
                        variant="edge"
                    />
                    <div class="flex items-center justify-between gap-3 px-3 py-2">
                        <span class="gallery-label">{{ t('activity.regionLabel') }}</span>
                        <output class="gallery-value text-end whitespace-nowrap tabular-nums">{{
                            t('activity.percent', { percent: opacityPercent })
                        }}</output>
                    </div>
                    <AppProgressBar
                        :value="null"
                        variant="edge"
                    />
                </div>
            </section>

            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('assistant.stateDisabled') }}</h2>

                <div class="grid grid-cols-[repeat(auto-fit,minmax(var(--app-progress-bar-width),1fr))] items-center gap-3">
                    <AppSegmentedControl
                        model-value="90"
                        :items="options.rotation"
                        :group-label="t('scanCleanup.settings.rotation')"
                        disabled
                    />
                    <AppSlider
                        :model-value="60"
                        :min="0"
                        :max="100"
                        :aria-label="t('annotations.opacity')"
                        disabled
                    />
                    <USelect
                        model-value="bw"
                        :items="options.output"
                        value-key="value"
                        size="sm"
                        class="w-full"
                        :aria-label="t('scanCleanup.output.label')"
                        disabled
                    />
                    <UCheckbox
                        :model-value="true"
                        :label="t('scanCleanup.crop.label')"
                        disabled
                    />
                </div>

                <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
                    <span class="app-inspector-note">{{ t('settings.shortcuts') }}</span>
                    <div class="inline-flex flex-wrap items-center gap-1">
                        <UKbd
                            v-for="keyLabel in KEYBOARD_HINTS"
                            :key="keyLabel"
                            size="sm"
                            variant="outline"
                        >
                            {{ keyLabel }}
                        </UKbd>
                    </div>
                </div>
            </section>
        </main>
    </div>
</template>

<script setup lang="ts">
import { useMutationObserver } from '@vueuse/core';
import type { TAppTheme } from '@contracts/shared';

const KEYBOARD_HINTS = ['Tab', 'Shift+Tab', '← / →', 'Home / End', 'Space'] as const satisfies readonly string[];
const ROTATION_STEPS = [0, 90, 180, 270] as const satisfies readonly number[];

const { t } = useTypedI18n();
const { settings } = useSettings();
const route = useRoute();

const parseTheme = (value: unknown): TAppTheme | null => (value === 'light' || value === 'dark' ? value : null);

// Single local theme owner: reconciles only the document root classes while
// mounted and restores the saved app theme on leave without writing to user
// settings, colorMode.preference, or browser storage.
const selectedTheme = ref<TAppTheme | null>(parseTheme(route.query.theme));
const activeTheme = computed<TAppTheme>(() => selectedTheme.value ?? settings.value.theme);

function setTheme(value: string) {
    selectedTheme.value = parseTheme(value) ?? selectedTheme.value;
}

function syncDocumentTheme(theme: TAppTheme) {
    if (!import.meta.client) {
        return;
    }
    const root = document.documentElement.classList;
    const dark = theme === 'dark';
    if (root.contains('dark') !== dark || root.contains('light') === dark) {
        root.toggle('dark', dark);
        root.toggle('light', !dark);
    }
}

watch(
    () => route.query.theme,
    (queryTheme) => {
        selectedTheme.value = parseTheme(queryTheme) ?? selectedTheme.value;
    },
);

watch(activeTheme, syncDocumentTheme, { immediate: true });

const { stop: stopThemeObserver } = useMutationObserver(
    () => (import.meta.client ? document.documentElement : null),
    () => syncDocumentTheme(activeTheme.value),
    { attributes: true, attributeFilter: ['class'] },
);

onScopeDispose(() => {
    stopThemeObserver();
    syncDocumentTheme(settings.value.theme);
});

useHead(() => ({
    title: `${t('app.title')} · ${t('settings.title')}`,
    meta: [{ name: 'robots', content: 'noindex, nofollow' }],
}));

const scaleRadioGroupName = useId();
const scopeTab = ref<string>('document');
const outputMode = ref<string>('auto');
const rotation = ref<string>('0');
const opacityPercent = ref<number>(75);
const marginMm = ref<number | null>(12);
const cropToContent = ref<boolean | 'indeterminate'>(true);
const advancedOpen = ref<boolean>(true);
const activeTool = ref<string>('text');
const layoutChoice = ref<string>('single');
const scaleChoice = ref<string>('default');
const searchQuery = ref<string>('');

const options = computed(() => ({
    theme: [
        { value: 'light', label: t('settings.themeLight') },
        { value: 'dark', label: t('settings.themeDark') },
    ],
    scope: [
        { value: 'document', label: t('scanCleanup.settings.tabs.document') },
        { value: 'page', label: t('scanCleanup.settings.tabs.page', { page: 1 }) },
    ],
    output: [
        { value: 'auto', label: t('scanCleanup.output.autoShort') },
        { value: 'bw', label: t('scanCleanup.output.bw') },
        { value: 'grayscale', label: t('scanCleanup.output.grayscale') },
        { value: 'color', label: t('scanCleanup.output.color') },
    ],
    rotation: ROTATION_STEPS.map((value) => ({ value: String(value), label: t('scanCleanup.settings.rotationDegrees', { value }) })),
    tools: [
        { value: 'hand', icon: 'i-ph-hand', tooltip: t('zoom.handTool') },
        { value: 'text', icon: 'i-ph-cursor-text', tooltip: t('zoom.textSelect') },
        { value: 'annotate', icon: 'i-ph-highlighter', tooltip: t('toolbar.annotations') },
    ],
    layout: [
        { value: 'single', label: t('zoom.singleShort') },
        { value: 'facing', label: t('zoom.facingShort') },
        { value: 'facingFirst', label: t('zoom.facingFirstShort') },
    ],
    scale: [
        { value: 'compact', label: t('settings.uiScaleCompact') },
        { value: 'default', label: t('settings.uiScaleDefault') },
        { value: 'comfortable', label: t('settings.uiScaleComfortable') },
    ],
}));
</script>

<style lang="scss" scoped>
.gallery-heading {
    color: var(--ui-text-highlighted);
    font-size: var(--app-text-size-panel-title);
    font-weight: var(--app-font-weight-semibold);
}

.gallery-route {
    color: var(--ui-text-muted);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-caption);
}

.gallery-inspector-pair {
    grid-template-columns: minmax(0, 1fr) var(--app-content-width-xs);
}

.gallery-inspector-col {
    container-type: inline-size;
}

.gallery-inspector-narrow {
    max-inline-size: var(--app-content-width-xs);
    border-inline-start: var(--app-hairline-height) solid var(--ui-border);
}

.gallery-label {
    color: var(--ui-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.gallery-number {
    max-inline-size: var(--app-crop-dialog-input-width);
}

.gallery-number :deep(input) {
    font-variant-numeric: tabular-nums;
}

.gallery-value {
    min-inline-size: var(--app-pdf-annotation-properties-value-min-width);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-meta);
}

@media (width <= 46rem) {
    .gallery-inspector-pair {
        grid-template-columns: minmax(0, 1fr);
    }

    .gallery-inspector-narrow {
        padding-inline-start: 0;
        padding-block-start: var(--app-space-12xl);
        border-inline-start: 0;
        border-block-start: var(--app-hairline-height) solid var(--ui-border);
    }
}
</style>
