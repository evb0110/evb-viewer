<template>
    <div
        v-if="selectedCount > 0"
        class="page-selection-bar"
    >
        <span
            class="page-selection-bar-label"
            role="status"
            >{{ t('pageOps.pagesSelected', selectedCount) }}</span
        >

        <AppButton
            type="button"
            class="page-selection-bar-deselect"
            color="primary"
            variant="link"
            size="xs"
            wrap-label
            :label="t('pageOps.deselect')"
            @click="onDeselect"
        />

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
                    class="page-selection-bar-button page-selection-bar-delete"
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
    --selection-target-size: var(--app-control-height-sm);

    display: flex;
    flex: none;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--app-space-3xs) var(--app-space-3xl);
    padding: var(--app-space-sm) var(--app-sidebar-row-padding-inline) var(--app-space-3xl);
    border-block-start: var(--app-hairline-height) solid var(--app-sidebar-border);
    background: var(--app-control-active-bg);
}

.page-selection-bar-label {
    min-width: 0;
    font-size: var(--app-sidebar-row-font-size);
    font-variant-numeric: tabular-nums;
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text);
    overflow-wrap: anywhere;
}

.page-selection-bar-deselect {
    min-inline-size: var(--selection-target-size);
    min-block-size: var(--selection-target-size);
    padding-inline: 0;
    margin-inline-start: auto;
    font-size: var(--app-text-size-meta);
}

.page-selection-bar-actions {
    display: flex;
    flex: 1 0 100%;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xs);
}

.page-selection-bar-button {
    flex: none;
    justify-content: center;
    min-inline-size: var(--selection-target-size);
    min-block-size: var(--selection-target-size);
}

.page-selection-bar-delete {
    margin-inline-start: auto;
}

@media (orientation: landscape) and (width >= 30rem) {
    html[data-shell-layout='compact'] .page-selection-bar-actions {
        flex-basis: auto;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .page-selection-bar {
        --selection-target-size: var(--app-compact-touch-target);
    }
}
</style>
