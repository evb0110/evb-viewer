<template>
    <section
        ref="reviewSection"
        class="review"
        :aria-label="t('textReview.title')"
        data-testid="text-review"
        @pointerdown="handlePanelPointerDown"
        @keydown="handlePanelKeydown"
    >
        <header class="review-header">
            <div class="review-header-row">
                <div class="review-header-main">
                    <div class="review-title-group">
                        <div class="review-cluster">
                            <AppTooltip
                                :text="t('textReview.title')"
                                usefulness="overflow"
                            >
                                <h2 class="review-title">{{ t('textReview.title') }}</h2>
                            </AppTooltip>
                            <AppPopover>
                                <AppButton
                                    size="xs"
                                    class="review-fixed"
                                    color="neutral"
                                    variant="ghost"
                                    icon="i-ph-info"
                                    :aria-label="t('textReview.draft')"
                                />
                                <template #content>
                                    <p class="review-popover-text">{{ t('textReview.draft') }}</p>
                                </template>
                            </AppPopover>
                        </div>
                        <div class="review-cluster">
                            <AppButton
                                size="xs"
                                class="review-fixed"
                                color="neutral"
                                variant="ghost"
                                icon="i-ph-caret-left"
                                :aria-label="t('pageDropdown.previousPage')"
                                :disabled="currentPage <= 1"
                                @click="navigation.handleGoToPage(currentPage - 1)"
                            />
                            <AppTooltip
                                :text="pageCaption"
                                usefulness="overflow"
                            >
                                <span class="review-page-caption">{{ pageCaption }}</span>
                            </AppTooltip>
                            <AppButton
                                size="xs"
                                class="review-fixed"
                                color="neutral"
                                variant="ghost"
                                icon="i-ph-caret-right"
                                :aria-label="t('pageDropdown.nextPage')"
                                :disabled="currentPage >= totalPages"
                                @click="navigation.handleGoToPage(currentPage + 1)"
                            />
                        </div>
                    </div>
                    <div
                        v-if="draft && draft.paragraphs.length && page"
                        class="review-tools"
                    >
                        <div class="review-tool-group">
                            <AppSelect
                                class="review-direction"
                                size="xs"
                                :aria-label="t('textReview.direction')"
                                :items="directions"
                                :model-value="active?.direction ?? 'auto'"
                                :disabled="!active || Boolean(retained)"
                                @update:model-value="active && draft.edit(active, active.text, $event)"
                            />
                            <AppButton
                                size="xs"
                                variant="ghost"
                                color="neutral"
                                icon="i-ph-arrow-counter-clockwise"
                                :aria-label="t('toolbar.undo')"
                                :title="t('toolbar.undo')"
                                :disabled="Boolean(retained) || !draft.undo.length"
                                @click="draft.move(true)"
                            />
                            <AppButton
                                size="xs"
                                variant="ghost"
                                color="neutral"
                                icon="i-ph-arrow-clockwise"
                                :aria-label="t('toolbar.redo')"
                                :title="t('toolbar.redo')"
                                :disabled="Boolean(retained) || !draft.redo.length"
                                @click="draft.move(false)"
                            />
                            <AppButton
                                size="xs"
                                variant="ghost"
                                color="neutral"
                                :label="t('textReview.reset')"
                                :disabled="Boolean(retained) || !active || (active.text === active.source && active.direction === 'auto')"
                                @click="active && draft.edit(active, active.source, 'auto')"
                            />
                        </div>
                        <div class="review-actions">
                            <AppDropdownMenu :items="copyItems">
                                <AppButton
                                    size="xs"
                                    variant="outline"
                                    color="neutral"
                                    trailing-icon="i-ph-caret-down"
                                    :label="t('menu.copy')"
                                />
                            </AppDropdownMenu>
                            <AppButton
                                size="xs"
                                color="primary"
                                :disabled="locked"
                                :label="t('toolbar.exportDocx')"
                                @click="djvuProjection.handleExportDocx()"
                            />
                        </div>
                    </div>
                </div>
                <AppButton
                    size="xs"
                    class="review-fixed"
                    color="neutral"
                    variant="ghost"
                    icon="i-ph-x"
                    :aria-label="t('common.close')"
                    :title="t('common.close')"
                    @click="view.showTextReview.value = false"
                />
            </div>
            <template v-if="draft && draft.paragraphs.length && page">
                <AppButton
                    v-if="correction"
                    size="xs"
                    class="review-apply"
                    variant="outline"
                    color="neutral"
                    :label="t('textReview.apply')"
                    :loading="applying"
                    :disabled="locked"
                    @click="apply"
                />
                <p
                    v-else-if="edited"
                    class="review-note"
                    role="status"
                    >{{ t('textReview.exportOnly') }}</p
                >
            </template>
        </header>
        <div
            :key="page?.contentDigest ?? currentPage"
            class="review-scroll"
        >
            <div
                v-if="retained"
                class="review-previous"
            >
                <p
                    v-if="!failed"
                    class="review-note"
                    role="status"
                    >{{ t('textReview.previousCorrection') }}</p
                >
                <div class="review-tool-group">
                    <AppButton
                        size="xs"
                        variant="ghost"
                        color="neutral"
                        icon="i-ph-copy"
                        :label="t('menu.copy')"
                        @click="copy('retained')"
                    />
                    <AppButton
                        size="xs"
                        variant="ghost"
                        color="neutral"
                        icon="i-ph-trash"
                        :label="t('tabs.discardChanges')"
                        :disabled="failed || locked"
                        @click="textReview.discardRetained(retained.contentDigest)"
                    />
                </div>
                <p class="review-previous-text">{{ retainedText }}</p>
            </div>
            <div
                v-if="draft && draft.paragraphs.length && page"
                class="review-page"
            >
                <div
                    v-for="region in draft.regions"
                    :key="region.id"
                    class="review-region"
                    :dir="region.direction"
                    :data-kind="region.kind"
                    :style="
                        region.kind === 'table' ? { gridTemplateColumns: 'repeat(' + region.columns + ', minmax(6rem, 1fr))' } : undefined
                    "
                >
                    <div
                        v-for="group in region.groups"
                        :key="group.id"
                        class="review-column"
                        :class="{ 'is-cell': group.cell }"
                        :style="
                            group.cell
                                ? {
                                      gridColumn: group.cell.col + 1 + ' / span ' + (group.cell.colSpan ?? 1),
                                      gridRow: group.cell.row + 1 + ' / span ' + (group.cell.rowSpan ?? 1),
                                  }
                                : undefined
                        "
                    >
                        <textarea
                            v-for="paragraph in group.paragraphs"
                            :key="paragraph.id"
                            rows="1"
                            class="paragraph"
                            :class="{ 'is-active': paragraph === active, 'is-heading': paragraph.kind === 'heading' }"
                            :aria-label="t('textReview.paragraph', { number: paragraph.id + 1 })"
                            :dir="paragraphDirection(paragraph)"
                            :value="paragraph.text"
                            :disabled="applying || Boolean(retained)"
                            spellcheck="false"
                            @focus="selected = paragraph.id"
                            @input="editParagraph(paragraph, $event)"
                        />
                    </div>
                </div>
            </div>
            <p
                v-else
                class="review-empty"
                >{{ loading ? t('common.loading') : failed ? t('textReview.unavailable') : t('errors.ocr.noText') }}</p
            >
        </div>
    </section>
