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
            <UIcon name="i-ph-arrow-left" />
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
            <output
                aria-live="polite"
                :title="position"
                >{{ position }}</output
            >
            <button
                v-if="session.query.value"
                type="button"
                :aria-label="t('search.clearSearchLabel')"
                @click="clear"
            >
                <UIcon name="i-ph-x" />
            </button>
        </div>
        <button
            type="button"
            :aria-label="t('search.previousMatchLabel')"
            :disabled="!total"
            @click="session.navigate('previous')"
        >
            <UIcon name="i-ph-caret-up" />
        </button>
        <button
            type="button"
            :aria-label="t('search.nextMatchLabel')"
            :disabled="!total"
            @click="session.navigate('next')"
        >
            <UIcon name="i-ph-caret-down" />
        </button>
    </form>
</template>

<script setup lang="ts">
import type { IDocumentSearchSession } from '@app/modules/document-viewer/public';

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

<style lang="scss" scoped>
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
    color: var(--ui-text-muted);
}

.compact-search-field {
    display: flex;
    flex: 1;
    min-inline-size: 0;
    align-items: stretch;
    border-radius: var(--app-radius-sm);
    background: var(--ui-bg-muted);
}

.compact-search input {
    flex: 1;
    inline-size: 0;
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    padding-inline: var(--app-compact-topbar-padding-inline);
    font-size: max(16px, var(--app-text-size-body));
}

.compact-search input::-webkit-search-cancel-button {
    display: none;
}

.compact-search output {
    max-inline-size: min(50%, max(0px, 100% - 2 * var(--app-compact-touch-target)));
    align-self: center;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
    font-size: var(--app-text-size-caption);
}

.compact-search :is(button, input):focus-visible {
    @include app.focus-ring-inset;
}
</style>
