<template>
    <section
        class="start-recent"
        :aria-labelledby="recentFilesHeadingId"
    >
        <header class="recent-header">
            <h2
                :id="recentFilesHeadingId"
                class="recent-title"
            >
                {{ t('emptyState.recentFiles') }}
            </h2>
            <div class="recent-controls">
                <AppSearchInput
                    v-model="recentSearch"
                    class="recent-search"
                    color="neutral"
                    variant="outline"
                    size="sm"
                    type="search"
                    icon="i-ph-magnifying-glass"
                    :placeholder="t('search.placeholder')"
                    :aria-label="t('emptyState.searchRecentFiles')"
                />
                <AppButton
                    class="recent-clear"
                    color="neutral"
                    variant="ghost"
                    icon="i-ph-trash"
                    :disabled="recentFiles.length === 0"
                    :aria-label="t('emptyState.clearRecentFiles')"
                    :label="t('emptyState.clearHistory')"
                    @click="requestClearRecent"
                />
            </div>
        </header>

        <div
            v-if="shouldShowRecentTable"
            class="recent-table app-scrollbar app-scroll-region--balanced"
            :class="{ 'recent-table--compact': !shouldShowRecentLocationColumn }"
            role="table"
            :aria-busy="!recentFilesResolved"
        >
            <div
                class="recent-row recent-row--head"
                role="row"
            >
                <span
                    role="columnheader"
                    class="recent-col recent-col--name"
                    >{{ t('emptyState.columnName') }}</span
                >
                <span
                    v-if="shouldShowRecentLocationColumn"
                    role="columnheader"
                    class="recent-col recent-col--location"
                >
                    {{ t('emptyState.columnLocation') }}
                </span>
                <span
                    role="columnheader"
                    class="recent-col recent-col--time"
                    >{{ t('emptyState.columnOpened') }}</span
                >
                <span
                    class="recent-col recent-col--actions"
                    aria-hidden="true"
                />
            </div>
            <template v-if="!recentFilesResolved">
                <div
                    v-for="index in recentSkeletonRows"
                    :key="`recent-skeleton-${index}`"
                    class="recent-row recent-row--data recent-row--skeleton"
                    role="row"
                >
                    <span
                        class="recent-col recent-col--name"
                        role="cell"
                    >
                        <span
                            class="recent-skeleton-icon"
                            aria-hidden="true"
                        />
                        <span
                            class="recent-skeleton-line recent-skeleton-line--name"
                            aria-hidden="true"
                        />
                    </span>
                    <span
                        v-if="shouldShowRecentLocationColumn"
                        class="recent-col recent-col--location"
                        role="cell"
                    >
                        <span
                            class="recent-skeleton-line recent-skeleton-line--location"
                            aria-hidden="true"
                        />
                    </span>
                    <span
                        class="recent-col recent-col--time"
                        role="cell"
                    >
                        <span
                            class="recent-skeleton-line recent-skeleton-line--time"
                            aria-hidden="true"
                        />
                    </span>
                    <span
                        class="recent-col recent-col--actions"
                        role="cell"
                    />
                </div>
            </template>
            <div
                v-for="row in renderedRecentFiles"
                v-else
                :key="row.key"
                class="recent-row recent-row--data"
                role="row"
                :class="{ 'is-disabled': row.disabled }"
                :aria-busy="row.disabled ? 'true' : undefined"
                :data-recent-open-actionable="row.actionableAttr"
                :data-recent-open-ready="row.readyAttr"
                :data-recent-source="row.source"
                @pointerdown="pressRecent(row.file, $event)"
                @click="openRecentFromRow(row.file, $event)"
            >
                <span
                    class="recent-col recent-col--name"
                    role="cell"
                >
                    <AppTooltip
                        :text="row.file.fileName"
                        usefulness="overflow"
                    >
                        <button
                            type="button"
                            class="recent-open"
                            :disabled="row.disabled"
                            @click.stop="openRecent(row.file, $event)"
                        >
                            <span
                                class="recent-file-icon"
                                aria-hidden="true"
                            >
                                <FileTypeIcon :kind="row.fileKind" />
                            </span>
                            <span class="recent-file-details">
                                <span class="recent-file-name">
                                    <span class="recent-file-name-prefix">{{ row.namePrefix }}</span>
                                    <span class="recent-file-name-suffix">{{ row.nameSuffix }}</span>
                                </span>
                                <span
                                    v-if="row.file.unavailable"
                                    class="recent-unavailable"
                                >
                                    <AppIcon
                                        name="i-ph-warning"
                                        class="recent-unavailable-icon"
                                        aria-hidden="true"
                                    />
                                    {{ t('emptyState.fileUnavailable') }}
                                </span>
                            </span>
                        </button>
                    </AppTooltip>
                </span>
                <span
                    v-if="shouldShowRecentLocationColumn"
                    class="recent-col recent-col--location"
                    role="cell"
                >
                    <button
                        v-if="row.canReveal"
                        type="button"
                        class="recent-location recent-location--reveal"
                        :aria-label="`${t('status.showInFolder')}: ${row.source}`"
                        :title="row.source"
                        @click.stop="revealRecent(row.file)"
                    >
                        <AppIcon
                            name="i-ph-folder"
                            class="recent-location-icon"
                            aria-hidden="true"
                        />
                        <span class="recent-location-path recent-location-path--folder">
                            <bdi dir="ltr">{{ row.parentFolder }}</bdi>
                        </span>
                    </button>
                    <AppTooltip
                        v-else
                        :text="t('emptyState.locationBrowser')"
                        usefulness="overflow"
                    >
                        <span class="recent-location recent-location--static">
                            <AppIcon
                                name="i-ph-globe"
                                class="recent-location-icon"
                                aria-hidden="true"
                            />
                            <span class="recent-location-path">{{ t('emptyState.locationBrowser') }}</span>
                        </span>
                    </AppTooltip>
                </span>
                <span
                    class="recent-col recent-col--time"
                    role="cell"
                >
                    <AppTooltip
                        :text="row.relativeTime"
                        usefulness="overflow"
                    >
                        <span class="recent-time-text">{{ row.relativeTime }}</span>
                    </AppTooltip>
                </span>
                <span
                    class="recent-col recent-col--actions"
                    role="cell"
                >
                    <button
                        type="button"
                        class="recent-action recent-action--remove"
                        :aria-label="t('emptyState.removeFromRecent')"
                        :title="t('emptyState.removeFromRecent')"
                        @click.stop="removeRecent(row.file)"
                    >
                        <AppIcon name="i-ph-x" />
                    </button>
                </span>
            </div>
        </div>

        <!-- A list that could not load says so in its own box, where its rows would be. -->
        <div
            v-else-if="recentFilesError"
            class="recent-empty"
            data-testid="recent-load-error"
        >
            <AppIcon
                name="i-ph-warning-circle"
                class="recent-empty-icon"
            />
            <p>{{ t('errors.recent.load') }}</p>
            <AppButton
                color="neutral"
                variant="outline"
                size="sm"
                :label="t('common.retry')"
                @click="emit('retry-recent')"
            />
        </div>
        <div
            v-else
            class="recent-empty"
        >
            <AppIcon
                :name="recentFiles.length === 0 ? 'i-ph-folder-open' : 'i-ph-magnifying-glass'"
                class="recent-empty-icon"
            />
            <p>{{ recentFiles.length === 0 ? t('emptyState.noRecentFiles') : t('emptyState.noSearchResults') }}</p>
        </div>

        <footer
            v-if="shouldShowRecentTable"
            class="recent-footer"
        >
            <span class="recent-count">{{ recentItemsLabel }}</span>
            <!-- A refresh that failed while older rows still show says so here, in the list's own footer. -->
            <span
                v-if="recentFilesResolved && recentFilesError"
                class="recent-refresh-failed"
                data-testid="recent-refresh-error"
            >
                <AppIcon
                    name="i-ph-warning-circle"
                    class="recent-refresh-failed-icon"
                />
                <span>{{ t('errors.recent.load') }}</span>
                <AppButton
                    color="neutral"
                    variant="link"
                    size="xs"
                    :label="t('common.retry')"
                    @click="emit('retry-recent')"
                />
            </span>
        </footer>
    </section>

    <AppModal
        :open="clearHistoryDialogOpen"
        :title="t('emptyState.clearHistoryConfirmTitle')"
        @update:open="clearHistoryDialogOpen = $event"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('emptyState.clearHistoryConfirmDescription') }}
            </span>
        </template>

        <template #body>
            <div class="clear-history-confirm">
                <span
                    class="clear-history-confirm-icon"
                    aria-hidden="true"
                >
                    <AppIcon name="i-ph-warning" />
                </span>
                <p class="recent-dialog-text">
                    {{ t('emptyState.clearHistoryConfirmDescription') }}
                </p>
            </div>
        </template>

        <template #footer="{ close }">
            <AppButton
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                @click="close"
            />
            <AppButton
                :label="t('emptyState.clearHistoryConfirmAction')"
                color="error"
                @click="confirmClearRecent"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useDocumentVisibility, useEventListener, useIntervalFn, useMounted } from '@vueuse/core';
