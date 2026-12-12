<template>
    <section
        class="review flex min-h-0 flex-1 flex-col"
        data-testid="text-review"
    >
        <div class="flex flex-wrap items-center gap-1 border-b border-default p-2">
            <UButton
                size="xs"
                color="neutral"
                variant="ghost"
                icon="i-ph-caret-left"
                :aria-label="t('pageDropdown.previousPage')"
                :disabled="currentPage <= 1"
                @click="navigation.handleGoToPage(currentPage - 1)"
            />
            <strong class="grow text-sm">{{ pageCaption }}</strong>
            <UButton
                size="xs"
                color="neutral"
                variant="ghost"
                icon="i-ph-caret-right"
                :aria-label="t('pageDropdown.nextPage')"
                :disabled="currentPage >= totalPages"
                @click="navigation.handleGoToPage(currentPage + 1)"
            />
        </div>
        <template v-if="draft && active && page">
            <div class="flex flex-wrap items-center gap-1 p-2">
                <USelect
                    class="min-w-0 grow"
                    size="xs"
                    :aria-label="t('textReview.direction')"
                    :items="directions"
                    :model-value="active.direction"
                    @update:model-value="draft.edit(active, active.text, $event)"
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
                    :disabled="active.text === active.source && active.direction === 'auto'"
                    @click="draft.edit(active, active.source, 'auto')"
                />
            </div>
            <div
                :key="page.contentDigest"
                class="min-h-0 grow overflow-y-auto px-2"
            >
                <textarea
                    v-for="paragraph in draft.paragraphs"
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
            <div class="flex flex-col gap-2 border-t border-default p-2">
                <div class="flex flex-wrap gap-2">
                    <UDropdownMenu :items="copyItems">
                        <UButton
                            size="sm"
                            variant="outline"
                            color="neutral"
                            trailing-icon="i-ph-caret-down"
                            :label="t('menu.copy')"
                        />
                    </UDropdownMenu>
                    <UButton
                        size="sm"
                        color="primary"
                        :disabled="locked"
                        :label="t('toolbar.exportDocx')"
                        @click="djvuProjection.handleExportDocx()"
                    />
                </div>
                <p class="m-0 text-xs text-muted">{{ t(edited && !correction ? 'textReview.exportOnly' : 'textReview.draft') }}</p>
                <UButton
                    v-if="correction"
                    size="sm"
                    block
                    variant="outline"
                    color="neutral"
                    :label="t('textReview.apply')"
                    :loading="applying"
                    :disabled="locked"
                    @click="apply"
                />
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
const selected = ref(0);
const loading = ref(false);
const failed = ref(false);
const applying = ref(false);
const locked = computed(() => isMutationLocked.value || applying.value || editState.value.isAnySaving || editState.value.isHistoryBusy);
const draft = computed(() => (page.value ? textReview.draft(page.value) : null));
const active = computed(() => draft.value?.paragraphs[selected.value]);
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
        label:
            t('textReview.auto') + ' · ' + (active.value ? paragraphDirection({ ...active.value, direction: 'auto' }).toUpperCase() : ''),
    },
    { value: 'ltr', label: 'LTR' },
    { value: 'rtl', label: 'RTL' },
]);
watch(
    [file.workingCopyPath, file.documentRevisionToken, currentPage, totalPages],
    async ([path, revision, number, count], _, cleanup) => {
        page.value = null;
        selected.value = 0;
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
    { label: t('textReview.copyParagraph'), onSelect: () => copy('paragraph') },
    { label: t('textReview.lines'), onSelect: () => copy('lines') },
    { label: t('textReview.paragraphs'), onSelect: () => copy('paragraphs') },
    { label: t('textReview.formatted'), onSelect: () => copy('formatted') },
]);
async function copy(mode: 'paragraph' | 'lines' | 'paragraphs' | 'formatted') {
    if (!page.value || !draft.value) {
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
    height: 100%;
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
    font-size: var(--app-text-size-body);
}

.paragraph.is-active {
    background: var(--ui-bg-elevated);
    border-color: var(--ui-primary);
}

.paragraph.is-heading {
    font-weight: 600;
    text-align: center;
}
</style>
