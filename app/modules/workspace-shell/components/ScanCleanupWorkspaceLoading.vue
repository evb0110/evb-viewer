<template>
    <Teleport
        v-if="toolbarActive"
        to="#editor-global-toolbar-host"
        :disabled="!canTeleportToolbar"
    >
        <header
            class="toolbar scan-cleanup-loading-toolbar"
            :aria-label="t('scanCleanup.workspaceTitle')"
            aria-busy="true"
        >
            <div class="scan-cleanup-loading-toolbar-left">
                <span class="scan-cleanup-loading-block is-toolbar-icon" />
                <span class="scan-cleanup-loading-block is-toolbar-title" />
            </div>
            <span class="scan-cleanup-loading-block is-toolbar-status" />
            <span class="scan-cleanup-loading-block is-toolbar-action" />
        </header>
    </Teleport>
    <section
        class="scan-cleanup-loading-surface"
        :style="{
            '--scan-cleanup-loading-settings-width': settingsColumnWidth,
            '--scan-cleanup-loading-page-list-width': pageListColumnWidth,
        }"
        :aria-label="t('scanCleanup.workspaceTitle')"
        aria-busy="true"
        role="status"
    >
        <aside class="scan-cleanup-loading-rail is-pages">
            <span class="scan-cleanup-loading-block is-heading" />
            <span
                v-for="index in 3"
                :key="index"
                class="scan-cleanup-loading-block is-thumbnail"
            />
        </aside>
        <main class="scan-cleanup-loading-preview">
            <header class="scan-cleanup-loading-preview-header">
                <span class="scan-cleanup-loading-block is-navigation" />
                <span class="scan-cleanup-loading-block is-controls" />
            </header>
            <!-- The preview's own skeleton geometry: the flat surface, a
                 default paper silhouette and its caption row, so the loaded
                 preview takes over without moving the page. -->
            <div class="scan-cleanup-loading-preview-stage">
                <span class="scan-cleanup-loading-paper-area">
                    <span class="scan-cleanup-loading-block is-paper" />
                </span>
                <span class="scan-cleanup-loading-caption">{{ t('scanCleanup.preview.loading') }}</span>
            </div>
        </main>
        <aside class="scan-cleanup-loading-rail is-settings">
            <span class="scan-cleanup-loading-block is-heading" />
            <span
                v-for="index in 7"
                :key="index"
                class="scan-cleanup-loading-block is-setting"
            />
        </aside>
    </section>
</template>

<script setup lang="ts">
import {
    resolveScanCleanupPageListColumnCss,
    resolveScanCleanupSettingsColumnCss,
    useScanCleanupPageListWidth,
    useScanCleanupSettingsWidth,
} from '@app/modules/scan-cleanup/public/runtime';

defineProps<{
    canTeleportToolbar: boolean;
    toolbarActive: boolean;
}>();

const { t } = useTypedI18n();
const settingsWidth = useScanCleanupSettingsWidth();
const pageListWidth = useScanCleanupPageListWidth();
const settingsColumnWidth = computed(() => resolveScanCleanupSettingsColumnCss(settingsWidth.value));
const pageListColumnWidth = computed(() => resolveScanCleanupPageListColumnCss(pageListWidth.value, settingsColumnWidth.value));
</script>

<style scoped>
.scan-cleanup-loading-surface {
    grid-area: 1 / 1;
    display: grid;
    min-width: 0;
    min-height: 0;
    flex: 1;
    grid-template:
        'thumbnails preview settings' minmax(0, 1fr) / calc(var(--scan-cleanup-loading-page-list-width) + var(--app-editor-sash-width))
        minmax(0, 1fr)
        calc(var(--scan-cleanup-loading-settings-width) + var(--app-editor-sash-width));
    background: var(--app-bg);
    overflow: hidden;
}

.scan-cleanup-loading-toolbar {
    justify-content: space-between;
}

.scan-cleanup-loading-toolbar-left {
    display: flex;
    align-items: center;
    gap: var(--app-space-lg);
}

.scan-cleanup-loading-rail,
.scan-cleanup-loading-preview {
    min-width: 0;
    min-height: 0;
}

.scan-cleanup-loading-rail {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    padding: var(--app-space-3xl);
}

