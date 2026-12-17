<template>
    <div
        class="gallery app-scrollbar"
        data-dev-control-gallery
    >
        <header class="gallery-header">
            <div class="gallery-title">
                <h1 class="gallery-heading">{{ t('app.title') }}</h1>
                <code class="gallery-route">/_dev/controls</code>
            </div>

            <AppSegmentedControl
                class="gallery-theme-switch"
                :model-value="activeTheme"
                :items="options.theme"
                :group-label="t('settings.theme')"
                @update:model-value="setTheme"
            />
        </header>

        <main class="gallery-main">
            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('scanCleanup.settings.title') }}</h2>

                <div class="gallery-tabs">
                    <AppSegmentedControl
                        v-model="scopeTab"
                        variant="tabs"
                        :items="options.scope"
                        :group-label="t('scanCleanup.settings.title')"
                    />
                </div>

                <div class="gallery-inspector-pair">
                    <div
                        class="gallery-inspector-col"
                        data-gallery-inspector
                    >
                        <div class="app-inspector-row">
                            <span class="gallery-label">{{ t('scanCleanup.output.label') }}</span>
                            <AppSelect
                                v-model="outputMode"
                                :items="options.output"
                                size="sm"
                                class="gallery-fill"
                                :aria-label="t('scanCleanup.output.label')"
                            />
                        </div>

                        <div class="app-inspector-row">
                            <span class="gallery-label">{{ t('scanCleanup.settings.rotation') }}</span>
                            <AppSegmentedControl
                                v-model="rotation"
                                :items="options.rotation"
                                :group-label="t('scanCleanup.settings.rotation')"
                            />
                        </div>

                        <div class="app-inspector-row">
                            <span class="gallery-label">{{ t('annotationProperties.opacity') }}</span>
                            <div class="gallery-value-row">
                                <AppSlider
                                    v-model="opacityPercent"
                                    :min="0"
                                    :max="100"
                                    :step="5"
                                    :aria-label="t('annotations.opacity')"
                                />
                                <output class="gallery-value">{{ t('activity.percent', { percent: opacityPercent }) }}</output>
                            </div>
                        </div>

                        <div class="app-inspector-row">
                            <span class="gallery-label">{{ t('scanCleanup.margins.title') }}</span>
                            <div class="gallery-value-row">
                                <AppInputNumber
                                    v-model="marginMm"
                                    :min="0"
                                    :max="50"
                                    size="sm"
                                    class="gallery-number"
                                    :aria-label="t('scanCleanup.margins.all')"
                                />
                                <span class="gallery-value">{{ t('scanCleanup.margins.unit') }}</span>
                            </div>
                        </div>

                        <AppCheckbox
                            v-model="cropToContent"
                            :label="t('scanCleanup.crop.label')"
                        />

                        <AppCollapsible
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
                                    <AppIcon
                                        name="i-ph-caret-right"
                                        class="gallery-disclosure-icon"
                                        :class="{ 'is-open': open }"
                                        aria-hidden="true"
                                    />
                                </button>
                            </template>
                            <template #content>
                                <p class="app-inspector-note gallery-disclosure-content">{{ t('scanCleanup.output.description.auto') }}</p>
                            </template>
                        </AppCollapsible>
                    </div>

                    <div
                        class="gallery-inspector-col gallery-inspector-narrow"
                        data-gallery-narrow-inspector
                    >
                        <p class="app-inspector-note">{{ t('scanCleanup.layout.label') }}</p>

                        <div class="app-inspector-row">
                            <span class="gallery-label">{{ t('scanCleanup.output.label') }}</span>
                            <AppSelect
                                v-model="outputMode"
                                :items="options.output"
                                size="sm"
                                class="gallery-fill"
                                :aria-label="t('scanCleanup.output.label')"
                            />
                        </div>
                    </div>
                </div>
            </section>

            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('toolbar.readerToolbar') }}</h2>

                <div class="gallery-row">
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
                            :active="activeTool === tool.value"
                            @click="activeTool = tool.value"
                        />
                        <ToolbarButton
                            icon="i-ph-crop"
                            :tooltip="t('toolbar.crop')"
                            variant="segmented"
                            disabled
                        />
                    </div>

                    <div
                        class="gallery-cluster"
                        role="group"
                        :aria-label="t('zoom.sectionLayout')"
                    >
                        <AppButton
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
                        </AppButton>
                    </div>

                    <div class="gallery-cluster">
                        <AppButton
                            color="primary"
                            size="sm"
                            :label="t('toolbar.save')"
                        />
                        <AppButton
                            color="neutral"
                            variant="outline"
                            size="sm"
                            disabled
                            :label="t('assistant.stateDisabled')"
                        />
                    </div>
                </div>

                <div class="gallery-row">
                    <AppRadioGroup
                        v-model="scaleChoice"
                        :name="scaleRadioGroupName"
                        :legend="t('settings.uiScale')"
                        :items="options.scale"
                        variant="table"
                        orientation="horizontal"
                        indicator="hidden"
                    />

                    <AppSearchInput
                        v-model="searchQuery"
                        class="gallery-search"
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

                <div class="gallery-progress-row">
                    <AppSpinner size="sm" />
                    <span class="gallery-label">{{ t('common.loading') }}</span>
                    <AppProgressBar
                        :value="null"
                        variant="inline"
                    />
                </div>

                <div class="gallery-edge-surface">
                    <AppProgressBar
                        :value="opacityPercent"
                        variant="edge"
                    />
                    <div class="gallery-edge-caption">
                        <span class="gallery-label">{{ t('activity.regionLabel') }}</span>
                        <output class="gallery-value">{{ t('activity.percent', { percent: opacityPercent }) }}</output>
                    </div>
                    <AppProgressBar
                        :value="null"
                        variant="edge"
                    />
                </div>
            </section>

            <section class="app-inspector-section">
                <h2 class="app-inspector-title">{{ t('assistant.stateDisabled') }}</h2>

                <div class="gallery-disabled-grid">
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
                    <AppSelect
                        model-value="bw"
                        :items="options.output"
                        size="sm"
                        class="gallery-fill"
                        :aria-label="t('scanCleanup.output.label')"
                        disabled
                    />
                    <AppCheckbox
                        :model-value="true"
                        :label="t('scanCleanup.crop.label')"
                        disabled
                    />
                </div>

                <div class="gallery-row gallery-row--tight">
                    <span class="app-inspector-note">{{ t('settings.shortcuts') }}</span>
                    <div class="gallery-cluster">
                        <AppKbd
                            v-for="keyLabel in KEYBOARD_HINTS"
                            :key="keyLabel"
                            size="sm"
                        >
                            {{ keyLabel }}
                        </AppKbd>
                    </div>
                </div>
            </section>

            <section
                class="app-inspector-section"
                data-gallery-overlays
            >
                <h2 class="app-inspector-title">{{ t('toolbar.moreTools') }}</h2>

                <div class="gallery-row">
                    <AppButton
                        color="neutral"
                        variant="outline"
                        size="sm"
                        :label="t('settings.title')"
                        data-gallery-open-modal
                        @click="modalOpen = true"
                    />
                    <AppDropdownMenu :items="options.menu">
                        <AppButton
                            color="neutral"
                            variant="outline"
                            size="sm"
                            trailing-icon="i-ph-caret-down"
                            :label="t('toolbar.moreTools')"
                            data-gallery-open-menu
                        />
                    </AppDropdownMenu>
                    <AppPopover :content="{ side: 'bottom', align: 'start' }">
                        <AppButton
                            color="neutral"
                            variant="ghost"
                            size="sm"
                            icon="i-ph-info"
                            :aria-label="t('scanCleanup.output.label')"
                            data-gallery-open-popover
                        />
                        <template #content>
                            <p class="app-inspector-note gallery-popover-body">{{ t('scanCleanup.output.description.auto') }}</p>
                        </template>
                    </AppPopover>
                    <AppButton
                        color="primary"
                        variant="soft"
                        size="sm"
                        icon="i-ph-info"
                        :label="t('common.retry')"
                        data-gallery-toast
                        @click="showToast"
                    />
                </div>

                <div class="gallery-row">
                    <AppSwitch
                        v-model="switchOn"
                        size="sm"
                        :label="t('settings.rememberDocumentView')"
                    />
                    <AppFormField :label="t('settings.author')">
                        <AppInput
                            v-model="authorName"
                            size="sm"
                            icon="i-ph-user"
                            :placeholder="t('settings.authorPlaceholder')"
                        />
                    </AppFormField>
                    <div class="gallery-cluster">
                        <AppBadge
                            size="xs"
                            variant="subtle"
                            :label="t('updates.nightly')"
                        />
                        <AppBadge
                            size="xs"
                            color="neutral"
                            variant="subtle"
                            :label="t('updates.nightly')"
                        />
                        <AppBadge
                            color="success"
                            variant="subtle"
                            :label="t('updates.nightly')"
                        />
                    </div>
                </div>

                <AppAlert
                    color="warning"
                    icon="i-ph-warning-circle"
                    :title="t('errors.runtime.title')"
                    :description="t('errors.runtime.description')"
                />

                <AppModal
                    v-model:open="modalOpen"
                    :title="t('settings.title')"
                    :description="t('scanCleanup.output.description.auto')"
                >
                    <template #body>
                        <AppRadioGroup
                            v-model="scaleChoice"
                            :legend="t('settings.uiScale')"
                            :items="options.scale"
                        />
                    </template>
                    <template #footer>
                        <AppButton
                            color="neutral"
                            variant="outline"
                            :label="t('common.cancel')"
                            @click="modalOpen = false"
                        />
                        <AppButton
                            :label="t('toolbar.save')"
                            @click="modalOpen = false"
                        />
                    </template>
                </AppModal>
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
// settings or browser storage.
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
const modalOpen = ref(false);
const switchOn = ref(true);
const authorName = ref('');
const toast = useToast();

