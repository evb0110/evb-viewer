<template>
    <PdfContextMenuBase
        class="page-context-menu"
        :visible="menu.visible"
        :style="style"
        variant="grid"
        min-width="var(--app-context-menu-preferred-width)"
        :accessible-label="t('contextMenu.pageMenu')"
    >
        <p class="pdf-context-menu__section-title">
            {{ menuTitle }}
        </p>

        <button
            type="button"
            class="pdf-context-menu__action pdf-context-menu__action--danger"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onDeletePages"
        >
            <AppIcon
                name="i-ph-trash"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.deletePages') }}
        </button>

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onExtractPages"
        >
            <AppIcon
                name="i-ph-export"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.extractPages') }}
        </button>

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onExportPages"
        >
            <AppIcon
                name="i-ph-images"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.exportPages') }}
        </button>

        <div class="pdf-context-menu__divider" />

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onRotateCw"
        >
            <AppIcon
                name="i-ph-arrow-clockwise"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.rotateCw') }}
        </button>

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onRotateCcw"
        >
            <AppIcon
                name="i-ph-arrow-counter-clockwise"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.rotateCcw') }}
        </button>

        <div class="pdf-context-menu__divider" />

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onInsertBefore"
        >
            <AppIcon
                name="i-ph-file-plus"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.insertBefore') }}
        </button>

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isOperationInProgress || isDjvuMode"
            @click="onInsertAfter"
        >
            <AppIcon
                name="i-ph-file-plus"
                class="pdf-context-menu__icon"
            />
            {{ t('pageOps.insertAfter') }}
        </button>

        <template v-if="singleTargetPage !== null">
            <div class="pdf-context-menu__divider" />

            <button
                v-if="isTargetOpeningPage"
                type="button"
                class="pdf-context-menu__action"
                role="menuitem"
                :disabled="isOperationInProgress || isDjvuMode"
                @click="onClearOpeningPage"
            >
                <AppIcon
                    name="i-ph-arrow-u-up-left"
                    class="pdf-context-menu__icon"
                />
                {{ t('pageOps.resetOpeningPage') }}
            </button>

            <button
                v-else
                type="button"
                class="pdf-context-menu__action"
                role="menuitem"
                :disabled="isOperationInProgress || isDjvuMode || isAlreadyDefaultOpeningPage"
                @click="onSetOpeningPage"
            >
                <AppIcon
                    name="i-ph-book-open"
                    class="pdf-context-menu__icon"
                />
                {{ t('pageOps.setOpeningPage') }}
            </button>
        </template>

        <div class="pdf-context-menu__divider" />

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isDjvuMode"
            @click="onSelectAll"
        >
            {{ t('pageOps.selectAll') }}
        </button>

        <button
            type="button"
            class="pdf-context-menu__action"
            role="menuitem"
            :disabled="isDjvuMode"
            @click="onInvertSelection"
        >
            {{ t('pageOps.invertSelection') }}
        </button>
    </PdfContextMenuBase>
</template>

<script setup lang="ts">
import { formatPageIndicatorWithOptions, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import PdfContextMenuBase from '@app/modules/pdf-viewer/components/PdfContextMenuBase.vue';
import type { IPageContextMenuState } from '@app/types/pdfContextMenu';

const {
    isDjvuMode = false,
    isOperationInProgress,
    menu,
    openingPage = null,
    pageLabels = null,
    style,
} = defineProps<{
    menu: IPageContextMenuState;
    style: Record<string, string>;
    isOperationInProgress: boolean;
    isDjvuMode?: boolean;
    openingPage?: number | null;
    pageLabels?: TDocumentPageLabelLookup | null;
}>();

const emit = defineEmits<{
    'delete-pages': [];
    'extract-pages': [];
    'export-pages': [];
    'rotate-cw': [];
    'rotate-ccw': [];
    'insert-before': [];
    'insert-after': [];
    'set-opening-page': [];
    'clear-opening-page': [];
    'select-all': [];
    'invert-selection': [];
}>();

const { t } = useTypedI18n();

const singleTargetPage = computed(() => (menu.pages.length === 1 ? (menu.pages[0] ?? null) : null));
const isTargetOpeningPage = computed(() => singleTargetPage.value !== null && openingPage === singleTargetPage.value);
const isAlreadyDefaultOpeningPage = computed(() => singleTargetPage.value === 1 && openingPage === null);

const menuTitle = computed(() => {
    const [page] = menu.pages;
    if (menu.pages.length === 1 && page !== undefined) {
        return t('searchResults.page', { page: formatPageIndicatorWithOptions(page, pageLabels ?? null) });
    }

    return t('pageOps.pagesSelected', menu.pages.length);
});

function onDeletePages() {
    emit('delete-pages');
}

function onExtractPages() {
    emit('extract-pages');
}

function onExportPages() {
    emit('export-pages');
}

function onRotateCw() {
    emit('rotate-cw');
}

function onRotateCcw() {
    emit('rotate-ccw');
}

function onInsertBefore() {
    emit('insert-before');
}

function onInsertAfter() {
    emit('insert-after');
}

function onSetOpeningPage() {
    emit('set-opening-page');
}

function onClearOpeningPage() {
    emit('clear-opening-page');
}

function onSelectAll() {
    emit('select-all');
}

function onInvertSelection() {
    emit('invert-selection');
}
</script>
