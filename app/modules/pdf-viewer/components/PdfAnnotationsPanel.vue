<template>
    <div class="notes-panel app-scrollbar">
        <div class="annotation-tools">
            <PdfAnnotationToolbar
                :tool="tool"
                @set-tool="setTool"
            />
            <div class="annotation-tool-options">
                <AppCheckbox
                    :model-value="keepActive || keepsEveryTool"
                    color="primary"
                    size="sm"
                    :disabled="tool === 'note' || keepsEveryTool"
                    :label="t('annotations.keepActive')"
                    @update:model-value="handleKeepActiveUpdate"
                />
                <AppCheckbox
                    :model-value="penTabletMode.enabled.value"
                    color="primary"
                    size="sm"
                    :label="t('annotations.penTabletMode')"
                    :title="t('annotations.penTabletModeDescription')"
                    data-testid="annotation-pen-tablet-mode"
                    @update:model-value="handlePenTabletModeUpdate"
                />
                <div class="annotation-whiteboard-actions">
                    <AppButton
                        v-if="openNewWhiteboard"
                        type="button"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        icon="i-ph-chalkboard-simple"
                        data-testid="annotation-new-whiteboard"
                        @click="handleNewWhiteboard"
                    >
                        {{ t('menu.newWhiteboard') }}
                    </AppButton>
                    <AppButton
                        v-if="whiteboardView?.isWhiteboard.value"
                        type="button"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        icon="i-ph-plus"
                        data-testid="annotation-whiteboard-add-page"
                        @click="handleAddWhiteboardPage"
                    >
                        {{ t('annotations.addWhiteboardPage') }}
                    </AppButton>
                </div>
            </div>
        </div>

        <PdfAnnotationCommentsList
            class="annotation-comments"
            :comments="comments"
            :status="commentsStatus"
            :inventory="inventory"
            :active-comment-stable-key="activeCommentStableKey"
            :author-name="appSettings.authorName"
            @focus-comment="focusComment"
            @edit-text-box="emit('edit-text-box', $event)"
            @open-note="openNote"
            @delete-comment="deleteComment"
        />

        <section
            v-if="isVisible"
            class="annotation-properties-inline"
            :aria-label="propertiesLabel"
            data-annotation-inspector
            data-testid="annotation-inspector"
            :data-target="propertySelection.length > 0 ? 'selection' : 'defaults'"
        >
            <h3 class="annotation-properties-title">{{ propertiesLabel }}</h3>
            <div class="annotation-properties-body app-scrollbar">
                <PdfAnnotationStyleEditor
                    :tool="tool"
                    :settings="settings"
                    :selected-annotations="propertySelection"
                    :can-rotate="canRotateAnnotations"
                    :has-annotations="comments.length > 0"
                    @update-setting="emit('update-setting', $event)"
                    @update-properties="emit('update-properties', $event)"
                />
            </div>
        </section>
    </div>
</template>

