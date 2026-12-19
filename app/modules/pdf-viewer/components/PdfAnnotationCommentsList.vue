<template>
    <div class="notes-list-section">
        <div class="notes-list-header">
            <AppSearchInput
                ref="searchInputRef"
                v-model="query"
                type="search"
                class="notes-search"
                color="neutral"
                size="md"
                :aria-label="t('annotations.searchAnnotations')"
                :placeholder="t('sidebar.searchAnnotations')"
                @keydown.stop
                @keyup.stop
            />
            <span
                v-show="comments.length > 0 || normalizedQuery"
                class="notes-count"
                role="status"
                >({{ filteredComments.length }})</span
            >
        </div>

        <div
            v-if="incompleteInventory"
            class="notes-inventory-notice"
            data-testid="annotation-inventory-incomplete"
            role="status"
            aria-live="polite"
        >
            <AppIcon
                class="notes-inventory-notice-icon"
                name="i-ph-warning-circle"
                aria-hidden="true"
            />
            <span class="notes-inventory-notice-body">
                <span class="notes-inventory-notice-title">{{ t('annotations.inventoryIncompleteTitle') }}</span>
                <span
                    v-for="detail in inventoryNoticeDetails"
                    :key="detail"
                    class="notes-inventory-notice-detail"
                    >{{ detail }}</span
                >
            </span>
        </div>

        <div
            v-bind="commentsContainerProps"
            class="notes-list app-scrollbar"
        >
            <div v-bind="commentsWrapperProps">
                <div
                    v-for="row in mountedCommentRows"
                    :key="row.id"
                    class="note-item"
                    :data-annotation-id="row.id"
                    :data-annotation-kind="row.comment.annotationKind"
                    :class="{ 'is-active': activeCommentStableKey === row.id }"
                    :style="row.style"
                >
                    <button
                        type="button"
                        class="note-item-content"
                        :aria-pressed="activeCommentStableKey === row.id"
                        @click="focusComment(row.comment)"
                        @dblclick.prevent.stop="openComment(row.comment)"
                        @keydown.enter.stop.prevent="openComment(row.comment)"
                    >
                        <span class="note-item-top">
                            <span class="note-item-page">
                                <template
                                    v-for="(part, index) in row.pageParts"
                                    :key="`page-${row.comment.stableKey}-${index}`"
                                >
                                    <span v-if="!part.match">{{ part.text }}</span>
                                    <mark
                                        v-else
                                        class="note-match"
                                        >{{ part.text }}</mark
                                    >
                                </template>
                            </span>
                            <span class="note-item-type">
                                <AppIcon
                                    v-if="row.isStamp"
                                    name="i-ph-image"
                                    aria-hidden="true"
                                />
                                <template
                                    v-for="(part, index) in row.typeParts"
                                    :key="`type-${row.comment.stableKey}-${index}`"
                                >
                                    <span v-if="!part.match">{{ part.text }}</span>
                                    <mark
                                        v-else
                                        class="note-match"
                                        >{{ part.text }}</mark
                                    >
                                </template>
                            </span>
                            <span
                                v-if="row.chipClass"
                                class="note-item-color-chip"
                                :class="row.chipClass"
                                :style="row.chipStyle"
                                :aria-label="row.chipAriaLabel"
                            />
                        </span>
                        <span
                            v-if="row.showShapeStyle"
                            class="note-item-shape-style"
                            :aria-label="row.shapeStyleAriaLabel"
                        >
                            <span
                                class="note-item-shape-stroke"
                                :style="row.shapeStrokeStyle"
                                aria-hidden="true"
                            />
                            <span
                                v-if="row.hasShapeFill"
                                class="note-item-shape-fill"
                                :style="row.shapeFillStyle"
                                aria-hidden="true"
                            />
                            <AppTooltip
                                :text="row.shapeStyleText"
                                usefulness="overflow"
                            >
                                <span class="note-item-shape-style-text">
                                    <template
                                        v-for="(part, index) in row.shapeStyleParts"
                                        :key="`style-${row.comment.stableKey}-${index}`"
                                    >
                                        <span v-if="!part.match">{{ part.text }}</span>
                                        <mark
                                            v-else
                                            class="note-match"
                                            >{{ part.text }}</mark
                                        >
                                    </template>
                                </span>
                            </AppTooltip>
                        </span>
                        <AppTooltip
                            v-else
                            :text="row.previewText"
                            usefulness="overflow"
                        >
                            <span
                                class="note-item-text"
                                dir="auto"
                            >
                                <span
                                    :class="row.previewClass"
                                    :style="row.previewStyle"
                                >
                                    <template
                                        v-for="(part, index) in row.previewParts"
                                        :key="`text-${row.comment.stableKey}-${index}`"
                                    >
                                        <span v-if="!part.match">{{ part.text }}</span>
                                        <mark
                                            v-else
                                            class="note-match"
                                            >{{ part.text }}</mark
                                        >
                                    </template>
                                </span>
                            </span>
                        </AppTooltip>
                        <AppTooltip
                            :text="row.metaText"
                            usefulness="overflow"
                        >
                            <span class="note-item-meta">
                                <span>
                                    <template
                                        v-for="(part, index) in row.authorParts"
                                        :key="`author-${row.comment.stableKey}-${index}`"
                                    >
                                        <span v-if="!part.match">{{ part.text }}</span>
                                        <mark
                                            v-else
                                            class="note-match"
                                            >{{ part.text }}</mark
                                        >
                                    </template>
                                </span>
                                <span v-if="row.timeLabel">{{ row.timeLabel }}</span>
                            </span>
                        </AppTooltip>
                        <span
                            v-if="row.replies.length"
                            class="note-item-replies"
                            data-testid="annotation-note-replies"
                        >
                            <span
                                v-for="reply in row.replies"
                                :key="reply.key"
                                class="note-item-reply"
                                data-testid="annotation-note-reply"
                            >
                                <AppTooltip
                                    :text="reply.author"
                                    usefulness="overflow"
                                >
                                    <span
                                        class="note-item-reply-author"
                                        dir="auto"
                                    >
                                        {{ reply.author }}
                                    </span>
                                </AppTooltip>
                                <AppTooltip
                                    :text="reply.text"
                                    usefulness="overflow"
                                >
                                    <span
                                        class="note-item-reply-text"
                                        dir="auto"
                                    >
                                        <template
                                            v-for="(part, index) in reply.parts"
                                            :key="index"
                                        >
                                            <span v-if="!part.match">{{ part.text }}</span>
                                            <mark
                                                v-else
                                                class="note-match"
                                                >{{ part.text }}</mark
                                            >
                                        </template>
                                    </span>
                                </AppTooltip>
                            </span>
                        </span>
                    </button>
                    <button
                        v-if="!row.comment.readOnly"
                        type="button"
                        class="note-item-delete"
                        :aria-label="t('annotations.delete')"
                        @click="emit('delete-comment', row.comment)"
                        @dblclick.stop.prevent
                    >
                        <AppIcon name="i-ph-trash" />
                    </button>
                </div>
            </div>

            <DocumentPanelEmptyState
                v-if="showEmptyState"
                icon="i-ph-note"
                :title="normalizedQuery ? t('annotations.noMatchingAnnotations') : t('annotations.noAnnotationsFound')"
                :description="normalizedQuery || incompleteInventory ? '' : t('annotations.noAnnotationsHint')"
            >
                <template
                    v-if="normalizedQuery"
                    #action
                >
                    <AppButton
                        type="button"
                        class="notes-empty-clear-search"
                        color="neutral"
                        variant="outline"
                        size="sm"
                        @click="clearSearch"
                    >
                        {{ t('search.clearSearchLabel') }}
                    </AppButton>
                </template>
            </DocumentPanelEmptyState>
            <div
                v-else-if="showLoadingState"
                class="notes-loading-state"
                aria-hidden="true"
            >
                <span />
                <span />
                <span />
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import { isFiniteNumber } from '@contracts/runtimeGuards';
import { clamp } from 'es-toolkit/math';
import { useResizeObserver } from '@vueuse/core';
import type { IAnnotationCommentSummary, IAnnotationInventoryCompleteness, TAnnotationCommentsStatus } from '@app/types/annotations';
import DocumentPanelEmptyState from '@app/components/document-viewer/DocumentPanelEmptyState.vue';
import { annotationIdForSummary } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationSummaryIdentity';
import { resolveAnnotationCommentRowMetrics } from '@app/modules/pdf-viewer/engine/pdfAnnotationCommentRowMetrics';
import {
    getAnnotationCommentDisplayTimestamp,
    getAnnotationCommentPreviewText,
    matchesCommentQuery,
    splitByQueryMatches,
} from '@app/utils/pdfAnnotationComments';
import { isNoteEligibleComment } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
import { annotationKindLabelFromSubtype, isTextMarkupSubtype } from '@app/services/pdf/annotationSubtype';
import AppSearchInput from '@app/components/AppSearchInput.vue';

