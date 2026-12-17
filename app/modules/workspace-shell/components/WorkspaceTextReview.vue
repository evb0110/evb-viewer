<template>
    <section
        ref="reviewSection"
        class="review flex min-h-0 min-w-0 flex-col"
        :aria-label="t('textReview.title')"
        data-testid="text-review"
        @pointerdown="handlePanelPointerDown"
        @keydown="handlePanelKeydown"
    >
        <header class="review-header flex flex-col gap-2 border-b border-default p-2">
            <div class="flex items-start gap-2">
                <div class="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-2">
                    <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                        <div class="flex min-w-0 items-center gap-1">
                            <AppTooltip
                                :text="t('textReview.title')"
                                usefulness="overflow"
                            >
                                <strong class="truncate text-sm">{{ t('textReview.title') }}</strong>
                            </AppTooltip>
                            <UPopover>
                                <UButton
                                    size="xs"
                                    class="shrink-0"
                                    color="neutral"
                                    variant="ghost"
                                    icon="i-ph-info"
                                    :aria-label="t('textReview.draft')"
                                />
                                <template #content>
                                    <p class="m-0 max-w-64 p-3 text-sm">{{ t('textReview.draft') }}</p>
                                </template>
                            </UPopover>
                        </div>
                        <div class="flex min-w-0 items-center gap-1">
                            <UButton
                                size="xs"
                                class="shrink-0"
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
                                <span class="min-w-0 truncate text-xs tabular-nums">{{ pageCaption }}</span>
                            </AppTooltip>
                            <UButton
                                size="xs"
                                class="shrink-0"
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
                        class="flex min-w-0 flex-auto flex-wrap items-center gap-2"
                    >
                        <div class="flex min-w-0 flex-wrap items-center gap-1">
                            <USelect
                                class="min-w-0"
                                size="xs"
                                :aria-label="t('textReview.direction')"
                                :items="directions"
                                :model-value="active?.direction ?? 'auto'"
                                :disabled="!active"
                                @update:model-value="active && draft.edit(active, active.text, $event)"
                            />
                            <UButton
                                size="xs"
                                variant="ghost"
                                color="neutral"
                                icon="i-ph-arrow-counter-clockwise"
                                :aria-label="t('toolbar.undo')"
                                :title="t('toolbar.undo')"
                                :disabled="!draft.undo.length"
                                @click="draft.move(true)"
                            />
                            <UButton
                                size="xs"
                                variant="ghost"
                                color="neutral"
                                icon="i-ph-arrow-clockwise"
                                :aria-label="t('toolbar.redo')"
                                :title="t('toolbar.redo')"
                                :disabled="!draft.redo.length"
                                @click="draft.move(false)"
                            />
                            <UButton
                                size="xs"
                                variant="ghost"
                                color="neutral"
                                :label="t('textReview.reset')"
                                :disabled="!active || (active.text === active.source && active.direction === 'auto')"
                                @click="active && draft.edit(active, active.source, 'auto')"
                            />
                        </div>
                        <div class="ms-auto flex min-w-0 flex-wrap items-center gap-2">
                            <UDropdownMenu :items="copyItems">
                                <UButton
                                    size="xs"
                                    variant="outline"
                                    color="neutral"
                                    trailing-icon="i-ph-caret-down"
                                    :label="t('menu.copy')"
                                />
                            </UDropdownMenu>
                            <UButton
                                size="xs"
                                color="primary"
                                :disabled="locked"
                                :label="t('toolbar.exportDocx')"
                                @click="djvuProjection.handleExportDocx()"
                            />
                        </div>
                    </div>
                </div>
                <UButton
                    size="xs"
                    class="shrink-0"
                    color="neutral"
                    variant="ghost"
                    icon="i-ph-x"
                    :aria-label="t('common.close')"
                    :title="t('common.close')"
                    @click="view.showTextReview.value = false"
                />
            </div>
            <template v-if="draft && draft.paragraphs.length && page">
                <UButton
                    v-if="correction"
                    size="xs"
                    class="self-end"
                    variant="outline"
                    color="neutral"
                    :label="t('textReview.apply')"
                    :loading="applying"
                    :disabled="locked"
                    @click="apply"
                />
                <p
                    v-else-if="edited"
                    class="m-0 text-xs text-muted"
                    role="status"
                    >{{ t('textReview.exportOnly') }}</p
                >
            </template>
        </header>
        <template v-if="draft && draft.paragraphs.length && page">
            <div
                :key="page.contentDigest"
                class="review-scroll min-h-0 grow overflow-auto"
            >
                <div class="review-page">
                    <div
                        v-for="region in draft.regions"
                        :key="region.id"
                        class="review-region"
                        :dir="region.direction"
                        :data-kind="region.kind"
                        :style="
                            region.kind === 'table'
                                ? { gridTemplateColumns: 'repeat(' + region.columns + ', minmax(6rem, 1fr))' }
                                : undefined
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
                                :disabled="applying"
                                spellcheck="false"
                                @focus="selected = paragraph.id"
                                @input="editParagraph(paragraph, $event)"
                            />
                        </div>
                    </div>
                </div>
            </div>
        </template>
        <p
            v-else
            class="m-0 p-3 text-sm text-muted"
            >{{ loading ? t('common.loading') : failed ? t('textReview.unavailable') : t('errors.ocr.noText') }}</p
        >
    </section>
