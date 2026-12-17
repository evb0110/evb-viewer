<template>
    <form
        class="compact-search"
        role="search"
        @submit.prevent="submit"
        @keydown.esc.stop.prevent="emit('close')"
    >
        <button
            type="button"
            :aria-label="t('mobile.searchBack')"
            @click="emit('close')"
        >
            <AppIcon name="i-ph-arrow-left" />
        </button>
        <div class="compact-search-field">
            <input
                ref="input"
                type="search"
                enterkeyhint="search"
                :value="session.query.value"
                :aria-label="t('menu.find')"
                @input="readInput"
            />
            <button
                v-if="session.query.value"
                type="button"
                :aria-label="t('search.clearSearchLabel')"
                @click="clear"
            >
                <AppIcon name="i-ph-x" />
            </button>
        </div>
        <output
            aria-live="polite"
            :class="{ 'is-message': position && !total }"
            >{{ position }}</output
        >
        <button
            type="button"
            :aria-label="t('search.previousMatchLabel')"
            :disabled="!total"
            @click="session.navigate('previous')"
        >
            <AppIcon name="i-ph-caret-up" />
        </button>
        <button
            type="button"
            :aria-label="t('search.nextMatchLabel')"
            :disabled="!total"
            @click="session.navigate('next')"
        >
            <AppIcon name="i-ph-caret-down" />
        </button>
    </form>
</template>

<script setup lang="ts">
import type { IDocumentSearchSession } from '@app/modules/document-viewer/public/search';

const { session } = defineProps<{ session: IDocumentSearchSession }>();
const emit = defineEmits<{ close: [] }>();
const { t } = useTypedI18n();
const input = useTemplateRef<HTMLInputElement>('input');
const total = computed(() => (session.results.value.at(-1)?.matchIndex ?? -1) + 1);
const position = computed(() => {
    if (session.isSearching.value) {
        return t('searchResults.searching');
    }
    if (session.error.value) {
        return session.error.value;
    }
    if (total.value > 0) {
        return t(session.isTruncated.value ? 'search.matchPositionTruncated' : 'search.matchPosition', {
            current: (session.results.value[session.currentResultIndex.value]?.matchIndex ?? -1) + 1,
            total: total.value,
        });
    }
    const query = session.submittedQuery.value;
    return query.length >= session.minQueryLength.value ? t('searchResults.noResults') : '';
});
function readInput(event: Event) {
    if (event.target instanceof HTMLInputElement) {
        session.setQuery(event.target.value);
    }
}
function focusInput() {
    input.value?.focus();
}
function clear() {
    session.clear();
    focusInput();
}
function submit() {
    const submitted = session.submittedOptions?.value;
    const { matchCase, wholeWord, useRegex } = session.options.value;
    if (
        !session.isSearching.value &&
        session.query.value === session.submittedQuery.value &&
        submitted?.matchCase === matchCase &&
        submitted.wholeWord === wholeWord &&
        submitted.useRegex === useRegex &&
        session.navigate('next')
    ) {
        return;
    }
    void session.run();
}
defineExpose({ focusInput });
</script>

<style scoped>
.compact-search {
    display: flex;
    flex: 1;
    min-inline-size: 0;
}

.compact-search button {
    display: grid;
    flex-shrink: 0;
    place-items: center;
    inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    font-size: var(--app-compact-topbar-icon-size);
}

.compact-search button:disabled {
    color: var(--app-text-muted);
}

/* Material's search bar: a pill on the page margin, ringed while it has focus. */
.compact-search-field {
    display: flex;
    flex: 1;
    min-inline-size: 0;
    align-items: stretch;
    margin-inline-end: calc(var(--app-compact-page-inset) - var(--app-compact-topbar-padding-inline));
    border-radius: var(--app-radius-full);
    background: var(--app-bg-muted);
}

.compact-search-field:focus-within {
    box-shadow: inset 0 0 0 2px var(--app-primary);
}

@media (forced-colors: active) {
    .compact-search-field:focus-within {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.compact-search input {
    flex: 1;
    inline-size: 0;
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    padding-inline: var(--app-compact-page-inset) var(--app-space-sm);
    border-radius: var(--app-radius-full);
    background: transparent;
    font-size: max(16px, var(--app-text-size-body));
}

.compact-search input:focus-visible {
    outline: none;
}

.compact-search input::-webkit-search-cancel-button {
    display: none;
}

.compact-search output {
    flex: 0 1 auto;
    min-inline-size: 0;
    max-inline-size: 40%;
    max-block-size: var(--app-compact-touch-target);
    align-self: center;
    overflow: auto;
    margin-inline: var(--app-space-sm);
    overflow-wrap: anywhere;
    font-variant-numeric: tabular-nums;
    font-size: var(--app-text-size-caption);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 520px) {
    .compact-search {
        display: grid;
        grid-template-columns: var(--app-compact-touch-target) minmax(0, 1fr) var(--app-compact-touch-target) var(
                --app-compact-touch-target
            );
        grid-template-rows: repeat(2, var(--app-compact-touch-target));
    }

    .compact-search-field {
        grid-column: 2 / 5;
        min-block-size: 0;
    }

    .compact-search output {
        grid-column: 1 / 3;
        max-inline-size: none;
        margin-inline-start: calc(var(--app-compact-page-inset) - var(--app-compact-topbar-padding-inline));
        max-block-size: var(--app-compact-touch-target);
        white-space: normal;
    }

    .compact-search output.is-message {
        grid-column: 1 / -1;
    }

    .compact-search output.is-message ~ button {
        display: none;
    }
}

.compact-search button:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}
</style>