interface IProps {
    comments: IAnnotationCommentSummary[];
    status: TAnnotationCommentsStatus;
    inventory?: IAnnotationInventoryCompleteness | null | undefined;
    activeCommentStableKey?: string | null | undefined;
    authorName?: string | null | undefined;
}

const { t, locale } = useTypedI18n();

const {
    activeCommentStableKey: activeCommentStableKeyProp = undefined,
    authorName: authorNameProp = undefined,
    comments,
    inventory = null,
    status,
} = defineProps<IProps>();

const emit = defineEmits<{
    'focus-comment': [comment: IAnnotationCommentSummary];
    'open-note': [comment: IAnnotationCommentSummary];
    'edit-text-box': [comment: IAnnotationCommentSummary];
    'delete-comment': [comment: IAnnotationCommentSummary];
}>();

const query = ref('');
const searchInputRef = useTemplateRef<{ focus: () => void }>('searchInputRef');

// Dates read in the app's selected language, and follow a language switch.
const timeFormatter = computed(
    () =>
        new Intl.DateTimeFormat(locale.value, {
            dateStyle: 'medium',
            timeStyle: 'short',
        }),
);

const authorName = computed(() => authorNameProp ?? null);
const activeCommentStableKey = computed(() => activeCommentStableKeyProp ?? null);
const normalizedQuery = computed(() => query.value.trim().toLowerCase());

