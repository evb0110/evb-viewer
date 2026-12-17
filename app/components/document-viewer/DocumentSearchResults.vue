<template>
    <div class="document-search-results">
        <span
            class="app-visually-hidden"
            role="status"
            >{{ isSearching ? t('searchResults.searching') : '' }}</span
        >
        <DocumentPanelEmptyState
            v-if="!submittedQuery"
            icon="i-ph-magnifying-glass"
            :title="t('searchResults.enterSearchTerm')"
            :description="t('searchResults.enterSearchHint')"
        />
        <DocumentPanelEmptyState
            v-else-if="isQueryTooShort"
            icon="i-ph-text-t"
            :title="t('searchResults.typeMinChars', { count: minQueryLength })"
            :description="t('searchResults.enterSearchHint')"
        />
        <DocumentPanelEmptyState
            v-else-if="!isSearching && searchError"
            icon="i-ph-warning"
            :title="t('searchResults.error')"
            :description="searchError"
        />
        <DocumentPanelEmptyState
            v-else-if="!isSearching && results.length === 0"
            icon="i-ph-magnifying-glass"
            :title="t(isIncompleteCoverage ? 'searchResults.noResultsInCoverage' : 'searchResults.noResults')"
            :description="isIncompleteCoverage ? incompleteCoverageText : t('searchResults.noResultsHint')"
        />
        <div
            v-else-if="isSearching || results.length > 0"
            class="document-search-results-list-shell"
        >
            <div class="document-search-results-header">
                <AppTooltip
                    :text="searchSummaryText"
                    usefulness="overflow"
                >
                    <span class="document-search-results-header-summary">
                        {{ searchSummaryText }}
                    </span>
                </AppTooltip>
                <AppSpinner
                    v-if="isSearching"
                    class="document-search-results-spinner document-search-results-header-spinner"
                    size="sm"
                />
                <span
                    v-if="isSearching && progressText"
                    class="document-search-results-header-progress"
                >
                    {{ progressText }}
                </span>
            </div>
            <div
                v-if="rangeSummaryText"
                class="document-search-results-truncated"
            >
                {{ rangeSummaryText }}
            </div>
            <div
                v-if="!isSearching && isIncompleteCoverage"
                class="document-search-results-coverage"
                role="status"
            >
                {{ incompleteCoverageText }}
            </div>
            <!-- Kept in place when idle so finishing a search does not lift the list. -->
            <AppProgressBar
                :value="isSearching ? searchProgressPercent : 0"
                :class="['document-search-results-progress-bar', { 'is-idle': !isSearching }]"
                :aria-hidden="!isSearching || undefined"
            />
            <div
                v-bind="containerProps"
                class="document-search-results-list app-scrollbar app-scroll-region--balanced"
            >
                <div v-bind="wrapperProps">
                    <template
                        v-for="row in renderedRows"
                        :key="row.key"
                    >
                        <button
                            v-if="row.kind === 'group'"
                            type="button"
                            class="document-search-results-group-toggle"
                            :data-page-number="row.pageNumber"
                            :aria-expanded="row.expanded"
                            @click="togglePage(row.pageIndex)"
                        >
                            <AppIcon
                                name="i-ph-caret-right"
                                class="document-search-results-group-chevron"
                                :class="{ 'is-open': row.expanded }"
                            />
                            <AppTooltip
                                :text="row.label"
                                usefulness="overflow"
                            >
                                <span class="document-search-results-group-label">
                                    {{ row.label }}
                                </span>
                            </AppTooltip>
                        </button>

                        <DocumentSearchResultItem
                            v-else
                            :result="row.match"
                            :is-active="row.isActive"
                            :data-page-number="row.pageNumber"
                            :data-page-match-number="row.pageMatchNumber"
                            :data-result-index="row.resultIndex"
                            :page-labels="pageLabels"
                            :show-page-label="false"
                            class="document-search-results-virtual-match"
                            @activate="goToResult(row.resultIndex)"
                        />
                    </template>
                </div>
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { IPdfSearchProgress } from '@contracts/search';
import { useMutationObserver, useVirtualList } from '@vueuse/core';
import { groupBy } from 'es-toolkit/array';
import {
    formatPageIndicatorWithOptions,
    type IDocumentSearchMatch,
    type TDocumentPageLabelLookup,
} from '@app/modules/document-viewer/public';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppSpinner from '@app/components/AppSpinner.vue';
import DocumentPanelEmptyState from '@app/components/document-viewer/DocumentPanelEmptyState.vue';
import DocumentSearchResultItem from '@app/components/document-viewer/DocumentSearchResultItem.vue';
import { formatDocumentSearchResultsSummary, resolveVirtualRowRevealScrollTop } from '@app/modules/document-viewer/public';