</template>
<script setup lang="ts">
import { useEventListener } from '@vueuse/core';
import { useFailureToast } from '@app/composables/useFailureToast';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { getVisiblePageLabel } from '@app/modules/document-viewer/public';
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
            ? t('textReview.auto') + ' · ' + paragraphDirection({ ...active.value, direction: 'auto' }).toUpperCase()
            : t('textReview.auto'),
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
async function copy(mode: 'paragraph' | 'lines' | 'paragraphs' | 'formatted') {
    if (!page.value || !draft.value || (mode === 'paragraph' && !active.value)) {
        return;
    }
    const paragraphs = mode === 'paragraph' && active.value ? [active.value] : draft.value.paragraphs;
    const text = mode === 'lines' ? reviewLines(page.value, paragraphs) : paragraphs.map((p) => joinTextLines(p.text)).join('\n\n');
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
:global(::highlight(review-paragraph)) {
    background-color: color-mix(in srgb, var(--ui-primary) 24%, transparent);
}

.review {
    flex: 0 1 auto;
    max-height: 100%;
    overflow: auto;
    background: var(--app-sidebar-bg);
    border-top: var(--app-hairline-height) solid var(--ui-border);
}

.review-header {
    background: var(--ui-bg);
}

.review-scroll {
    padding: var(--app-space-3xl) var(--app-space-9xl) var(--app-space-9xl);
}

.review-page {
    min-height: 100%;
    background: var(--ui-bg);
    padding: var(--app-space-9xl);
    border: var(--app-hairline-height) solid var(--ui-border);
    border-radius: var(--app-radius-md);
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
    background: var(--ui-border);
    border: var(--app-hairline-height) solid var(--ui-border);
    overflow-x: auto;
}

.review-column {
    min-width: 0;
}

.review-column.is-cell {
    background: var(--ui-bg);
}

.review-region:is([data-kind='note'], [data-kind='footer']) {
    border-top: var(--app-hairline-height) solid var(--ui-border);
    padding-top: var(--app-space-3xl);
}

.review-region:is([data-kind='note'], [data-kind='footer'], [data-kind='header'], [data-kind='caption']) .paragraph {
    color: var(--ui-text-muted);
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
    border-color: var(--ui-border);
}

.paragraph.is-active {
    background: var(--ui-bg-elevated);
}

.paragraph:focus {
    border-color: var(--ui-primary);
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

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .review {
        padding-block-start: var(--app-compact-topbar-inset);
    }

    html[data-shell-runtime='browser'] .review-header :deep(button) {
        justify-content: center;
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