function showToast() {
    toast.add({ color: 'info', icon: 'i-ph-info', title: t('settings.title'), description: t('scanCleanup.output.description.auto') });
}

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
    menu: [
        [
            { label: t('toolbar.save'), icon: 'i-ph-floppy-disk' },
            { label: t('menu.closeTab'), icon: 'i-ph-x', disabled: true },
        ],
        [{ label: t('common.dismiss'), icon: 'i-ph-trash', color: 'error' as const }],
    ],
    scale: [
        { value: 'compact', label: t('settings.uiScaleCompact') },
        { value: 'default', label: t('settings.uiScaleDefault') },
        { value: 'comfortable', label: t('settings.uiScaleComfortable') },
    ],
}));
</script>

<style scoped>
.gallery {
    min-height: 100dvh;
    background: var(--app-bg);
    color: var(--app-text);
}

.gallery-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-9xl);
    padding: var(--app-space-9xl) var(--app-space-16xl);
    border-bottom: var(--app-hairline-height) solid var(--app-border);
    background: var(--app-chrome);
}

.gallery-title {
    display: flex;
    align-items: baseline;
    gap: var(--app-space-9xl);
}

.gallery-theme-switch {
    min-width: var(--app-progress-bar-width);
}

.gallery-main {
    display: flex;
    flex-direction: column;
    max-width: var(--app-content-width-lg);
    padding: 0 var(--app-space-16xl) var(--app-space-16xl);
}