// Comments arrive already sorted by compareAnnotationCommentSummaries from createPdfDocumentAnnotations.
const filteredComments = computed(() => {
    if (!normalizedQuery.value) {
        return comments;
    }
    return comments.filter(
        (comment) =>
            matchesCommentQuery(comment, normalizedQuery.value, comment.source === 'editor' ? authorName.value : null) ||
            [commentTypeLabel(comment), pageLabel(comment), annotationPreview(comment)].some((label) =>
                label.toLowerCase().includes(normalizedQuery.value),
            ),
    );
});

// One authoritative scaled source for the row: the virtual stride, the rendered
// row box and therefore the scroll offsets all come out of these metrics, so a
// non-default UI scale can no longer make them disagree (rows overlapped by
// ~11 px at 0.9 and gapped by ~11 px at 1.1 while the stride was hardcoded).
const { rootFontSizePx } = useRootFontSize();
const rowMetrics = computed(() => resolveAnnotationCommentRowMetrics(rootFontSizePx.value));
const replyStatusLabels = computed<Record<string, string>>(() => ({
    'Review:Accepted': t('annotations.replyStatus.accepted'),
    'Review:Rejected': t('annotations.replyStatus.rejected'),
    'Review:Cancelled': t('annotations.replyStatus.cancelled'),
    'Review:Completed': t('annotations.replyStatus.completed'),
    'Review:None': t('annotations.replyStatus.none'),
    'Marked:Marked': t('annotations.replyStatus.marked'),
    'Marked:Unmarked': t('annotations.replyStatus.unmarked'),
}));
function replyDisplayText(reply: NonNullable<IAnnotationCommentSummary['replies']>[number]) {
    const status = replyStatusLabels.value[`${reply.stateModel ?? ''}:${reply.state ?? ''}`] ?? reply.state;
    return [status, reply.contents].filter(Boolean).join('\n');
}
function replyAuthorLabel(reply: NonNullable<IAnnotationCommentSummary['replies']>[number]) {
    return reply.author?.trim() || t('annotations.unknownAuthor');
}

// Reply cards wrap by the list's width, the UI scale and their text, so a
// measured card height is valid only for the layout it was measured in. The
// key names that layout; a row whose key changed falls back to the estimate
// until it is measured again.
const listContentWidthPx = ref(0);
const replyLayoutKeys = computed(() => {
    const keys = new Map<string, string>();
    for (const comment of comments) {
        if (comment.replies?.length) {
            keys.set(
                annotationIdForSummary(comment),
                JSON.stringify([
                    listContentWidthPx.value,
                    rootFontSizePx.value,
                    comment.replies.map((reply) => [replyAuthorLabel(reply), replyDisplayText(reply)]),
                ]),
            );
        }
    }
    return keys;
});
const measuredReplyRows = shallowReactive(new Map<string, { layoutKey: string; heightPx: number }>());

function measuredRowHeightPx(comment: IAnnotationCommentSummary) {
    if (!comment.replies?.length) {
        return null;
    }
    const id = annotationIdForSummary(comment);
    const measured = measuredReplyRows.get(id);
    return measured && measured.layoutKey === replyLayoutKeys.value.get(id) ? measured.heightPx : null;
}

// Row strides are resolved once per list, scale, label or measurement change;
// scrolling reads them from the shared row geometry. Rows without replies
// share the base stride.
const commentRowStrides = computed(() => {
    const baseStridePx = rowMetrics.value.rowStridePx;
    return filteredComments.value.map((comment) =>
        comment.replies?.length
            ? resolveAnnotationCommentRowMetrics(
                  rootFontSizePx.value,
                  comment.replies.map((reply) => ({ contents: replyDisplayText(reply) })),
                  measuredRowHeightPx(comment),
              ).rowStridePx
            : baseStridePx,
    );
});