</template>
<script setup lang="ts">
import { useEventListener } from '@vueuse/core';
import { useFailureToast } from '@app/composables/useFailureToast';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { getVisiblePageLabel } from '@app/modules/document-viewer/public/pageLabels';
import { useDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { useDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';
import { loadDocumentTextCatalogWindow } from '@app/utils/ocr/loadOcrText';
import { getOcrCapability } from '@app/utils/getOcrCapability';
import {
    reviewLines,
    formattedReviewText,
    joinTextLines,
    ocrCorrection,
    paragraphDirection,
    type IReviewParagraph,
    type TReviewDirection,
} from '@app/utils/textReview';
import type { IDocumentTextCatalogPage } from '@contracts/documentTextCatalog';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useReviewHighlight } from '@app/modules/workspace-shell/composables/useReviewHighlight';

const { viewerHost } = defineProps<{ viewerHost: HTMLElement | null }>();
const { t } = useTypedI18n();
const toast = useToast();
const { presentFailureToast } = useFailureToast();
function reportFailure(title: string, cause: unknown) {
    presentFailureToast({
        ...captureFailureForPresentation({ code: 'RENDERER_WORKSPACE_OPERATION_FAILED', local: { source: 'ocr', message: title, cause } }),
        title,
    });
}
const { file, metadata, textReview, isMutationLocked, editState } = useDocumentContext();
const { view, navigation, djvuProjection } = useDocumentViewContext();
const { currentPage, totalPages } = view;
const page = shallowRef<IDocumentTextCatalogPage | null>(null);
const pageCaption = computed(() => {
    const label = getVisiblePageLabel(currentPage.value, metadata.pageLabelState.pageLabels.value);
    const physical = t('common.pdfPage', { page: currentPage.value });
    return label && label !== String(currentPage.value) ? [label, physical].join(' · ') : physical;
});
const reviewSection = useTemplateRef<HTMLElement>('reviewSection');
const selected = ref<number | null>(null);
const loading = ref(false);
const failed = ref(false);
const applying = ref(false);
const locked = computed(() => isMutationLocked.value || applying.value || editState.value.isAnySaving || editState.value.isHistoryBusy);
const draft = computed(() => (page.value ? textReview.draft(page.value) : null));
const retained = computed(() => (loading.value ? null : textReview.retained(currentPage.value, page.value?.contentDigest ?? null)));
const retainedText = computed(() => (retained.value ? retained.value.paragraphs.map((p) => joinTextLines(p.text)).join('\n\n') : ''));
const active = computed(() => (selected.value === null ? undefined : draft.value?.paragraphs[selected.value]));
const INTERACTIVE_CONTROL_SELECTOR =
    'textarea, button, a, input, select, [role="button"], [role="combobox"], [role="menuitem"], [role="option"]';
function clearSelection() {
    selected.value = null;
    if (document.activeElement instanceof HTMLTextAreaElement && reviewSection.value?.contains(document.activeElement)) {
        document.activeElement.blur();
    }
}
function handlePanelPointerDown(event: PointerEvent) {
    if (selected.value === null) {
        return;
    }
    if (event.target instanceof Element && event.target.closest(INTERACTIVE_CONTROL_SELECTOR)) {
        return;
    }
    clearSelection();
}
function handlePanelKeydown(event: KeyboardEvent) {
    if (
        event.key !== 'Escape' ||
        event.defaultPrevented ||
        event.isComposing ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey ||
        selected.value === null
    ) {
        return;
    }
    if (event.target instanceof Element && event.target.closest('[aria-expanded="true"]')) {
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    clearSelection();
}
useEventListener(() => viewerHost, 'pointerdown', clearSelection, { capture: true, passive: true });
function editParagraph(paragraph: IReviewParagraph, event: Event) {
    if (event.currentTarget instanceof HTMLTextAreaElement) {
        draft.value?.edit(paragraph, event.currentTarget.value);
    }
}

const edited = computed(() => draft.value?.paragraphs.some((p) => p.source !== p.text));
const correction = computed(() =>
    page.value && draft.value && edited.value ? ocrCorrection(page.value, draft.value.paragraphs) : undefined,
);
const directions = computed<Array<{ value: TReviewDirection; label: string }>>(() => [
    {
        value: 'auto',
        label: active.value
            ? t('settings.uiScaleAuto') + ' · ' + paragraphDirection({ ...active.value, direction: 'auto' }).toUpperCase()
            : t('settings.uiScaleAuto'),
    },
    { value: 'ltr', label: 'LTR' },
    { value: 'rtl', label: 'RTL' },
]);
watch(
    [file.workingCopyPath, file.documentRevisionToken, currentPage, totalPages],
    async ([path, revision, number, count], _, cleanup) => {
        page.value = null;
        selected.value = null;
        failed.value = false;
        loading.value = false;
        if (!path || !revision || number < 1 || number > count) {
            return;
        }
        const controller = new AbortController();
        cleanup(() => controller.abort());
        loading.value = true;
        try {
            const result = await loadDocumentTextCatalogWindow(
                getOcrCapability(),
                path,
                revision,
                number,
                number,
                count,
                controller.signal,
            );
            if (controller.signal.aborted) {
                return;
            }
            page.value = result.pages[0]?.text.trim() ? result.pages[0] : null;
            failed.value = result.pages[0]?.textUnavailable === true;
        } catch (error) {
            if (!controller.signal.aborted) {
                failed.value = true;
                BrowserLogger.warn('ocr', 'Could not load page for text review', error);
            }
        } finally {
            if (!controller.signal.aborted) {
                loading.value = false;
            }
        }
    },
    { immediate: true },
);

useReviewHighlight(
    () => viewerHost,
    currentPage,
    () => draft.value?.paragraphs,
    selected,
);

const copyItems = computed(() => [
    { label: t('textReview.copyParagraph'), disabled: !active.value, onSelect: () => copy('paragraph') },
    { label: t('textReview.lines'), onSelect: () => copy('lines') },
    { label: t('textReview.paragraphs'), onSelect: () => copy('paragraphs') },
    { label: t('textReview.formatted'), onSelect: () => copy('formatted') },
]);
async function copy(mode: 'paragraph' | 'lines' | 'paragraphs' | 'formatted' | 'retained') {
    const source = mode === 'retained' ? retained.value : draft.value;
    const paragraphs = mode === 'paragraph' ? (active.value ? [active.value] : undefined) : source?.paragraphs;
    if (!paragraphs || (mode === 'lines' && !page.value)) {
        return;
    }
    const text = mode === 'lines' ? reviewLines(page.value!, paragraphs) : paragraphs.map((p) => joinTextLines(p.text)).join('\n\n');
    try {
        if (mode === 'formatted') {
            await navigator.clipboard.write([
                new ClipboardItem({
                    'text/plain': new Blob([text], { type: 'text/plain' }),
                    'text/html': new Blob([formattedReviewText(paragraphs)], { type: 'text/html' }),
                }),
            ]);
        } else {
            await navigator.clipboard.writeText(text);
        }
        toast.add({ title: t('errors.runtime.copied'), color: 'success' });
    } catch (error) {
        reportFailure(t('assistant.copyFailed'), error);
    }
}
async function apply() {
    const path = file.workingCopyPath.value;
    const revision = file.documentRevisionToken.value;
    const source = page.value;
    if (!path || !revision || !source || !correction.value || locked.value) {
        return;
    }
    applying.value = true;
    try {
        if (!(await textReview.applyCorrection(path, revision, correction.value))) {
            throw new Error('Text layer changed');
        }
        textReview.committed(source, page.value);
        toast.add({ title: t('textReview.applied'), color: 'success' });
    } catch (error) {
        BrowserLogger.warn('ocr', 'Failed to apply text corrections', error);
        reportFailure(t('textReview.failed'), error);
    } finally {
        applying.value = false;
    }
}
</script>
<style scoped>
.review-previous {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    margin-bottom: var(--app-space-9xl);
    padding-bottom: var(--app-space-9xl);
    border-bottom: var(--app-hairline-height) solid var(--app-border);
}

.review-previous-text {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
}

.review-empty {
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.review-note {
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-font-size-xs);
    line-height: var(--app-line-height-xs);
}

.review-apply {
    align-self: flex-end;
}

.review-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
    margin-inline-start: auto;
}

.review-direction {
    min-width: 0;
}

.review-tool-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
    min-width: 0;
}

