<template>
    <div class="document-bookmarks-toolbar">
        <div
            class="document-bookmarks-toolbar__display"
            role="group"
            :aria-label="t('bookmarks.controls')"
        >
            <AppTooltip
                v-for="option in displayModeOptions"
                :key="option.id"
                :text="option.title"
                :delay-duration="800"
            >
                <AppButton
                    type="button"
                    class="document-bookmarks-toolbar__button"
                    :class="{ 'is-active': displayMode === option.id }"
                    color="neutral"
                    variant="ghost"
                    size="sm"
                    square
                    :icon="option.icon"
                    :aria-label="option.title"
                    :aria-pressed="displayMode === option.id"
                    @click="emit('set-display-mode', option.id)"
                />
            </AppTooltip>
        </div>

        <div
            v-if="editable"
            class="document-bookmarks-toolbar__actions"
        >
            <!-- Edit mode keeps the delete slot while nothing is selected, so
                 selecting a bookmark never changes the toolbar's width or rows. -->
            <span
                v-if="isEditMode"
                class="document-bookmarks-toolbar__slot"
                :class="{ 'is-reserved': selectedDeleteCount === 0 }"
                :inert="selectedDeleteCount === 0"
                data-testid="bookmarks-remove-selected-slot"
            >
                <AppTooltip
                    :text="t('bookmarks.removeSelectedBookmarks', { count: selectedDeleteCount })"
                    :delay-duration="800"
                >
                    <AppButton
                        type="button"
                        class="document-bookmarks-toolbar__button"
                        color="error"
                        variant="ghost"
                        size="sm"
                        square
                        icon="i-ph-trash"
                        :aria-label="t('bookmarks.removeSelectedBookmarks', { count: selectedDeleteCount })"
                        @click="emit('remove-selected-bookmarks')"
                    />
                </AppTooltip>
            </span>
            <AppTooltip
                v-if="isEditMode"
                :text="t('bookmarks.addTopLevel')"
                :delay-duration="800"
            >
                <AppButton
                    type="button"
                    class="document-bookmarks-toolbar__button"
                    color="neutral"
                    variant="ghost"
                    size="sm"
                    square
                    icon="i-ph-plus"
                    :aria-label="t('bookmarks.addTopLevel')"
                    @click="emit('add-root-bookmark')"
                />
            </AppTooltip>
            <AppTooltip
                :text="isEditMode ? t('bookmarks.exitEditMode') : t('bookmarks.enterEditMode')"
                :delay-duration="800"
            >
                <AppButton
                    type="button"
                    class="document-bookmarks-toolbar__button"
                    :class="{ 'is-active': isEditMode }"
                    color="neutral"
                    variant="ghost"
                    size="sm"
                    square
                    :icon="isEditMode ? 'i-ph-pencil-simple-line' : 'i-ph-pencil'"
                    :aria-label="isEditMode ? t('bookmarks.exitEditMode') : t('bookmarks.enterEditMode')"
                    :aria-pressed="isEditMode"
                    @click="emit('toggle-edit-mode')"
                />
            </AppTooltip>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { TDocumentBookmarkDisplayMode } from '@app/modules/document-viewer/public/bookmarks';

const {
    displayMode,
    editable = false,
    isEditMode = false,
    selectedDeleteCount = 0,
} = defineProps<{
    displayMode: TDocumentBookmarkDisplayMode;
    editable?: boolean;
    isEditMode?: boolean;
    selectedDeleteCount?: number;
}>();
const emit = defineEmits<{
    'set-display-mode': [mode: TDocumentBookmarkDisplayMode];
    'toggle-edit-mode': [];
    'add-root-bookmark': [];
    'remove-selected-bookmarks': [];
}>();
const { t } = useTypedI18n();
const displayModeOptions = computed<
    Array<{
        id: TDocumentBookmarkDisplayMode;
        title: string;
        icon: string;
    }>
>(() => [
    {
        id: 'top-level',
        title: t('bookmarks.topLevelOnly'),
        icon: 'i-ph-rows',
    },
    {
        id: 'all-expanded',
        title: t('bookmarks.expandAll'),
        icon: 'i-ph-tree-view',
    },
    {
        id: 'current-expanded',
        title: t('bookmarks.expandCurrentPath'),
        icon: 'i-ph-crosshair-simple',
    },
]);
</script>

<style scoped>
/* Each group keeps its intrinsic width. A sidebar too narrow for both groups
   wraps the actions onto a second row, pinned to the inline end. */
.document-bookmarks-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm) var(--app-space-3xl);
    padding: 0 var(--app-space-sm) var(--app-space-3xl);
    border-bottom: 1px solid var(--app-sidebar-border);
}

.document-bookmarks-toolbar__display,
.document-bookmarks-toolbar__actions {
    display: inline-flex;
    flex: none;
    align-items: center;
    gap: var(--app-space-sm);
}

.document-bookmarks-toolbar__actions {
    margin-inline-start: auto;
}

.document-bookmarks-toolbar__slot {
    display: inline-flex;
}

.document-bookmarks-toolbar__slot.is-reserved {
    visibility: hidden;
}

.document-bookmarks-toolbar__button {
    flex: 0 0 auto;
    min-inline-size: var(--app-control-height-sm);
    min-block-size: var(--app-control-height-sm);
    justify-content: center;
    border-radius: var(--app-control-radius);
}

.document-bookmarks-toolbar__button.is-active {
    background: var(--app-control-active-bg);
    border-color: var(--app-control-active-border);
    color: var(--app-primary);
}

@media (pointer: coarse) {
    .document-bookmarks-toolbar__button {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }
}

@media (forced-colors: active) {
    .document-bookmarks-toolbar__button.is-active {
        outline: var(--app-drop-indicator-height) solid Highlight;
        outline-offset: calc(-1 * var(--app-drop-indicator-height));
    }
}
</style>
