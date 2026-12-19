<template>
    <button
        type="button"
        class="document-search-result"
        :class="{ 'is-active': isActive }"
        :aria-current="isActive ? 'true' : undefined"
        @click="activate"
        @keydown.enter.prevent="activate"
        @keydown.space.prevent="activate"
    >
        <div class="document-search-result-meta">
            <span
                v-if="showPageLabel"
                class="document-search-result-page"
                >{{ t('searchResults.page', { page: pageIndicator }) }}</span
            >
            <span class="document-search-result-match">{{ t('searchResults.match', { index: matchIndicator }) }}</span>
        </div>
        <AppTooltip
            v-if="result.excerpt"
            :text="snippetText"
            usefulness="overflow"
        >
            <div
                class="document-search-result-snippet"
                dir="auto"
            >
                <template v-if="result.excerpt.prefix">…</template>
                <span>{{ result.excerpt.before }}</span>
                <mark class="document-search-result-highlight">{{ result.excerpt.match }}</mark>
                <span>{{ result.excerpt.after }}</span>
                <template v-if="result.excerpt.suffix">…</template>
            </div>
        </AppTooltip>
    </button>
</template>

<script setup lang="ts">
import { formatPageIndicatorWithOptions, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import type { IDocumentSearchMatch } from '@app/modules/document-viewer/public/search';

const { t } = useTypedI18n();

interface IProps {
    result: IDocumentSearchMatch;
    isActive: boolean;
    pageLabels?: TDocumentPageLabelLookup | undefined;
    showPageLabel?: boolean | undefined;
}

const { pageLabels = undefined, result, showPageLabel: showPageLabelProp = true } = defineProps<IProps>();
const emit = defineEmits<{ activate: [] }>();

const showPageLabel = computed(() => showPageLabelProp);
const pageIndicator = computed(() => formatPageIndicatorWithOptions(result.pageIndex + 1, pageLabels ?? null));
const matchIndicator = computed(() => (result.pageMatchIndex ?? result.matchIndex) + 1);
const snippetText = computed(() => {
    const excerpt = result.excerpt;
    if (!excerpt) {
        return '';
    }
    return `${excerpt.prefix ? '…' : ''}${excerpt.before}${excerpt.match}${excerpt.after}${excerpt.suffix ? '…' : ''}`;
});

function activate() {
    emit('activate');
}
</script>

<style scoped>
.document-search-result {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    width: 100%;
    border: 1px solid transparent;
    border-inline-start-width: var(--app-focus-ring-width);
    border-radius: var(--app-control-radius);
    text-align: start;
    padding: var(--app-sidebar-row-padding-block) var(--app-sidebar-row-padding-inline);
    cursor: pointer;
    background: transparent;
    transition: background-color var(--app-transition-standard);
}

.document-search-result:hover {
    background: var(--app-sidebar-control-hover-bg);
}

.document-search-result.is-active {
    border-inline-start-color: var(--app-primary);
    background: var(--app-control-active-bg);
}

.document-search-result:focus-visible {
    outline: none;
    outline-offset: -4px;
    box-shadow: inset 0 0 0 2px var(--app-document-search-result-focus-ring);
}

@media (forced-colors: active) {
    .document-search-result.is-active {
        border-color: currentcolor;
        border-inline-start-style: double;
    }
}

.document-search-result-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-sidebar-row-gap);
    font-variant-numeric: tabular-nums;
}

.document-search-result-page {
    font-size: var(--app-sidebar-row-font-size);
    font-weight: 500;
}

.document-search-result-match {
    font-size: var(--app-text-size-meta);
    color: var(--app-text-muted);
}

.document-search-result.is-active .document-search-result-match {
    color: var(--app-primary);
    font-weight: var(--app-font-weight-semibold);
}

.document-search-result-snippet {
    font-size: var(--app-sidebar-row-font-size);
    line-height: 1.4;
    color: var(--app-text);
    overflow-wrap: anywhere;
    overflow: hidden;
    display: -webkit-box;
    -webkit-line-clamp: 3;
    -webkit-box-orient: vertical;
}

.document-search-result-highlight {
    padding: 0;
    border-radius: var(--app-radius-xs);
    background: var(--app-document-search-result-highlight-bg);
    color: var(--app-text);
    font-weight: 700;
}

.document-search-result.is-active .document-search-result-highlight {
    background: var(--app-search-highlight-current-bg);
}
</style>