.gallery-tabs {
    border-bottom: var(--app-hairline-height) solid var(--app-border);
}

.gallery-fill {
    width: 100%;
}

.gallery-value-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
}

.gallery-disclosure-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    color: var(--app-text-dimmed);
    transition: transform var(--app-transition-standard);
}

.gallery-disclosure-icon.is-open {
    transform: rotate(90deg);
}

.gallery-disclosure-content {
    padding-top: var(--app-space-9xl);
}

.gallery-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-9xl) var(--app-space-12xl);
}

.gallery-row--tight {
    row-gap: var(--app-space-3xl);
}

.gallery-cluster {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
}

.gallery-search {
    min-width: var(--app-start-search-width);
    max-width: var(--app-content-width-xs);
}

.gallery-progress-row {
    display: grid;
    grid-template-columns: auto auto minmax(0, 1fr);
    align-items: center;
    gap: var(--app-space-3xl);
}

.gallery-edge-surface {
    background: var(--app-sidebar-bg);
}

.gallery-edge-caption {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-9xl);
    padding: var(--app-space-3xl) var(--app-space-9xl);
}

.gallery-disabled-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(var(--app-progress-bar-width), 1fr));
    align-items: center;
    gap: var(--app-space-9xl);
}

.gallery-popover-body {
    max-width: var(--app-content-width-xs);
    padding: var(--app-space-9xl);
}

@media (prefers-reduced-motion: reduce) {
    .gallery-disclosure-icon {
        transition: none;
    }
}

.gallery-heading {
    margin: 0;
    color: var(--app-text-highlighted);
    font-size: var(--app-text-size-panel-title);
    font-weight: var(--app-font-weight-semibold);
}

.gallery-route {
    color: var(--app-text-muted);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-caption);
}

.gallery-inspector-pair {
    display: grid;
    align-items: start;
    gap: var(--app-space-12xl);
    grid-template-columns: minmax(0, 1fr) var(--app-content-width-xs);
}

.gallery-inspector-col {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-9xl);
    min-width: 0;
    container-type: inline-size;
}

.gallery-inspector-narrow {
    padding-inline-start: var(--app-space-12xl);
    max-inline-size: var(--app-content-width-xs);
    border-inline-start: var(--app-hairline-height) solid var(--app-border);
}

.gallery-label {
    min-width: 0;
    color: var(--app-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.gallery-number {
    min-width: 0;
    max-inline-size: var(--app-crop-dialog-input-width);
}

.gallery-number :deep(input) {
    font-variant-numeric: tabular-nums;
}

.gallery-value {
    font-variant-numeric: tabular-nums;
    text-align: end;
    white-space: nowrap;
    min-inline-size: var(--app-pdf-annotation-properties-value-min-width);
    color: var(--app-text-muted);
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
        border-block-start: var(--app-hairline-height) solid var(--app-border);
    }
}
</style>