import type { IRecentFile } from '@contracts/shared';
import { formatRelativeTime } from '@app/utils/formatters';
import { isBrowserDocumentRef } from '@app/utils/documentRef';
import { isBrowserPlatformActive } from '@app/utils/platform';
import FileTypeIcon from '@app/components/icons/FileTypeIcon.vue';
import { getDocumentKindFromPath } from '@app/utils/supportedDocumentPaths';
import AppSearchInput from '@app/components/AppSearchInput.vue';

// Start's Recent Files list: search, rows and the clear-history confirmation.
// Opening, removing and revealing go to the host through Start.
const {
    recentFiles,
    recentFilesResolved = true,
    recentFilesError = null,
    isRecentOpenReady = () => true,
    isVisible = true,
} = defineProps<{
    recentFiles: IRecentFile[];
    recentFilesResolved?: boolean | undefined;
    recentFilesError?: string | null | undefined;
    isRecentOpenReady?: ((file: IRecentFile) => boolean) | undefined;
    /** Whether the list is on screen; the host keeps it mounted while hidden. */
    isVisible?: boolean | undefined;
}>();
const emit = defineEmits<{
    'press-recent': [file: IRecentFile];
    /** `follow` takes the open the host started, which ends the row's pending state. */
    'open-recent': [file: IRecentFile, pressed: boolean, follow: (opening: Promise<unknown>) => void];
    'remove-recent': [file: IRecentFile];
    'reveal-recent': [file: IRecentFile];
    'clear-recent': [];
    'retry-recent': [];
}>();
const { t } = useTypedI18n();
// Placeholder rows shown while Electron reads its Recent Files list from main.
const recentSkeletonRows = 5;
const RECENT_FILE_TAIL_LENGTH = 24;

