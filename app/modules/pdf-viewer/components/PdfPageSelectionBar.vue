<template>
    <div
        v-if="selectedCount > 0"
        class="page-selection-bar"
    >
        <AppTooltip
            :text="t('pageOps.pagesSelected', selectedCount)"
            usefulness="overflow"
        >
            <span class="page-selection-bar-label">
                {{ t('pageOps.pagesSelected', selectedCount) }}
            </span>
        </AppTooltip>

        <div class="page-selection-bar-actions">
            <AppTooltip
                :text="t('pageOps.rotateCcw')"
                :delay-duration="400"
            >
                <AppButton
                    type="button"
                    class="page-selection-bar-button"
                    color="neutral"
                    variant="ghost"
                    size="xs"
                    square
                    icon="i-ph-arrow-counter-clockwise"
                    :aria-label="t('pageOps.rotateCcw')"
                    :disabled="isOperationInProgress || isDjvuMode"
                    @click="onRotateCcw"
                />
            </AppTooltip>

            <AppTooltip
                :text="t('pageOps.rotateCw')"
                :delay-duration="400"
            >
                <AppButton
                    type="button"
                    class="page-selection-bar-button"
                    color="neutral"
                    variant="ghost"
                    size="xs"
                    square
                    icon="i-ph-arrow-clockwise"
                    :aria-label="t('pageOps.rotateCw')"
                    :disabled="isOperationInProgress || isDjvuMode"
                    @click="onRotateCw"
                />
            </AppTooltip>

            <AppTooltip
                :text="t('pageOps.extractPages')"
                :delay-duration="400"
            >
                <AppButton
                    type="button"
                    class="page-selection-bar-button"
                    color="neutral"
                    variant="ghost"
                    size="xs"
                    square
                    icon="i-ph-file-arrow-down"
                    :aria-label="t('pageOps.extractPages')"
                    :disabled="isOperationInProgress || isDjvuMode"
                    @click="onExtractPages"
                />
            </AppTooltip>

            <AppTooltip
                :text="t('pageOps.exportPages')"
                :delay-duration="400"
            >
                <AppButton
                    type="button"
                    class="page-selection-bar-button"
                    color="neutral"
                    variant="ghost"
                    size="xs"
                    square
                    icon="i-ph-images"
                    :aria-label="t('pageOps.exportPages')"
                    :disabled="isOperationInProgress || isDjvuMode"
                    @click="onExportPages"
                />
            </AppTooltip>

            <AppTooltip
                :text="t('pageOps.deletePages')"
                :delay-duration="400"
            >
                <AppButton
                    type="button"
                    class="page-selection-bar-button"
                    color="error"
                    variant="ghost"
                    size="xs"
                    square
                    icon="i-ph-trash"
                    :aria-label="t('pageOps.deletePages')"
                    :disabled="isOperationInProgress || isDjvuMode"
                    @click="onDeletePages"
                />
            </AppTooltip>
        </div>

        <AppButton
            type="button"
            class="page-selection-bar-deselect"
            color="neutral"
            variant="outline"
            size="xs"
            :label="t('pageOps.deselect')"
            @click="onDeselect"
        />
    </div>
</template>

<script setup lang="ts">
defineProps<{
    selectedCount: number;
    isOperationInProgress: boolean;
    isDjvuMode?: boolean;
}>();

const emit = defineEmits<{
    'rotate-cw': [];
    'rotate-ccw': [];
    'extract-pages': [];
    'export-pages': [];
    'delete-pages': [];
    deselect: [];
}>();

const { t } = useTypedI18n();

function onRotateCw() {
    emit('rotate-cw');
}

function onRotateCcw() {
    emit('rotate-ccw');
}

function onExtractPages() {
    emit('extract-pages');
}

function onExportPages() {
    emit('export-pages');
}

function onDeletePages() {
    emit('delete-pages');
}

function onDeselect() {
    emit('deselect');
}
</script>

<style scoped>
.page-selection-bar {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-sidebar-row-padding-block) var(--app-sidebar-content-padding);
    border-top: 1px solid var(--app-sidebar-border);
    background: var(--app-pdf-page-selection-bar-bg);
    flex-shrink: 0;
}

.page-selection-bar-label {
    flex: 1 1 7rem;
    font-size: var(--app-sidebar-caption-font-size);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.page-selection-bar-actions {
    display: flex;
    align-items: center;
    flex: 0 0 auto;
    gap: var(--app-space-3xs);
    margin-left: auto;
}

.page-selection-bar-button {
    flex: 0 0 auto;
}

.page-selection-bar-deselect {
    margin-left: auto;
    white-space: nowrap;
    flex-shrink: 0;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .page-selection-bar {
        .page-selection-bar-label {
            flex: 1 0 100%;
            overflow: visible;
            white-space: normal;
            overflow-wrap: anywhere;
            text-overflow: clip;
        }

        .page-selection-bar-actions {
            flex: 1 1 100%;
            flex-wrap: wrap;
            justify-content: space-evenly;
            margin-inline-start: 0;
        }

        .page-selection-bar-button {
            min-inline-size: var(--app-compact-touch-target);
            min-block-size: var(--app-compact-touch-target);
            justify-content: center;
        }

        .page-selection-bar-deselect {
            flex: 1 1 100%;
            min-block-size: var(--app-compact-touch-target);
            justify-content: center;
            margin-inline-start: 0;
            white-space: normal;
            overflow-wrap: anywhere;
        }
    }
}
</style>