.review-tools {
    display: flex;
    flex: 1 1 auto;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
}

.review-page-caption {
    min-width: 0;
    overflow: hidden;
    font-size: var(--app-font-size-xs);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-xs);
    text-overflow: ellipsis;
    white-space: nowrap;
}

.review-popover-text {
    max-width: var(--app-review-popover-max-width);
    margin: 0;
    padding: var(--app-space-9xl);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.review-fixed {
    flex-shrink: 0;
}

.review-title {
    margin: 0;
    overflow: hidden;
    font-family: var(--app-font-display);
    font-size: var(--app-text-size-title-lg);
    font-weight: normal;
    line-height: var(--app-line-height-snug);
    text-overflow: ellipsis;
    white-space: nowrap;
}

.review-cluster {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    min-width: 0;
}

.review-title-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm) var(--app-space-3xl);
    min-width: 0;
}

.review-header-main {
    display: flex;
    flex: 1;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl) var(--app-space-9xl);
    min-width: 0;
}

.review-header-row {
    display: flex;
    align-items: flex-start;
    gap: var(--app-space-3xl);
}

:global(::highlight(review-paragraph)) {
    background-color: color-mix(in srgb, var(--app-primary) 24%, transparent);
}

.review {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    flex: 0 1 auto;
    max-height: 100%;
    overflow: auto;
    container-type: inline-size;
    background: var(--app-surface-overlay);
    border-top: var(--app-hairline-height) solid var(--app-border);
}