const {
    rows: virtualComments,
    geometry: commentRowGeometry,
    containerProps: commentsContainerProps,
    wrapperProps: commentsWrapperProps,
} = useVirtualRows(filteredComments, { rowHeights: commentRowStrides }, 6);

const mountedCommentRows = computed(() =>
    virtualComments.value.map(({ data: comment, index }) => {
        const id = annotationIdForSummary(comment);
        const chipKind = inlineChipKind(comment);
        const markupKind = textMarkupKind(comment);
        const showShapeStyle = hasShapeStylePreview(comment);
        const shapeFillVisible = showShapeStyle && hasShapeFill(comment);
        return {
            comment,
            id,
            style: {
                height: `${commentRowGeometry.value.heightOf(index) - rowMetrics.value.rowGapPx}px`,
                marginBottom: `${rowMetrics.value.rowGapPx}px`,
            },
            pageParts: highlightTextParts(pageLabel(comment)),
            isStamp: isStampSubtype(normalizedSubtype(comment)),
            typeParts: highlightTextParts(commentTypeLabel(comment)),
            chipClass: chipKind ? `note-item-color-chip--${chipKind}` : null,
            chipStyle: chipKind ? inlineChipStyle(comment) : undefined,
            chipAriaLabel: chipKind ? inlineChipAriaLabel(comment) : undefined,
            showShapeStyle,
            shapeStyleAriaLabel: showShapeStyle ? shapeStyleAriaLabel(comment) : undefined,
            shapeStrokeStyle: showShapeStyle ? shapeStrokeStyle(comment) : undefined,
            hasShapeFill: shapeFillVisible,
            shapeFillStyle: shapeFillVisible
                ? {
                      backgroundColor: comment.fillColor ?? undefined,
                      opacity: shapeOpacity(comment),
                  }
                : undefined,
            shapeStyleText: showShapeStyle ? shapeStyleLabel(comment) : '',
            shapeStyleParts: showShapeStyle ? highlightTextParts(shapeStyleLabel(comment)) : [],
            previewClass: !showShapeStyle && markupKind ? `note-item-text-mark note-item-text-mark--${markupKind}` : null,
            previewStyle: !showShapeStyle && markupKind ? textMarkupStyle(comment) : undefined,
            previewText: showShapeStyle ? '' : annotationPreview(comment),
            previewParts: showShapeStyle ? [] : highlightTextParts(annotationPreview(comment)),
            metaText: [authorLabel(comment), commentTimeLabel(comment)].filter(Boolean).join(' · '),
            authorParts: highlightTextParts(authorLabel(comment)),
            timeLabel: commentTimeLabel(comment),
            replies: (comment.replies ?? []).map((reply, replyIndex) => ({
                key: `${comment.stableKey}-reply-${replyIndex}`,
                author: replyAuthorLabel(reply),
                text: replyDisplayText(reply),
                parts: highlightTextParts(replyDisplayText(reply)),
            })),
        };
    }),
);

// A scale change moves the stride, and the container scrolls in pixels, so the
// same `scrollTop` addresses a different comment afterwards. Re-express the
// offset in the new stride first so the user keeps looking at the same row.
// Then re-read that offset into the row window with `onScroll`, since a
// programmatic scroll reports its event only later. Post-flush, because
// the scaled offset can exceed the scrollable extent until the taller spacer has
// actually been laid out.
watch(
    () => rowMetrics.value.rowStridePx,
    (nextStridePx, previousStridePx) => {
        const container = commentsContainerProps.ref.value;
        if (container && previousStridePx > 0) {
            // Whole pixels, like the stride itself: the sub-pixel remainder would
            // only re-round on the next rescale anyway.
            container.scrollTop = Math.round(container.scrollTop * (nextStridePx / previousStridePx));
        }

        commentsContainerProps.onScroll();
    },
    { flush: 'post' },
);

function readPx(value: string) {
    return Number.parseFloat(value) || 0;
}

/**
 * Reads how tall each rendered row with replies has to be. The reply block
 * keeps its natural height inside the clipped row, so its bottom edge plus the
 * row's bottom padding and border is the height the row needs, whatever height
 * the row is drawn at now.
 */