const recentFilesHeadingId = useId();

// Start owns the query, so it survives a visit to Combine or Settings.
const recentSearch = defineModel<string>('search', { default: '' });

const clearHistoryDialogOpen = ref(false);
const recentFilesBeforeOpen = shallowRef<readonly IRecentFile[] | null>(null);

function displayRecentFileName(fileName: string) {
    if (fileName.length <= RECENT_FILE_TAIL_LENGTH + 8) {
        return {
            prefix: fileName,
            suffix: '',
        };
    }

    return {
        prefix: fileName.slice(0, -RECENT_FILE_TAIL_LENGTH),
        suffix: fileName.slice(-RECENT_FILE_TAIL_LENGTH),
    };
}
const displayedRecentFiles = computed(() => recentFilesBeforeOpen.value ?? recentFiles);
const filteredRecentFiles = computed(() => {
    const query = recentSearch.value.trim().toLocaleLowerCase();
    if (!query) {
        return displayedRecentFiles.value;
    }
    return displayedRecentFiles.value.filter((file) => {
        const haystack = `${file.fileName} ${String(file.originalPath)}`.toLocaleLowerCase();
        return haystack.includes(query);
    });
});
const shouldShowRecentTable = computed(() => !recentFilesResolved || filteredRecentFiles.value.length > 0);
const shouldShowRecentLocationColumn = computed(() => !isBrowserPlatformActive());
const recentItemsLabel = computed(() =>
    recentFilesResolved ? t('emptyState.itemsCount', { count: filteredRecentFiles.value.length }) : t('common.loading'),
);