const searchVirtualRowHeightsPx = reactive({
    group: 36,
    match: 100,
});

function updateVirtualRowHeights() {
    const styles = window.getComputedStyle(document.documentElement);
    const scale = Number(styles.getPropertyValue('--app-ui-scale') || '1');
    searchVirtualRowHeightsPx.group = Number.parseFloat(styles.getPropertyValue('--app-search-virtual-group-row-height') || '36') * scale;
    searchVirtualRowHeightsPx.match = Number.parseFloat(styles.getPropertyValue('--app-search-virtual-row-height') || '100') * scale;
}

onMounted(updateVirtualRowHeights);
useMutationObserver(() => globalThis.document?.documentElement, updateVirtualRowHeights, {
    attributes: true,
    attributeFilter: ['style', 'class'],
});

const { t } = useTypedI18n();

interface IProps {
    results: IDocumentSearchMatch[];
    currentResultIndex: number;
    currentResultNavigationId: number;
    searchQuery: string;
    isActive?: boolean | undefined;
    pageLabels?: TDocumentPageLabelLookup | undefined;
    isSearching?: boolean | undefined;
    searchError?: string | null | undefined;
    searchProgress?: Pick<IPdfSearchProgress, 'processed' | 'total' | 'coverage'> | undefined;
    isTruncated?: boolean | undefined;
    minQueryLength?: number | undefined;
}

const {
    currentResultNavigationId,
    currentResultIndex,
    isActive = true,
    isSearching = undefined,
    isTruncated: isTruncatedProp = false,
    minQueryLength: minQueryLengthProp = undefined,
    pageLabels = undefined,
    results,
    searchError = undefined,
    searchProgress = undefined,
    searchQuery,
} = defineProps<IProps>();

const emit = defineEmits<{ goToResult: [index: number] }>();

const submittedQuery = computed(() => searchQuery);
const minQueryLength = computed(() => minQueryLengthProp ?? 0);
const isTruncated = computed(() => isTruncatedProp);
const incompleteCoverageText = computed(() => {
    const coverage = searchProgress?.coverage;
    const warning = coverage?.incompleteText ? t('searchResults.incompleteText') : '';
    if (!coverage?.truncated) {
        return warning;
    }
    const limit = t('searchResults.incompleteCoverage', { processed: coverage.pagesScanned, total: coverage.pageCount });
    const hint = t('searchResults.incompleteCoverageHint', { nextPage: coverage.pagesScanned + 1, total: coverage.pageCount });
    return [limit, hint, warning].filter(Boolean).join(' ');
});
const isIncompleteCoverage = computed(() => Boolean(incompleteCoverageText.value));
const expandedPages = ref<Set<number>>(new Set());
let knownGroupPages = new Set<number>();
let previousSearchQuery = '';

const searchSummaryText = computed(() =>
    formatDocumentSearchResultsSummary({
        isSearching: Boolean(isSearching),
        query: submittedQuery.value,
        resultCount: results.length,
        t,
    }),
);

const groupedResults = computed(() => {
    if (!isActive || results.length === 0) {
        return [];
    }
    const groups = groupBy(
        results.map((match, resultIndex) => ({
            match,
            resultIndex,
        })),
        (result) => result.match.pageIndex,
    );

    return Object.entries(groups).map(([pageIndex, matches]) => ({
        pageIndex: Number(pageIndex),
        matches,
    }));
});

type TSearchVirtualRow =
    | {
          kind: 'group';
          key: string;
          pageIndex: number;
          matchCount: number;
      }
    | {
          kind: 'match';
          key: string;
          pageIndex: number;
          match: IDocumentSearchMatch;
          resultIndex: number;
      };

type TRenderedSearchRow =
    | {
          kind: 'group';
          key: string;
          pageIndex: number;
          pageNumber: number;
          expanded: boolean;
          label: string;
      }
    | {
          kind: 'match';
          key: string;
          match: IDocumentSearchMatch;
          resultIndex: number;
          isActive: boolean;
          pageNumber: number;
          pageMatchNumber: number;
      };

const rangeSummaryText = computed(() => {
    if (isSearching) {
        return '';
    }
    const firstMatchIndex = results[0]?.matchIndex ?? 0;
    if (!isTruncated.value && firstMatchIndex <= 0) {
        return '';
    }
    return t('searchResults.showingRange', {
        start: firstMatchIndex + 1,
        end: (results.at(-1)?.matchIndex ?? 0) + 1,
    });
});