function measureReplyRows() {
    const container = commentsContainerProps.ref.value;
    if (!container) {
        return;
    }
    const layoutKeys = replyLayoutKeys.value;
    for (const id of measuredReplyRows.keys()) {
        if (!layoutKeys.has(id)) {
            measuredReplyRows.delete(id);
        }
    }
    for (const row of container.querySelectorAll<HTMLElement>('.note-item[data-annotation-id]')) {
        const id = row.dataset.annotationId ?? '';
        const layoutKey = layoutKeys.get(id);
        const replies = row.querySelector<HTMLElement>('.note-item-replies');
        if (!layoutKey || !replies) {
            continue;
        }
        const rowRect = row.getBoundingClientRect();
        if (rowRect.width <= 0 || rowRect.height <= 0) {
            continue;
        }
        const style = getComputedStyle(row);
        const heightPx = Math.ceil(
            replies.getBoundingClientRect().bottom - rowRect.top + readPx(style.paddingBottom) + readPx(style.borderBottomWidth),
        );
        const previous = measuredReplyRows.get(id);
        if (heightPx > 0 && (previous?.layoutKey !== layoutKey || previous.heightPx !== heightPx)) {
            measuredReplyRows.set(id, {
                layoutKey,
                heightPx,
            });
        }
    }
}

useResizeObserver(commentsContainerProps.ref, () => {
    listContentWidthPx.value = commentsContainerProps.ref.value?.clientWidth ?? 0;
});
// The first render mounts rows, a later render can change a reply card's text
// or mount new rows, and a width change rewraps the rows already mounted
// without rendering them again.
onMounted(measureReplyRows);
watch([mountedCommentRows, listContentWidthPx], measureReplyRows, { flush: 'post' });

// A new query is a new list. The old offset would open it partway down and
// hide its first matches.
watch(normalizedQuery, () => {
    const container = commentsContainerProps.ref.value;
    if (container) {
        container.scrollTop = 0;
    }
    commentsContainerProps.onScroll();
});

const showLoadingState = computed(() => status === 'loading' && filteredComments.value.length === 0);
const showEmptyState = computed(() => status === 'ready' && filteredComments.value.length === 0);
// A background inventory that stopped short leaves annotations off this list
// with no other signal, so the notice sits beside the loading and empty states
// rather than replacing them.
const incompleteInventory = computed(() => (inventory && !inventory.complete ? inventory : null));
const inventoryNoticeDetails = computed(() => {
    const completeness = incompleteInventory.value;
    if (!completeness) {
        return [];
    }

    const details: string[] = [];
    if (completeness.omissions.includes('document-parse-failure')) {
        details.push(t('annotations.inventoryIncompleteDocumentParseFailure'));
    }
    if (completeness.omissions.includes('page-parse-failure')) {
        details.push(t('annotations.inventoryIncompleteUnreadablePages'));
    }
    if (completeness.omissions.includes('page-cap') || completeness.omissions.includes('record-cap')) {
        details.push(t('annotations.inventoryIncompleteScanLimit'));
    }
    return details;
});

function clearSearch() {
    query.value = '';
    searchInputRef.value?.focus();
}

function commentTypeLabel(comment: IAnnotationCommentSummary) {
    if (comment.annotationKind === 'text-box') {
        return t('annotations.text');
    }
    const kind = comment.kindLabel?.trim();
    if (kind) {
        return kind;
    }

    return t(annotationKindLabelFromSubtype(comment.subtype).key);
}

function annotationPreview(comment: IAnnotationCommentSummary) {
    const text = getAnnotationCommentPreviewText(comment);
    if (!text) {
        if (comment.annotationKind === 'placed-image' || isStampSubtype(normalizedSubtype(comment))) {
            return t('annotations.imageLabel');
        }
        return isNoteEligibleComment(comment) ? t('annotations.emptyNote') : t('annotations.emptyAnnotation');
    }

    return text;
}

function hasShapeFill(comment: IAnnotationCommentSummary) {
    return Boolean(comment.fillColor && comment.fillColor !== 'transparent');
}

function hasShapeStylePreview(comment: IAnnotationCommentSummary) {
    return (
        comment.source === 'shape' &&
        !getAnnotationCommentPreviewText(comment) &&
        (Boolean(comment.color) || isFiniteNumber(comment.strokeWidth) || hasShapeFill(comment))
    );
}

function formatShapeStrokeWidth(comment: IAnnotationCommentSummary) {
    if (!isFiniteNumber(comment.strokeWidth)) {
        return '';
    }

    return Number(comment.strokeWidth.toFixed(1)).toString();
}

function shapeStyleLabel(comment: IAnnotationCommentSummary) {
    const strokeWidth = formatShapeStrokeWidth(comment);
    if (strokeWidth) {
        return `${t('annotations.stroke')} ${strokeWidth} pt`;
    }

    if (hasShapeFill(comment)) {
        return t('annotationProperties.fill');
    }

    return t('annotations.stroke');
}