// The Opened column is measured against this clock, not the time of the last
// render. It ticks only while the list is on screen, catches up as soon as the
// list is shown again or its window regains focus, and stops when hidden.
const RELATIVE_TIME_REFRESH_MS = 30_000;
const now = ref(Date.now());
function refreshNow() {
    now.value = Date.now();
}
const isMounted = useMounted();
const documentVisibility = useDocumentVisibility();
const isClockRunning = computed(() => isMounted.value && isVisible && documentVisibility.value === 'visible');
const relativeTimeClock = useIntervalFn(refreshNow, RELATIVE_TIME_REFRESH_MS, {
    immediate: false,
    immediateCallback: true,
});
watch(
    isClockRunning,
    (running) => {
        if (running) {
            relativeTimeClock.resume();
        } else {
            relativeTimeClock.pause();
        }
    },
    { immediate: true },
);
useEventListener('focus', () => {
    if (isClockRunning.value) {
        refreshNow();
    }
});

function formatRelativeTimeLocalized(timestamp: number, at: number) {
    return formatRelativeTime(
        timestamp,
        {
            yesterday: t('relativeTime.yesterday'),
            daysAgo: (count: number) => t('relativeTime.daysAgo', { count }),
            oneHourAgo: t('relativeTime.oneHourAgo'),
            hoursAgo: (count: number) => t('relativeTime.hoursAgo', { count }),
            oneMinuteAgo: t('relativeTime.oneMinuteAgo'),
            minutesAgo: (count: number) => t('relativeTime.minutesAgo', { count }),
            justNow: t('relativeTime.justNow'),
        },
        at,
    );
}

function getParentFolder(filePath: string) {
    const parts = filePath.split(/[\\/]/);
    parts.pop();
    const folderParts = parts.slice(-2);
    return folderParts.join('/');
}

function canRevealInFolder(file: IRecentFile) {
    return !isBrowserDocumentRef(file.originalPath);
}

function getFileKind(file: IRecentFile): ReturnType<typeof getDocumentKindFromPath> {
    return getDocumentKindFromPath(file.fileName);
}

interface IRenderedRecentFile {
    file: IRecentFile;
    key: IRecentFile['originalPath'];
    source: string;
    disabled: boolean;
    actionableAttr: 'true' | 'false';
    readyAttr: 'true' | 'false';
    fileKind: ReturnType<typeof getDocumentKindFromPath>;
    namePrefix: string;
    nameSuffix: string;
    canReveal: boolean;
    parentFolder: string;
    relativeTime: string;
}

const renderedRecentFiles = computed<IRenderedRecentFile[]>(() =>
    filteredRecentFiles.value.map((file): IRenderedRecentFile => {
        // The host predicate owns transaction conflicts, not a disabled-command gate.
        const ready = isRecentOpenReady(file);
        const nameParts = displayRecentFileName(file.fileName);
        const canReveal = canRevealInFolder(file);
        return {
            file,
            key: file.originalPath,
            source: String(file.originalPath),
            disabled: !ready,
            actionableAttr: ready ? 'true' : 'false',
            readyAttr: ready ? 'true' : 'false',
            fileKind: getFileKind(file),
            namePrefix: nameParts.prefix,
            nameSuffix: nameParts.suffix,
            canReveal,
            parentFolder: canReveal ? getParentFolder(file.originalPath) : '',
            relativeTime: formatRelativeTimeLocalized(file.timestamp, now.value),
        };
    }),
);

let pendingRecentOpenPath: string | null = null;

// A click opens on release; the press lets the host start work for that open
// sooner. A keyboard activation has no press, and its click's detail is 0.
// The row's other buttons reveal or remove the file, so their presses open
// nothing.
function pressRecent(file: IRecentFile, event: PointerEvent) {
    const button = event.target instanceof Element ? event.target.closest('button') : null;
    if (event.button === 0 && isRecentOpenReady(file) && (!button || button.classList.contains('recent-open'))) {
        emit('press-recent', file);
    }
}

function openRecent(file: IRecentFile, event: MouseEvent) {
    // Until the open of this row ends, a second click on it opens nothing and
    // the list keeps the order it had when clicked.
    if (pendingRecentOpenPath === file.originalPath) {
        return;
    }
    pendingRecentOpenPath = file.originalPath;
    recentFilesBeforeOpen.value ??= recentFiles.slice();
    const release = () => {
        if (pendingRecentOpenPath === file.originalPath) {
            recentFilesBeforeOpen.value = null;
            pendingRecentOpenPath = null;
        }
    };
    emit('open-recent', file, event.detail > 0, (opening) => void opening.then(release, release));
}

