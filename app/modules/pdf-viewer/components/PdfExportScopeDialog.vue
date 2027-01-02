<template>
    <AppModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="dialogTitle"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('export.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <form
                :id="formId"
                class="export-scope-layout"
                @submit.prevent="handleSubmit"
            >
                <PdfPageScopeRadioGroup
                    v-model:scope="scope"
                    v-model:range-input="rangeInput"
                    :legend="t('export.scopeLabel')"
                    :items="scopeOptions"
                    :range-label="t('print.scopeRange')"
                    :placeholder="t('print.rangePlaceholder')"
                    :invalid="rangeError !== null"
                    :described-by="summaryId"
                    @range-blur="rangeTouched = true"
                />

                <p
                    :id="summaryId"
                    aria-live="polite"
                    class="export-scope-summary"
                    :class="{ 'is-error': rangeError }"
                >
                    {{ rangeError ?? exportSummary }}
                </p>
            </form>
        </template>

        <template #footer>
            <AppButton
                v-if="!isCompactViewport"
                color="neutral"
                variant="ghost"
                :label="t('common.cancel')"
                @click="open = false"
            />
            <AppButton
                type="submit"
                :form="formId"
                color="primary"
                :class="isCompactViewport ? 'app-compact-action' : undefined"
                :label="dialogActionLabel"
                :disabled="!canSubmit"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import { whenever } from '@vueuse/core';
import type { TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import { parsePrintPageRangeSelectionInput } from '@app/utils/pdfPrintShared';
import PdfPageScopeRadioGroup from '@app/modules/pdf-viewer/components/PdfPageScopeRadioGroup.vue';
import { usePdfPageScopeSelection, type TPdfPageScope } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfPageScopeSelection';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import { pageSelectionCount } from '@pdf-core/pdfPageSelection';

type TExportMode = 'images' | 'multipage-tiff' | 'docx';

const open = defineModel<boolean>('open', { required: true });
const { isCompactViewport } = useCompactViewport();
useBackDismissal(
    () => open.value && isCompactViewport.value,
    () => {
        open.value = false;
    },
);

const {
    currentPage,
    pageLabels = null,
    mode,
    selectedPageSelection = null,
    selectedPages,
    totalPages,
} = defineProps<{
    mode: TExportMode;
    totalPages: number;
    currentPage: number;
    pageLabels?: TDocumentPageLabelLookup;
    selectedPages: number[];
    selectedPageSelection?: TPageSelection | null | undefined;
}>();

const emit = defineEmits<{ submit: [payload: { pageSelection?: TPageSelection }] }>();

const { t } = useTypedI18n();

const formId = useId();
const summaryId = useId();

const dialogTitle = computed(() =>
    mode === 'docx' ? t('toolbar.exportDocx') : mode === 'images' ? t('dialogs.exportImages') : t('dialogs.exportMultiPageTiff'),
);

const dialogActionLabel = computed(() =>
    mode === 'docx' ? t('toolbar.exportDocx') : mode === 'images' ? t('dialogs.exportImages') : t('export.exportTiffAction'),
);

const rangeSelection = computed(() => parsePrintPageRangeSelectionInput(rangeInput.value, totalPages));

const {
    scope,
    rangeInput,
    rangeTouched,
    currentPageCaption,
    normalizedSelectedPageSelection,
    resetScopeForOpen,
    resolveScopedPageSelection,
} = usePdfPageScopeSelection({
    totalPages: () => totalPages,
    currentPage: () => currentPage,
    pageLabels: () => pageLabels,
    formatPdfPage: (page) => t('common.pdfPage', { page }),
    selectedPages: () => selectedPages,
    selectedPageSelection: () => selectedPageSelection ?? null,
    resolveRangeSelection: () => rangeSelection.value,
});

const scopeOptions = computed(() => {
    const options: Array<{
        value: TPdfPageScope;
        label: string;
    }> = [
        {
            value: 'all',
            label: t('print.scopeAll', { count: totalPages }),
        },
        {
            value: 'current',
            label: t('print.scopeCurrent', { page: currentPageCaption.value }),
        },
    ];

    if (pageSelectionCount(normalizedSelectedPageSelection.value) > 0) {
        options.push({
            value: 'selected',
            label: t('print.scopeSelected', { count: pageSelectionCount(normalizedSelectedPageSelection.value) }),
        });
    }

    // Last, so the always-present range field sits directly under it.
    options.push({
        value: 'range',
        label: t('print.scopeRange'),
    });

    return options;
});

const rangeError = computed(() =>
    scope.value === 'range' && rangeTouched.value && rangeInput.value.trim().length > 0 && rangeSelection.value === null
        ? t('print.invalidRange')
        : null,
);

const exportSummary = computed(() => {
    if (scope.value === 'all') {
        return t('export.summaryAll', { count: totalPages });
    }
    if (scope.value === 'current') {
        return t('export.summaryCurrent', { page: currentPageCaption.value });
    }
    if (scope.value === 'selected') {
        return t('export.summarySelected', { count: pageSelectionCount(normalizedSelectedPageSelection.value) });
    }
    if (rangeSelection.value) {
        return t('export.summaryRange', { count: pageSelectionCount(rangeSelection.value) });
    }
    return t('export.summaryRangeHint');
});

const canSubmit = computed(() => totalPages > 0 && resolveScopedPageSelection() !== null);

function handleSubmit() {
    if (!open.value || !canSubmit.value) {
        return;
    }
    const pageSelection = resolveScopedPageSelection();
    if (pageSelection === null) {
        return;
    }

    emit('submit', { ...(pageSelection !== undefined ? { pageSelection } : {}) });
    open.value = false;
}

whenever(open, () => {
    resetScopeForOpen();
});
</script>

<style scoped>
.export-scope-layout {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
    container-type: inline-size;
}

.export-scope-summary {
    margin: 0;
    padding-block-start: var(--app-space-9xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body-sm);
    line-height: var(--app-line-height-xs);
}

.export-scope-summary.is-error {
    color: var(--app-error);
}

@container (width < 27rem) {
    .export-scope-summary {
        min-block-size: 2lh;
    }
}
</style>