function shapeStyleAriaLabel(comment: IAnnotationCommentSummary) {
    const parts: string[] = [];
    if (comment.color) {
        parts.push(`${t('annotations.stroke')} ${comment.color}`);
    }
    if (hasShapeFill(comment)) {
        parts.push(`${t('annotationProperties.fill')} ${comment.fillColor ?? ''}`);
    }
    const strokeWidth = formatShapeStrokeWidth(comment);
    if (strokeWidth) {
        parts.push(shapeStyleLabel(comment));
    }

    return parts.join(', ');
}

function shapeOpacity(comment: IAnnotationCommentSummary) {
    if (!isFiniteNumber(comment.opacity)) {
        return '1';
    }

    return clamp(comment.opacity, 0, 1).toString();
}

function shapePreviewColor(comment: IAnnotationCommentSummary) {
    return comment.color ?? comment.fillColor ?? 'currentColor';
}

function shapeStrokeStyle(comment: IAnnotationCommentSummary) {
    return {
        '--note-item-shape-color': shapePreviewColor(comment),
        '--note-item-shape-opacity': shapeOpacity(comment),
        '--note-item-shape-stroke-width': `${formatShapeStrokeWidth(comment) || '1'}px`,
    };
}

function normalizedSubtype(comment: IAnnotationCommentSummary) {
    return (comment.subtype ?? '').trim().toLowerCase();
}

function isStampSubtype(subtype: string) {
    return subtype === 'stamp';
}

function hasUserPreviewText(comment: IAnnotationCommentSummary) {
    return Boolean(getAnnotationCommentPreviewText(comment));
}

function textMarkupKind(comment: IAnnotationCommentSummary) {
    if (!comment.color || !hasUserPreviewText(comment)) {
        return null;
    }

    const subtype = normalizedSubtype(comment);
    if (!isTextMarkupSubtype(subtype)) {
        return null;
    }

    if (subtype === 'underline') {
        return 'underline';
    }
    if (subtype === 'strikeout') {
        return 'strikeout';
    }
    if (subtype === 'squiggly') {
        return 'squiggly';
    }
    return 'highlight';
}

function textMarkupStyle(comment: IAnnotationCommentSummary) {
    return { '--note-item-marker-color': comment.color ?? 'currentcolor' };
}

function inlineChipKind(comment: IAnnotationCommentSummary) {
    return comment.color && !isStampSubtype(normalizedSubtype(comment)) ? 'solid' : null;
}

function inlineChipStyle(comment: IAnnotationCommentSummary) {
    return { '--note-item-chip-color': comment.color ?? 'currentcolor' };
}

function inlineChipAriaLabel(comment: IAnnotationCommentSummary) {
    return comment.color ? `${commentTypeLabel(comment)} ${comment.color}` : commentTypeLabel(comment);
}

function authorLabel(comment: IAnnotationCommentSummary) {
    const commentAuthor = comment.author?.trim();
    if (commentAuthor) {
        return commentAuthor;
    }
    const configuredAuthor = comment.source === 'editor' ? authorName.value?.trim() : null;
    return configuredAuthor && configuredAuthor.length > 0 ? configuredAuthor : t('annotations.unknownAuthor');
}

function pageLabel(comment: IAnnotationCommentSummary) {
    return `${t('annotations.page')} ${comment.pageNumber}`;
}

function highlightTextParts(text: string) {
    return splitByQueryMatches(text, normalizedQuery.value);
}

function formatTime(timestamp: number) {
    return timeFormatter.value.format(timestamp);
}

function commentTimeLabel(comment: IAnnotationCommentSummary) {
    const timestamp = getAnnotationCommentDisplayTimestamp(comment);
    return timestamp ? formatTime(timestamp) : '';
}

function focusComment(comment: IAnnotationCommentSummary) {
    emit('focus-comment', comment);
}

function openComment(comment: IAnnotationCommentSummary) {
    emit('focus-comment', comment);
    if (comment.annotationKind === 'text-box') {
        emit('edit-text-box', comment);
    } else if (isNoteEligibleComment(comment)) {
        emit('open-note', comment);
    }
}
</script>

<style scoped>
.notes-list-section {
    --app-annotation-preview-height: 4.7rem;

    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    flex: 1 1 0;
    min-height: auto;
}

.notes-list-header {
    display: flex;
    align-items: center;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-space-sm) var(--app-space-sm) var(--app-space-9xl);
    border-block-end: var(--app-hairline-height) solid var(--app-sidebar-border);
}

.notes-count {
    flex: none;
    font-size: var(--app-text-size-meta);
    font-variant-numeric: tabular-nums;
    color: var(--app-text-muted);
}

.notes-search {
    flex: 1 1 auto;
    min-inline-size: 0;
}