function openRecentFromRow(file: IRecentFile, event: MouseEvent) {
    if (isRecentOpenReady(file)) {
        openRecent(file, event);
    }
}

function revealRecent(file: IRecentFile) {
    emit('reveal-recent', file);
}

function removeRecent(file: IRecentFile) {
    emit('remove-recent', file);
}

function requestClearRecent() {
    if (recentFiles.length === 0) {
        return;
    }
    clearHistoryDialogOpen.value = true;
}

function confirmClearRecent() {
    clearHistoryDialogOpen.value = false;
    emit('clear-recent');
}
</script>

<style scoped>
.start-recent {
    --app-color-error-50: oklch(97.1% 0.013 17.38deg);
    --app-opacity-faint: 0.7;
    --app-start-row-action-hover-bg: color-mix(in oklab, var(--app-bg) 86%, var(--app-text) 14%);
    --app-start-row-remove-hover-bg: color-mix(in oklab, var(--app-bg) 78%, var(--app-text) 22%);
    --app-start-row-padding: var(--app-space-8xl) 0 var(--app-space-8xl) var(--app-space-13xl);
    --app-start-location-margin: calc(var(--app-space-2xl) * -1);
    --app-start-location-padding: var(--app-space-xs) var(--app-space-2xl);
    --app-start-empty-min-height: 14rem;
    --app-start-skeleton-name-width: min(25rem, 78%);
    --app-start-skeleton-location-width: 7.5rem;
    --app-start-skeleton-time-width: 5.75rem;
}

html.dark .start-recent {
    --app-start-row-action-hover-bg: color-mix(in oklab, var(--app-bg) 80%, var(--app-text) 20%);
    --app-start-row-remove-hover-bg: color-mix(in oklab, var(--app-bg) 70%, var(--app-text) 30%);
}

.recent-dialog-text {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.clear-history-confirm {
    display: flex;
    align-items: flex-start;
    gap: var(--app-space-9xl);
}

.clear-history-confirm-icon {
    display: inline-flex;
    width: var(--app-control-height-sm);
    height: var(--app-control-height-sm);
    flex: 0 0 auto;
    align-items: center;
    justify-content: center;
    border-radius: var(--app-radius-2xl);
    background: var(--app-color-error-50);
    color: var(--app-color-error-600);
}

.dark .clear-history-confirm-icon {
    background: color-mix(in oklab, var(--app-error) 18%, transparent);
    color: var(--app-color-error-400);
}

.start-recent {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--app-start-card-border);
    border-radius: var(--app-start-panel-radius);
    background: var(--app-start-card-bg);
    overflow: hidden;
    flex: 1 1 0;
    min-height: 0;
}

.recent-header {
    display: flex;
    align-items: center;
    gap: var(--app-start-recent-header-gap);
    flex: 0 0 auto;
    flex-wrap: wrap;
    justify-content: space-between;
    padding: var(--app-start-recent-header-padding);
}

.recent-title {
    margin: 0;
    flex: 0 0 auto;
    color: var(--app-text-highlighted);
    font-size: var(--app-text-size-title-sm);
    font-weight: var(--app-font-weight-heading);
    white-space: nowrap;
}

.recent-controls {
    display: flex;
    align-items: center;
    gap: var(--app-start-recent-controls-gap);
    flex: 1 1 auto;
    min-width: 0;
    justify-content: flex-end;
}

.recent-search {
    width: var(--app-start-search-width);
}

.recent-table {
    --recent-actions-width: calc(var(--app-action-size-sm) + var(--app-space-8xl));

    display: grid;
    grid-template-columns: minmax(0, 1.75fr) minmax(0, 1fr) var(--app-start-table-time-width) var(--recent-actions-width);
    column-gap: var(--app-space-12xl);
    grid-auto-rows: min-content;
    align-content: start;
    border-top: 1px solid var(--app-start-row-divider);
    flex: 1 1 0;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
}

.recent-table--compact {
    grid-template-columns: minmax(0, 1fr) var(--app-start-table-time-width) var(--recent-actions-width);
}