const flattenedRows = computed<TSearchVirtualRow[]>(() =>
    groupedResults.value.flatMap((group) => {
        const header: TSearchVirtualRow = {
            kind: 'group',
            key: `group-${group.pageIndex}`,
            pageIndex: group.pageIndex,
            matchCount: group.matches.length,
        };
        if (!expandedPages.value.has(group.pageIndex)) {
            return [header];
        }
        return [
            header,
            ...group.matches.map(({ match, resultIndex }): TSearchVirtualRow => ({
                kind: 'match',
                key: `match-${resultIndex}`,
                pageIndex: group.pageIndex,
                match,
                resultIndex,
            })),
        ];
    }),
);

const {
    list: virtualRows,
    containerProps,
    wrapperProps,
} = useVirtualList(flattenedRows, {
    itemHeight: (index) =>
        flattenedRows.value[index]?.kind === 'group' ? searchVirtualRowHeightsPx.group : searchVirtualRowHeightsPx.match,
    overscan: 8,
});
const searchResultsList = containerProps.ref;
const renderedRows = computed<TRenderedSearchRow[]>(() =>
    virtualRows.value.map(({ data }) => {
        if (data.kind === 'group') {
            const pageNumber = data.pageIndex + 1;
            return {
                kind: 'group',
                key: data.key,
                pageIndex: data.pageIndex,
                pageNumber,
                expanded: expandedPages.value.has(data.pageIndex),
                label: t('searchResults.pageWithCount', {
                    page: formatPageIndicatorWithOptions(pageNumber, pageLabels ?? null),
                    count: data.matchCount,
                }),
            };
        }
        return {
            kind: 'match',
            key: data.key,
            match: data.match,
            resultIndex: data.resultIndex,
            isActive: data.resultIndex === currentResultIndex,
            pageNumber: data.match.pageIndex + 1,
            pageMatchNumber: (data.match.pageMatchIndex ?? data.match.matchIndex) + 1,
        };
    }),
);

function goToResult(resultIndex: number) {
    emit('goToResult', resultIndex);
}

const isQueryTooShort = computed(() => {
    const min = minQueryLength.value;
    if (!min || !submittedQuery.value) {
        return false;
    }
    return submittedQuery.value.length < min;
});

const progressText = computed(() => {
    if (!searchProgress || searchProgress.total === 0) {
        return '';
    }

    const total = searchProgress.total;
    const processed = Math.min(searchProgress.processed, total);
    return t('searchResults.pagesProgress', {
        processed,
        total,
    });
});

const searchProgressPercent = computed(() => {
    if (!searchProgress || !Number.isFinite(searchProgress.total) || searchProgress.total <= 0) {
        return null;
    }

    const total = Math.max(1, Math.trunc(searchProgress.total));
    const processed = Number.isFinite(searchProgress.processed) ? Math.min(Math.max(Math.trunc(searchProgress.processed), 0), total) : 0;
    return (processed / total) * 100;
});

function virtualRowHeight(row: TSearchVirtualRow) {
    return searchVirtualRowHeightsPx[row.kind];
}

function revealVirtualRowSpan(startIndex: number, endIndex: number) {
    const listElement = searchResultsList.value;
    if (!listElement || !listElement.isConnected) {
        return false;
    }
    const nextScrollTop = resolveVirtualRowRevealScrollTop({
        rowHeights: flattenedRows.value.map(virtualRowHeight),
        startIndex,
        endIndex,
        scrollTop: listElement.scrollTop,
        clientHeight: listElement.clientHeight,
    });
    if (nextScrollTop === null) {
        return false;
    }
    listElement.scrollTop = nextScrollTop;
    listElement.dispatchEvent(new Event('scroll'));
    return true;
}

async function togglePage(pageIndex: number) {
    const isExpanding = !expandedPages.value.has(pageIndex);
    if (isExpanding) {
        expandedPages.value.add(pageIndex);
    } else {
        expandedPages.value.delete(pageIndex);
    }
    if (!isExpanding) {
        return;
    }
    await nextTick();
    if (!expandedPages.value.has(pageIndex)) {
        return;
    }
    const groupIndex = flattenedRows.value.findIndex((row) => row.kind === 'group' && row.pageIndex === pageIndex);
    if (groupIndex < 0) {
        return;
    }
    const group = flattenedRows.value[groupIndex];
    const matchCount = group?.kind === 'group' ? group.matchCount : 0;
    revealVirtualRowSpan(groupIndex, groupIndex + matchCount);
}