.notes-list {
    /* The comment list's floor once the inspector is at its own: a partial
       card that still scrolls. */
    --app-annotation-list-min-height: 2.5rem;

    flex: 1 1 0;

    /* The panel sizes the list to a whole card while it can. In a short pane
       it may show part of one, and still scrolls, rather than squeeze the
       properties inspector out. */
    min-height: var(--app-annotation-list-min-height);
    overflow: auto;
    gap: var(--app-sidebar-row-gap);
    padding-inline: var(--app-space-sm);
    scrollbar-gutter: stable;
}

.note-item {
    display: flex;
    flex-direction: row;
    align-items: stretch;
    position: relative;
    border: var(--app-hairline-height) solid transparent;
    border-block-end-color: var(--app-sidebar-border);
    background: transparent;
    color: var(--app-text-highlighted);
    text-align: start;
    padding: var(--app-sidebar-row-padding-block) var(--app-space-3xl);
    gap: var(--app-sidebar-row-gap);
    cursor: pointer;
    width: 100%;
    transition:
        background-color var(--app-transition-quick),
        border-color var(--app-transition-quick);

    /*
     * Height and bottom margin are applied inline from the virtualization
     * metrics (`pdfAnnotationCommentRowMetrics.ts`); border-box keeps the border
     * and padding inside that pixel budget so the painted stride equals the
     * virtual one.
     */
    box-sizing: border-box;
    overflow: hidden;
}

.note-item-content {
    display: flex;
    flex-direction: column;
    flex: 1 1 auto;
    min-width: 0;
    border: 0;
    background: transparent;
    color: inherit;
    text-align: start;
    padding: 0;
    gap: var(--app-sidebar-row-gap);
    cursor: pointer;
}

.note-item-content:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: var(--app-space-2xs);
    border-radius: var(--app-radius-sm);
}

.note-item:hover {
    background: var(--app-sidebar-control-hover-bg);
}

.note-item.is-active {
    background: var(--app-control-active-bg);
    border-color: transparent;
    border-radius: var(--app-control-radius);
}

.note-item.is-active::before {
    content: '';
    position: absolute;
    inset-block: 0;
    inset-inline-start: 0;
    border-inline-start: var(--app-focus-ring-width) solid var(--app-primary);
}

@media (forced-colors: active) {
    .note-item.is-active::before {
        border-color: currentcolor;
    }
}

.note-item-top {
    display: flex;
    flex-shrink: 0;
    align-items: center;
    gap: var(--app-sidebar-row-gap);
    padding-inline-end: var(--app-sidebar-action-size);
    white-space: nowrap;
    font-size: var(--app-sidebar-caption-font-size);
}

.note-item-page {
    flex-shrink: 0;
    font-weight: var(--app-font-weight-semibold);
    font-variant-numeric: tabular-nums;
    color: var(--app-primary);
}