.recent-row {
    display: grid;
    grid-template-columns: subgrid;
    grid-column: 1 / -1;
    align-items: center;
    width: 100%;
    padding: var(--app-start-row-padding);
    border-bottom: 1px solid var(--app-start-row-divider);
    text-align: left;
    background: transparent;
    transition: background-color var(--app-transition-fast);
}

.recent-row:last-child {
    border-bottom: 0;
}

.recent-row--head {
    position: sticky;
    top: 0;
    z-index: var(--app-z-local-raised);
    padding-block: var(--app-space-2xl);
    background: color-mix(in oklab, var(--app-bg) 92%, var(--app-bg-muted) 8%);
}

.recent-row--head .recent-col {
    color: var(--app-text-dimmed);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: 0;
    text-transform: none;
}

/* A data row draws its divider as an inset shadow, so a row is equally tall
   whether or not it is the last one: a placeholder row followed by hidden
   placeholders and the real row that replaces it measure the same. */
.recent-row--data {
    border: 0;
    box-shadow: inset 0 -1px var(--app-start-row-divider);
    cursor: default;
    color: var(--app-text);
}

.recent-row--data:last-child {
    box-shadow: none;
}

@media (hover: hover) {
    .recent-row--data:hover:not(.is-disabled, :has(.recent-action:hover), :has(.recent-location--reveal:hover)) {
        background: var(--app-start-row-hover-bg);
    }
}

.recent-open:focus-visible {
    outline: 2px solid color-mix(in oklab, var(--app-primary) 55%, transparent);
    outline-offset: 1px;
}

.recent-row--data.is-disabled {
    background: var(--app-start-row-hover-bg);
    opacity: var(--app-opacity-muted);
}

.recent-row--skeleton {
    cursor: default;
    pointer-events: none;
}

.recent-col {
    min-width: 0;
}

.recent-col--name {
    display: flex;
    align-items: center;
    gap: var(--app-start-recent-header-gap);
    min-width: 0;
}

.recent-open {
    display: flex;
    align-items: center;
    gap: var(--app-start-recent-header-gap);
    width: 100%;
    min-width: 0;
    padding: 0;
    border: 0;
    background: transparent;
    color: inherit;
    text-align: left;
    cursor: pointer;
}

.recent-open:disabled {
    cursor: default;
}

.recent-col--location {
    display: flex;
    align-items: center;
    min-width: 0;
}

.recent-row--data .recent-col--location {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-secondary);
}

.recent-location {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-2xl);
    min-width: 0;
    max-width: 100%;
    margin-left: var(--app-start-location-margin);
    padding: var(--app-start-location-padding);
    border: 0;
    border-radius: var(--app-control-radius);
    background: transparent;
    color: var(--app-text-muted);
}

.recent-location--reveal {
    cursor: pointer;
    transition:
        background-color var(--app-transition-quick),
        color var(--app-transition-quick);
}

@media (hover: hover) {
    .recent-location--reveal:hover {
        background: var(--app-start-row-action-hover-bg);
        color: var(--app-text);
    }
}

.recent-location--reveal:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 1px;
}

.recent-location-icon {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    flex: 0 0 auto;
    color: currentcolor;
}

.recent-location-path {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

/* Clip the beginning, not the folder that distinguishes two locations.
   The isolated path inside keeps its own reading order. */
.recent-location-path--folder {
    direction: rtl;
    text-align: left;
}

.recent-col--time {
    text-align: end;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.recent-time-text {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.recent-row--data .recent-col--time {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-meta);
}

.recent-col--actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--app-space-2xl);
    padding-inline-end: var(--app-space-8xl);
}

.recent-file-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--app-document-icon-width);
    height: var(--app-document-icon-height);
    flex: 0 0 auto;
}

.recent-file-details {
    display: flex;
    flex-direction: column;
    min-width: 0;
}

.recent-unavailable {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-xs);
    color: var(--app-text);
    font-size: var(--app-text-size-meta);
    line-height: var(--app-line-height-text);
}

.recent-unavailable-icon {
    flex: none;
    color: var(--app-warning);
}

.recent-file-name {
    display: flex;
    min-width: 0;
    color: var(--app-text);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
}