<script setup lang="ts">
import type {
    IAnnotationCommentSummary,
    IAnnotationInventoryCompleteness,
    IAnnotationSettings,
    IAnnotationPropertyUpdate,
    TAnnotationCommentsStatus,
    TAnnotationTool,
} from '@app/types/annotations';
import type { AnnotationEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import PdfAnnotationCommentsList from '@app/modules/pdf-viewer/components/PdfAnnotationCommentsList.vue';
import PdfAnnotationStyleEditor from '@app/modules/pdf-viewer/components/PdfAnnotationStyleEditor.vue';
import PdfAnnotationToolbar from '@app/modules/pdf-viewer/components/PdfAnnotationToolbar.vue';
import { annotationIdForSummary } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationSummaryIdentity';
import { guardAsync } from '@app/utils/asyncGuard';

interface IProps {
    tool: TAnnotationTool;
    isVisible?: boolean | undefined;
    keepActive: boolean;
    settings: IAnnotationSettings;
    comments: IAnnotationCommentSummary[];
    commentsStatus: TAnnotationCommentsStatus;
    inventory?: IAnnotationInventoryCompleteness | null | undefined;
    selectedAnnotations?: readonly AnnotationEntity[];
    canRotateAnnotations?: ((delta: -90 | 90) => boolean) | undefined;
}

const { settings: appSettings } = useSettings();
const penTabletMode = usePenTabletMode();
const { openNewWhiteboard, view: whiteboardView } = useWhiteboardCommands();
// Pen tablet mode and whiteboards keep every tool on, whatever the preference says.
const keepsEveryTool = computed(() => penTabletMode.enabled.value || whiteboardView?.isWhiteboard.value === true);
const { t } = useTypedI18n();

const {
    keepActive,
    isVisible = true,
    tool,
    settings,
    comments,
    commentsStatus,
    inventory = null,
    selectedAnnotations = [],
    canRotateAnnotations = undefined,
} = defineProps<IProps>();
const propertySelection = computed(() => (tool === 'select' || tool === 'none' ? selectedAnnotations : []));
const propertiesLabel = computed(() =>
    propertySelection.value.length > 0 ? t('annotations.selectedProperties') : t('annotations.toolDefaults'),
);
const activeCommentStableKey = computed(() => {
    const selectedId = selectedAnnotations[0]?.identity.id;
    const comment = selectedId ? comments.find((comment) => comment.appAnnotationId === selectedId) : undefined;
    return comment ? annotationIdForSummary(comment) : undefined;
});

const emit = defineEmits<{
    'set-tool': [tool: TAnnotationTool];
    'update-properties': [updates: IAnnotationPropertyUpdate];
    'update:keep-active': [value: boolean];
    'update-setting': [
        payload: {
            key: keyof IAnnotationSettings;
            value: IAnnotationSettings[keyof IAnnotationSettings];
        },
    ];
    'focus-comment': [comment: IAnnotationCommentSummary];
    'edit-text-box': [comment: IAnnotationCommentSummary];
    'open-note': [comment: IAnnotationCommentSummary];
    'delete-comment': [comment: IAnnotationCommentSummary];
}>();

function handleKeepActiveUpdate(value: boolean | 'indeterminate') {
    if (value === 'indeterminate' || value === keepActive) {
        return;
    }
    emit('update:keep-active', value);
}

function handlePenTabletModeUpdate(value: boolean | 'indeterminate') {
    if (value !== 'indeterminate') {
        penTabletMode.setEnabled(value);
    }
}

function handleNewWhiteboard() {
    if (openNewWhiteboard) {
        guardAsync(openNewWhiteboard(), {
            category: 'user-visible-operation',
            scope: 'annotations',
            message: 'Failed to open a new whiteboard',
        });
    }
}

function handleAddWhiteboardPage() {
    if (whiteboardView) {
        guardAsync(whiteboardView.addPage(), {
            category: 'user-visible-operation',
            scope: 'annotations',
            message: 'Failed to add a whiteboard page',
        });
    }
}

function setTool(nextTool: TAnnotationTool) {
    emit('set-tool', nextTool);
}

function focusComment(comment: IAnnotationCommentSummary) {
    emit('focus-comment', comment);
}

function openNote(comment: IAnnotationCommentSummary) {
    emit('open-note', comment);
}

function deleteComment(comment: IAnnotationCommentSummary) {
    emit('delete-comment', comment);
}
</script>

<style scoped>
.notes-panel {
    --app-annotation-inspector-height: 15.25rem;

    /* The inspector's floor in a short pane: its rule, padding, title and one
       control row. Below it the annotations panel scrolls instead. */
    --app-annotation-inspector-head-height: calc(
        var(--app-divider-width) + var(--app-sidebar-content-padding) + var(--app-sidebar-caption-font-size) * 1.5
    );
    --app-annotation-inspector-row-height: calc(var(--app-sidebar-row-gap) + var(--app-space-sm) * 2 + var(--app-control-height-sm));
    --app-annotation-inspector-min-height: calc(var(--app-annotation-inspector-head-height) + var(--app-annotation-inspector-row-height));

    /* What the tool picker, the list header and one comment card need above
       the inspector. The inspector yields this much of a short pane first. */
    --app-annotation-list-reserve-height: 18rem;

    display: flex;
    flex-direction: column;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-sidebar-content-padding);
    min-height: 0;
    height: 100%;

    /* Below the list's and the inspector's combined floors the panel scrolls,
       so neither is squeezed to nothing. The inspector is then at its floor
       and pinned at the bottom; focus scrolling keeps rows above it. */
    overflow: hidden auto;
    scroll-padding-block-end: calc(var(--app-annotation-inspector-min-height) + var(--app-sidebar-content-padding));
    box-sizing: border-box;
    position: relative;
}