.note-item-type {
    min-width: 0;
    color: var(--app-text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.note-item-delete {
    position: absolute;
    top: var(--app-space-sm);
    inset-inline-end: var(--app-space-sm);
    flex-shrink: 0;
    margin-inline-start: auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--app-sidebar-action-size);
    height: var(--app-sidebar-action-size);
    border: none;
    border-radius: var(--app-radius-xs);
    background: transparent;
    color: var(--app-text-muted);
    font-size: var(--app-sidebar-caption-font-size);
    cursor: pointer;
    opacity: 0;
    transition: opacity var(--app-transition-standard);
}

.note-item-delete:hover {
    background: color-mix(in srgb, var(--app-error) 15%, transparent);
    color: var(--app-error);
}

.note-item-delete:focus-visible {
    opacity: 1;
}

.note-item:hover .note-item-delete,
.note-item:focus-within .note-item-delete {
    opacity: 1;
}

@media (hover: none) {
    .note-item-delete {
        opacity: 1;
    }
}

@media (pointer: coarse) {
    /* Keep the larger Delete target beside the thread, clear of its text. */
    .note-item-delete {
        --app-sidebar-action-size: var(--app-compact-touch-target);

        position: static;
        font-size: var(--app-text-size-ui);
    }

    .note-item-top {
        padding-inline-end: 0;
    }
}

.note-item-text {
    flex-shrink: 0;
    box-sizing: content-box;
    min-height: 2lh;

    /* Keep waves inside each line box. Padding on a clamped box exposes the
       next line's glyphs beneath the ellipsis. */
    font-size: var(--app-sidebar-row-font-size);
    line-height: 1.55;
    color: var(--app-text-highlighted);
    overflow: hidden;
    text-overflow: ellipsis;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow-wrap: anywhere;
}

.note-item-shape-style {
    display: flex;
    align-items: center;
    min-width: 0;
    min-height: 2.3lh;
    flex-shrink: 0;
    font-size: var(--app-sidebar-row-font-size);
    line-height: 1.35;
    gap: var(--app-sidebar-row-gap);
    color: var(--app-text-highlighted);
}

.note-item-shape-stroke {
    flex: 0 0 2rem;
    height: clamp(0.12rem, var(--note-item-shape-stroke-width), 0.5rem);
    border-radius: var(--app-radius-xs);
    background: var(--note-item-shape-color);
    opacity: var(--note-item-shape-opacity);
}

.note-item-shape-style-text {
    min-width: 0;
    color: var(--app-text-highlighted);
    font-size: var(--app-sidebar-row-font-size);
    line-height: 1.35;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.note-item-shape-fill {
    flex: 0 0 var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-sm);
}

.note-item-color-chip {
    --note-item-chip-color: currentcolor;

    display: inline-block;
    flex: 0 0 auto;
    margin-inline-start: auto;
}

.note-item-color-chip--solid {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    border-radius: var(--app-radius-xs);
    background: var(--note-item-chip-color);
    box-shadow: inset 0 0 0 1px var(--app-border);
}

/* These samples describe colors in the document, independent of the theme. */
.note-item-color-chip,
.note-item-shape-fill,
.note-item-shape-stroke {
    forced-color-adjust: none;
}

.note-item-text-mark {
    --note-item-marker-color: currentcolor;
}

.note-item-text-mark--highlight {
    background: color-mix(in srgb, var(--note-item-marker-color) 45%, transparent);
    border-radius: var(--app-radius-xs);
    padding: 0 var(--app-space-2xs);
    box-decoration-break: clone;
}

.note-item-text-mark--underline {
    text-decoration: underline;
    text-decoration-color: var(--note-item-marker-color);
    text-decoration-thickness: 1px;
    text-underline-offset: 2px;
}

.note-item-text-mark--strikeout {
    text-decoration: line-through;
    text-decoration-color: var(--note-item-marker-color);
    text-decoration-thickness: 1px;
}

.note-item-text-mark--squiggly {
    text-decoration: underline wavy;
    text-decoration-color: var(--note-item-marker-color);

    /* Scale the wave with the preview's line box. */
    text-decoration-thickness: 0.07em;
    text-underline-offset: 0.1em;
}

.note-item-meta {
    display: flex;
    flex-shrink: 0;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-sidebar-row-gap);
    font-size: var(--app-sidebar-caption-font-size);
    color: var(--app-text-toned);
    white-space: nowrap;
}

.note-item-meta > span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.note-item-meta > span:first-child {
    flex-shrink: 0;
    max-width: 50%;
}

.note-item-replies {
    /* Keeps its natural height inside the clipped row: that height is what the
       row measures to size itself. */
    flex-shrink: 0;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-2xs);
    min-width: 0;
    padding-inline-start: var(--app-space-3xl);
    border-inline-start: var(--app-drop-indicator-height) solid var(--app-choice-selected-border);
}

.note-item-reply {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xs);
    min-width: 0;
}

.note-item-reply-author {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--app-text-toned);
    font-size: var(--app-sidebar-caption-font-size);
    font-weight: 600;
}

.note-item-reply-text {
    color: var(--app-text-highlighted);
    font-size: var(--app-sidebar-row-font-size);
    line-height: 1.4;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
}

.note-match {
    background: var(--app-document-search-result-highlight-bg);
    color: inherit;
    border-radius: var(--app-radius-xs);
    padding: 0;
}

.notes-inventory-notice {
    display: flex;
    align-items: flex-start;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-sidebar-row-padding-block) var(--app-space-xs);
    border: 1px solid color-mix(in oklab, var(--app-warning) 45%, var(--app-border) 55%);
    border-radius: var(--app-radius-xl);
    background: color-mix(in oklab, var(--app-bg) 88%, var(--app-warning) 12%);
    color: var(--app-text-toned);
    font-size: var(--app-sidebar-caption-font-size);
}

.notes-inventory-notice-icon {
    flex: 0 0 auto;
    color: var(--app-warning);
}

.notes-inventory-notice-body {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    min-width: 0;
}

.notes-inventory-notice-title {
    color: var(--app-text-highlighted);
    font-weight: 600;
}

.notes-inventory-notice-detail {
    text-wrap: pretty;
}

.notes-loading-state {
    display: flex;
    flex-direction: column;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-sidebar-row-padding-block) var(--app-space-2xs);
}

.notes-loading-state span {
    display: block;
    height: var(--app-annotation-preview-height);
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-xl);
    background: color-mix(in srgb, var(--app-bg-muted) 70%, transparent);
}
</style>