.review-header {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    padding: var(--app-space-3xl) var(--app-space-9xl);
    border-bottom: var(--app-hairline-height) solid var(--app-border);
    background: var(--app-chrome);
}

.review-scroll {
    flex-grow: 1;
    min-height: 0;
    overflow: auto;
    padding: var(--app-space-12xl);
}

.review-page {
    min-height: 100%;
}

@container (width < 40rem) {
    .review-header-row {
        display: grid;
        grid-template-columns: minmax(0, 1fr) auto;
        align-items: center;
        row-gap: var(--app-space-sm);
    }

    .review-header-main {
        display: contents;
    }

    .review-tools {
        grid-column: 1 / -1;
        grid-row: 2;
    }

    .review-title-group {
        justify-content: space-between;
    }
}

@container (width < 28rem) {
    .review-title {
        font-size: var(--app-text-size-title-md);
    }

    .review-tool-group,
    .review-actions {
        flex: 1 1 100%;
        justify-content: space-between;
        margin-inline-start: 0;
    }
}

.review-region {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr));
    gap: var(--app-space-9xl);
}

.review-region + .review-region {
    margin-top: var(--app-space-3xl);
}

.review-region[data-kind='table'] {
    gap: var(--app-hairline-height);
    background: var(--app-border);
    border: var(--app-hairline-height) solid var(--app-border);
    overflow-x: auto;
}