watch(
    () => [isActive, submittedQuery.value, groupedResults.value] as const,
    ([active, query, groups]) => {
        if (!active) {
            return;
        }
        const nextGroupPages = new Set(groups.map((group) => group.pageIndex));

        if (query !== previousSearchQuery) {
            previousSearchQuery = query;
            knownGroupPages = nextGroupPages;
            const firstPage = groups[0]?.pageIndex;
            expandedPages.value = firstPage === undefined ? new Set() : new Set([firstPage]);
            return;
        }

        const currentExpanded = expandedPages.value;
        let changed = false;
        const nextExpandedPages = new Set<number>();
        for (const pageIndex of currentExpanded) {
            if (nextGroupPages.has(pageIndex)) {
                nextExpandedPages.add(pageIndex);
            } else {
                changed = true;
            }
        }
        nextGroupPages.forEach((pageIndex) => {
            if (!knownGroupPages.has(pageIndex)) {
                if (!nextExpandedPages.has(pageIndex)) {
                    changed = true;
                }
                nextExpandedPages.add(pageIndex);
            }
        });

        knownGroupPages = nextGroupPages;
        if (changed) {
            expandedPages.value = nextExpandedPages;
        }
    },
    { immediate: true },
);

watch(
    () => [isActive, currentResultNavigationId] as const,
    async ([active, nextNavigationId], _previous, onCleanup) => {
        if (!active || nextNavigationId <= 0) {
            return;
        }

        let cancelled = false;
        onCleanup(() => {
            cancelled = true;
        });

        const nextIndex = currentResultIndex;
        const resultCount = results.length;
        if (resultCount <= 0 || nextIndex < 0 || nextIndex >= resultCount) {
            return;
        }

        const currentResult = results[nextIndex];
        if (!currentResult) {
            return;
        }

        if (nextNavigationId !== currentResultNavigationId) {
            return;
        }

        expandedPages.value.add(currentResult.pageIndex);

        await nextTick();
        if (cancelled || nextNavigationId !== currentResultNavigationId) {
            return;
        }

        const virtualIndex = flattenedRows.value.findIndex((row) => row.kind === 'match' && row.resultIndex === nextIndex);
        if (virtualIndex >= 0) {
            revealVirtualRowSpan(virtualIndex, virtualIndex);
        }
    },
);
</script>

<style scoped>
.document-search-results-list-shell {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-height: 0;
}

.document-search-results-header-spinner {
    flex-shrink: 0;
}

.document-search-results {
    display: flex;
    flex: 1 1 0;
    min-height: 0;
    flex-direction: column;
    overflow: hidden;
}

.document-search-results-virtual-match {
    box-sizing: border-box;
    height: calc(var(--app-search-virtual-row-height) * var(--app-ui-scale));
    overflow: hidden;
}

.document-search-results-header {
    display: flex;
    min-width: 0;
    min-height: var(--app-control-height-md);
    align-items: center;
    gap: var(--app-sidebar-row-gap);
    padding: var(--app-sidebar-row-padding-block) var(--app-sidebar-row-padding-inline);
    font-size: var(--app-sidebar-caption-font-size);
    color: var(--app-text-muted);
    border-bottom: 1px solid var(--app-border);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
}

.document-search-results-header-summary {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.document-search-results-header-progress {
    flex: 0 0 auto;
    margin-left: 0;
    color: var(--app-text-dimmed);
}

.document-search-results-progress-bar {
    height: var(--app-search-progress-height);
    border-radius: 0;
}

.document-search-results-progress-bar.is-idle {
    visibility: hidden;
}

.document-search-results-truncated {
    padding: var(--app-sidebar-row-padding-block) var(--app-sidebar-row-padding-inline);
    font-size: var(--app-sidebar-caption-font-size);
    color: var(--app-text-dimmed);
}

.document-search-results-coverage {
    padding: var(--app-sidebar-row-padding-block) var(--app-sidebar-row-padding-inline);
    font-size: var(--app-sidebar-caption-font-size);
    color: var(--app-text-muted);
}

.document-search-results-list {
    flex: 1;
    min-height: 0;
    overflow: auto;
}

.document-search-results-group-toggle {
    display: flex;
    box-sizing: border-box;
    width: 100%;
    height: calc(var(--app-search-virtual-group-row-height) * var(--app-ui-scale));
    align-items: center;
    gap: var(--app-sidebar-row-gap);
    border: none;
    background: color-mix(in oklab, var(--app-bg-muted) 55%, transparent 45%);
    padding: var(--app-sidebar-row-padding-block) var(--app-sidebar-row-padding-inline);
    text-align: left;
    color: var(--app-text);
    font-size: var(--app-sidebar-row-font-size);
    font-weight: 600;
    cursor: pointer;
    overflow: hidden;
    white-space: nowrap;
}

.document-search-results-group-chevron {
    transition: transform var(--app-transition-standard);
}

.document-search-results-group-chevron.is-open {
    transform: rotate(90deg);
}

.document-search-results-group-label {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}
</style>