.recent-file-name-prefix {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.recent-file-name-suffix {
    flex: 0 0 auto;
    white-space: nowrap;
}

/* Phones: Android text zoom leaves a handful of characters per line, so show the
   whole name over up to two lines instead of cutting it to one. */
html[data-shell-layout='compact'] .recent-file-details {
    .recent-file-name {
        display: -webkit-box;
        overflow: hidden;
        overflow-wrap: anywhere;
        -webkit-box-orient: vertical;
        -webkit-line-clamp: 2;
        line-clamp: 2;
    }

    .recent-file-name-prefix,
    .recent-file-name-suffix {
        display: inline;
        overflow: visible;
        text-overflow: clip;
        white-space: normal;
    }
}

.recent-skeleton-icon,
.recent-skeleton-line {
    position: relative;
    display: block;
    overflow: hidden;
    border-radius: var(--app-radius-sm);
    background: color-mix(in oklab, var(--app-bg-muted) 86%, var(--app-border) 14%);
}

.recent-skeleton-icon::after,
.recent-skeleton-line::after {
    position: absolute;
    inset: 0;
    content: '';
    background: linear-gradient(90deg, transparent, color-mix(in oklab, var(--app-bg) 54%, transparent), transparent);
    animation: recent-skeleton-shimmer 1.2s ease-in-out infinite;
    transform: translateX(-100%);
}

.recent-skeleton-icon {
    width: var(--app-document-icon-width);
    height: var(--app-document-icon-height);
    flex: 0 0 auto;
}

.recent-skeleton-line {
    height: var(--app-space-9xl);
}

.recent-skeleton-line--name {
    width: var(--app-start-skeleton-name-width);
}

.recent-skeleton-line--location {
    width: var(--app-start-skeleton-location-width);
}

.recent-skeleton-line--time {
    width: var(--app-start-skeleton-time-width);
    margin-left: auto;
}

.recent-action {
    display: inline-flex;
    flex-shrink: 0;
    align-items: center;
    justify-content: center;
    width: var(--app-action-size-sm);
    height: var(--app-action-size-sm);
    border: 0;
    border-radius: var(--app-radius-sm);
    background: transparent;
    color: var(--app-text-dimmed);
    cursor: pointer;
    transition:
        background-color var(--app-transition-quick),
        color var(--app-transition-quick);
}

.recent-action :deep(.iconify) {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
}

@media (hover: hover) {
    .recent-action:hover {
        background: var(--app-start-row-action-hover-bg);
        color: var(--app-text);
    }
}

.recent-action:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 1px;
}

.recent-action--remove {
    color: var(--app-text-dimmed);
}

@media (hover: hover) {
    .recent-action--remove:hover {
        background: var(--app-start-row-remove-hover-bg);
        color: var(--app-text);
    }
}

.recent-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-7xl);
    flex: 1 1 auto;
    min-height: var(--app-start-empty-min-height);
    border-top: 1px solid var(--app-start-row-divider);
    color: var(--app-text-muted);
    text-align: center;
}

.recent-empty p {
    margin: 0;
    font-size: var(--app-text-size-body);
}

.recent-empty-icon {
    width: var(--app-document-icon-height);
    height: var(--app-document-icon-height);
    color: var(--app-text-dimmed);
    opacity: var(--app-opacity-faint);
}

.recent-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-12xl);
    flex: 0 0 auto;
    padding: var(--app-start-footer-padding);
    border-top: 1px solid var(--app-start-row-divider);
    background: color-mix(in oklab, var(--app-bg) 96%, var(--app-bg-muted) 4%);
}

.recent-count {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-secondary);
}

.recent-refresh-failed {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
    min-width: 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-secondary);
}

.recent-refresh-failed-icon {
    flex: none;
    color: var(--app-warning);
}

@keyframes recent-skeleton-shimmer {
    100% {
        transform: translateX(100%);
    }
}

html.app-low-graphics .recent-skeleton-icon::after,
html.app-low-graphics .recent-skeleton-line::after {
    animation: none;
}

@media (prefers-reduced-motion: reduce) {
    .recent-skeleton-icon::after,
    .recent-skeleton-line::after {
        animation: none;
    }
}