.review-column {
    min-width: 0;
}

.review-column.is-cell {
    background: var(--app-bg);
}

.review-region:is([data-kind='note'], [data-kind='footer']) {
    border-top: var(--app-hairline-height) solid var(--app-border);
    padding-top: var(--app-space-3xl);
}

.review-region:is([data-kind='note'], [data-kind='footer'], [data-kind='header'], [data-kind='caption']) .paragraph {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body-sm);
}

.paragraph {
    display: block;
    field-sizing: content;
    width: 100%;
    resize: none;
    padding: var(--app-space-md);
    background: transparent;
    border: 1px solid transparent;
    border-radius: var(--app-radius-md);
    line-height: 1.7;
    min-width: 0;
    font-size: var(--app-text-size-control);
    overflow-wrap: anywhere;
}

.paragraph:hover {
    border-color: var(--app-border);
}

.paragraph.is-active {
    background: var(--app-bg-elevated);
}

.paragraph:focus {
    border-color: var(--app-primary);
}

.review-region[data-kind='header'] .paragraph {
    text-align: center;
    line-height: 1.35;
}

.paragraph.is-heading {
    font-weight: var(--app-font-weight-semibold);
    font-size: var(--app-text-size-title-md);
    text-align: center;
}

html[data-shell-layout='compact'] .review {
    padding-block-start: var(--app-compact-topbar-inset);
}

html[data-shell-layout='compact'] .review-header :deep(button) {
    justify-content: center;
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}
</style>