.scan-cleanup-loading-rail.is-pages {
    grid-area: thumbnails;
    border-inline-end: var(--app-editor-sash-width) solid var(--app-editor-sash-bg);
}

/* The loaded rail's sash stands where this border is. */
.scan-cleanup-loading-rail.is-settings {
    grid-area: settings;
    border-inline-start: var(--app-editor-sash-width) solid var(--app-editor-sash-bg);
}

.scan-cleanup-loading-preview {
    display: grid;
    grid-area: preview;
    grid-template-rows: auto minmax(0, 1fr);
    container-type: inline-size;
}

.scan-cleanup-loading-preview-header {
    display: flex;
    box-sizing: border-box;
    height: var(--app-scan-header-height);
    min-height: var(--app-scan-header-height);
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    padding-inline: var(--app-space-12xl);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
    background: var(--app-bg);
}

/* The same box as the preview surface and its viewport layout. */
.scan-cleanup-loading-preview-stage {
    display: grid;
    min-height: 0;
    grid-template-rows: minmax(0, 1fr) var(--app-control-height-sm);
    background: var(--app-document-viewer-bg);
    padding: var(--app-space-9xl);
    overflow: hidden;
}

.scan-cleanup-loading-paper-area {
    display: grid;
    min-height: 0;
    place-items: center;
}

.scan-cleanup-loading-caption {
    display: flex;
    min-width: 0;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body-sm);
}

.scan-cleanup-loading-block {
    display: block;
    border-radius: var(--app-radius-sm);
    background: var(--app-bg-accented);
}

.scan-cleanup-loading-block.is-toolbar-icon {
    width: var(--app-control-height-sm);
    height: var(--app-control-height-sm);
}

.scan-cleanup-loading-block.is-toolbar-title {
    width: calc(var(--app-control-height-sm) * 3.5);
    height: var(--app-space-lg);
}

.scan-cleanup-loading-block.is-toolbar-status {
    width: calc(var(--app-control-height-sm) * 6);
    height: var(--app-space-lg);
}

.scan-cleanup-loading-block.is-toolbar-action {
    width: calc(var(--app-control-height-sm) * 4);
    height: var(--app-control-height-sm);
}

.scan-cleanup-loading-block.is-heading {
    width: 45%;
    height: var(--app-space-lg);
}

.scan-cleanup-loading-block.is-thumbnail {
    width: 100%;
    aspect-ratio: 3 / 4;
}

.scan-cleanup-loading-block.is-navigation {
    width: calc(var(--app-control-height-sm) * 4);
    height: var(--app-control-height-sm);
}

.scan-cleanup-loading-block.is-controls {
    width: calc(var(--app-control-height-sm) * 6);
    height: var(--app-control-height-sm);
}

/* The preview's placeholder paper before a page reports its size. */
.scan-cleanup-loading-block.is-paper {
    max-width: 100%;
    height: var(--app-scan-preview-skeleton-height);
    max-height: 100%;
    aspect-ratio: 1 / 1.4142;
    border-radius: var(--app-document-page-radius);
    background: var(--app-document-page-bg);
    box-shadow: var(--app-document-page-shadow);
}

.scan-cleanup-loading-block.is-setting {
    width: 100%;
    height: var(--app-control-height-sm);
}

/* Mirrors the workspace's narrow layouts, so the loaded workspace replaces the
   skeleton without moving a rail. */
@container (width < 40rem) {
    .scan-cleanup-loading-surface {
        grid-template:
            'thumbnails preview' minmax(16rem, 2fr)
            'thumbnails settings' minmax(12rem, 3fr) / 8rem minmax(0, 1fr);
    }

    .scan-cleanup-loading-rail.is-settings {
        border-block-start: var(--app-hairline-height) solid var(--app-border);
        border-inline-start: 0;
    }

    .scan-cleanup-loading-rail.is-pages {
        border-inline-end-width: var(--app-hairline-height);
        border-inline-end-color: var(--app-border);
    }
}

@container (width <= 34rem) {
    .scan-cleanup-loading-preview-header {
        height: auto;
        flex-wrap: wrap;
        justify-content: center;
        gap: var(--app-space-sm);
        padding: var(--app-space-sm) var(--app-space-lg);
    }

    .scan-cleanup-loading-preview-stage {
        padding: var(--app-space-lg);
    }
}
</style>