@container (max-width: 40rem) {
    .recent-table {
        column-gap: var(--app-space-8xl);
    }

    .recent-col--location {
        display: none;
    }

    .recent-row--head .recent-col--location {
        display: none;
    }

    /* On a phone or tablet Start scrolls as one page (PdfEmptyState): the list
       takes the height of its rows instead of scrolling inside the page. The
       same rules repeat below for coarse pointers and a short Start pane. */
    .start-recent,
    .recent-table {
        height: auto;
        flex: 0 0 auto;
        overflow: visible;
    }

    /* Pinned to the page instead of the list, the column header would float
       over rows. Without an inset it scrolls away with the table. */
    .recent-row--head {
        top: auto;
    }

    /* Rows are a list, not a table: the file name takes the width and the
       time sits under it. The column header stays for screen readers only. */
    .recent-table {
        position: relative;
    }

    .recent-row--head {
        position: absolute;
        width: var(--app-divider-width);
        height: var(--app-hairline-height);
        padding: 0;
        overflow: hidden;
        clip-path: inset(50%);
        white-space: nowrap;
    }

    .recent-table,
    .recent-table--compact {
        grid-template-columns: minmax(0, 1fr) var(--recent-actions-width);
    }

    .recent-row--data {
        grid-template-areas:
            'name actions'
            'time actions';
    }

    .recent-row--data .recent-col--name {
        grid-area: name;
    }

    .recent-row--data .recent-open {
        align-items: center;
        justify-content: flex-start;
    }

    /* The time has its own grid row on phones, so the name needs no space reserved below it. */
    .recent-row--data .recent-file-details {
        line-height: var(--app-line-height-body);
    }

    .recent-row--data .recent-col--time {
        grid-area: time;
        padding-inline-start: calc(var(--app-document-icon-width) + var(--app-start-recent-header-gap));
        line-height: var(--app-line-height-text);
        text-align: start;
        pointer-events: none;
    }

    .recent-row--data .recent-col--actions {
        grid-area: actions;
    }

    /* The Start rail already shows the count. */
    .recent-footer:not(:has(.recent-refresh-failed)) {
        display: none;
    }
}

@container (max-width: 520px) {
    /* The trash icon alone; its accessible name stays. */
    .recent-clear :deep([data-slot='label']) {
        display: none;
    }

    .recent-search {
        flex: 1 1 var(--app-start-search-min-width);
        width: auto;
        min-width: 0;
    }

    .recent-clear {
        flex: 0 0 auto;
    }
}

@media (pointer: coarse) {
    .start-recent,
    .recent-table {
        height: auto;
        flex: 0 0 auto;
        overflow: visible;
    }

    /* Pinned to the page instead of the list, the column header would float
       over rows. Without an inset it scrolls away with the table. */
    .recent-row--head {
        top: auto;
    }
}

/* Start's own pane, when too short for a list that scrolls inside it (PdfEmptyState). */
@container start-pane (max-height: 32rem) {
    .start-recent,
    .recent-table {
        height: auto;
        flex: 0 0 auto;
        overflow: visible;
    }

    /* Pinned to the page instead of the list, the column header would float
       over rows. Without an inset it scrolls away with the table. */
    .recent-row--head {
        top: auto;
    }
}

/* A phone shows Recent as a flat section on the page margin, like the open
   actions above it, instead of a card running into the screen edges. */
html[data-shell-layout='compact'] .start-recent {
    border: 0;
    border-radius: 0;
    background: transparent;

    .recent-header {
        padding-inline: var(--app-compact-page-inset);
    }

    .recent-title {
        font-size: var(--app-compact-title-size);
        line-height: 1.2;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .start-recent {
        --app-action-size-sm: var(--app-compact-touch-target);
        --app-start-recent-header-padding: var(--app-space-9xl);

        .recent-title {
            max-inline-size: 100%;
            white-space: normal;
            overflow-wrap: anywhere;
        }

        .recent-search {
            --app-input-placeholder-padding-inline-end: var(--app-space-3xl);
            --app-input-placeholder-text-overflow: ellipsis;
        }

        & :deep(button),
        & :deep(input) {
            min-block-size: var(--app-compact-touch-target);
        }

        & :deep(button) {
            min-inline-size: var(--app-compact-touch-target);
        }

        & :deep(button:not(.recent-open)) {
            justify-content: center;
        }

        & :deep(button [data-slot='label']) {
            white-space: normal;
            overflow: visible;
            overflow-wrap: break-word;
            text-overflow: clip;
        }
    }
}
</style>
