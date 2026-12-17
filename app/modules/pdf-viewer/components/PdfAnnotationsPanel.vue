<template>
    <div class="notes-panel app-scrollbar">
        <div class="annotation-tools">
            <PdfAnnotationToolbar
                :tool="tool"
                @set-tool="setTool"
            />
            <div class="annotation-tool-options">
                <AppCheckbox
                    :model-value="keepActive"
                    color="neutral"
                    size="xs"
                    :disabled="tool === 'note'"
                    :label="t('annotations.keepActive')"
                    @update:model-value="handleKeepActiveUpdate"
                />
            </div>
        </div>

        <PdfAnnotationCommentsList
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
    /* The inspector's floor in a short pane: its rule, padding, title and one
       control row. Below it the annotations panel scrolls instead. */
    --app-annotation-inspector-head-height: calc(
        var(--app-divider-width) + var(--app-sidebar-content-padding) + var(--app-sidebar-caption-font-size) * 1.5
    );
    --app-annotation-inspector-row-height: calc(var(--app-sidebar-row-gap) + var(--app-space-sm) * 2 + var(--app-control-height-sm));
    --app-annotation-inspector-min-height: calc(var(--app-annotation-inspector-head-height) + var(--app-annotation-inspector-row-height));

    /* What the tool picker, the list header and one comment card need above
       the inspector. The inspector yields this much of a short pane first. */
    --app-annotation-list-reserve-height: 17rem;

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
    padding-bottom: var(--app-sidebar-content-padding);
    border-bottom: 1px solid var(--app-border);
}

.annotation-tool-options {
    display: flex;
    align-items: center;
    min-height: var(--app-control-height-xs);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .annotation-tool-options {
        display: none;
    }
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
    padding-top: var(--app-sidebar-content-padding);
    border-top: 1px solid var(--app-border);
    overflow: hidden;
}

.annotation-properties-body {
    flex: 1 1 0;
    min-height: 0;
    overflow: auto;
    padding: var(--app-space-sm);
}

.annotation-properties-title {
    flex: 0 0 auto;
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-sidebar-caption-font-size);
    font-weight: 600;
}
</style>