.annotation-tools {
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    gap: var(--app-sidebar-row-gap);
    padding-block-end: var(--app-space-sm);
}

.annotation-tool-options {
    --app-checkbox-label-size: var(--app-sidebar-row-font-size);

    display: flex;
    flex-direction: column;
    align-items: flex-start;
    min-height: var(--app-control-height-xs);
    padding-inline: var(--app-sidebar-content-padding);
}

.annotation-whiteboard-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-xs);
    margin-inline-start: calc(-1 * var(--app-space-sm));
}

html[data-shell-layout='compact'] .annotation-tool-options {
    display: none;
}

.annotation-properties-inline {
    /* The tallest editor's height, or half the panel in a short window. In a
       shorter one the inspector yields first, so the list keeps a whole card,
       down to one control row; then the list shrinks to its floor, and only
       below both floors does the panel scroll. While it scrolls, the inspector
       stays pinned at the bottom and the tools and list move above it. */
    flex: 0 1 max(0px, min(var(--app-annotation-inspector-height), 50%, 100% - var(--app-annotation-list-reserve-height)));
    position: sticky;
    bottom: 0;
    display: flex;
    flex-direction: column;
    min-height: var(--app-annotation-inspector-min-height);
    background: var(--app-sidebar-bg);
    gap: var(--app-sidebar-row-gap);
    padding-top: var(--app-sidebar-row-padding-inline);
    border-top: var(--app-hairline-height) solid var(--app-sidebar-border);
    overflow: hidden;
}

/* Keep the inspector the same size when a comment is selected. Otherwise
   it can cover the clicked row between the two clicks that open a note. */
.annotation-properties-body {
    flex: 1 1 0;
    min-height: 0;
    overflow: auto;
    padding: var(--app-space-sm);
}

.annotation-properties-title {
    flex: 0 0 auto;
    margin: 0;
    padding-inline: var(--app-space-sm);
    color: var(--app-text);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    line-height: 1.3;
    overflow-wrap: anywhere;
}

/* On a rotated phone the touch palette and pinned inspector would cover
   nearly the whole list. Let comments use the full height alongside both. */
@media (orientation: landscape) and (width >= 30rem) {
    html[data-shell-layout='compact'] .notes-panel {
        display: grid;
        grid-template:
            'tools comments' auto
            'properties comments' minmax(var(--app-annotation-inspector-min-height), 1fr) / min(42%, 22rem) minmax(0, 1fr);
        column-gap: var(--app-sidebar-row-padding-inline);
        scroll-padding-block-end: var(--app-sidebar-content-padding);
    }

    html[data-shell-layout='compact'] .annotation-tools {
        grid-area: tools;
        min-inline-size: 0;
    }

    html[data-shell-layout='compact'] .annotation-comments {
        grid-area: comments;
        min-inline-size: 0;
        padding-inline-start: var(--app-sidebar-row-padding-inline);
        border-inline-start: var(--app-hairline-height) solid var(--app-sidebar-border);
    }

    html[data-shell-layout='compact'] .annotation-properties-inline {
        grid-area: properties;
        min-inline-size: 0;
        position: static;
    }
}

@media (pointer: coarse) {
    .annotation-tool-options {
        --app-checkbox-label-display: flex;
        --app-checkbox-label-min-height: var(--app-compact-touch-target);
        --app-checkbox-container-height: var(--app-compact-touch-target);
    }

    .annotation-properties-inline {
        --app-annotation-action-size: var(--app-compact-touch-target);
        --app-annotation-color-control-size: var(--app-compact-touch-target);
    }
}
</style>
