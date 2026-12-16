<template>
    <div class="document-search-bar flex flex-col gap-1.5 px-2 py-1.5">
        <AppSearchInput
            ref="inputRef"
            v-model="searchQuery"
            class="w-full"
            :action-count="2"
            icon="i-ph-magnifying-glass"
            :aria-label="t('documentSourceSidebar.searchPlaceholder')"
            :placeholder="t('search.placeholder')"
            autofocus
            @cleared="emit('search')"
            @keydown.enter.exact.prevent="emit('search')"
            @keydown.shift.enter.exact.prevent="emit('previous')"
        >
            <template #actions>
                <AppTooltip
                    :text="t('search.previousMatch')"
                    :delay-duration="1200"
                >
                    <UButton
                        icon="i-ph-caret-up"
                        variant="ghost"
                        color="neutral"
                        size="xs"
                        :disabled="totalMatches === 0"
                        :aria-label="t('search.previousMatchLabel')"
                        @click="emit('previous')"
                    />
                </AppTooltip>
                <AppTooltip
                    :text="t('search.nextMatch')"
                    :delay-duration="1200"
                >
                    <UButton
                        icon="i-ph-caret-down"
                        variant="ghost"
                        color="neutral"
                        size="xs"
                        :disabled="totalMatches === 0"
                        :aria-label="t('search.nextMatchLabel')"
                        @click="emit('next')"
                    />
                </AppTooltip>
            </template>
        </AppSearchInput>

        <div class="flex items-center gap-1">
            <div class="search-toggle-group">
                <UButton
                    label="Aa"
                    variant="ghost"
                    color="neutral"
                    size="xs"
                    class="search-toggle"
                    :aria-pressed="options.matchCase"
                    :aria-label="t('search.caseSensitive')"
                    @click="toggleOption('matchCase')"
                />
                <UButton
                    label="W"
                    variant="ghost"
                    color="neutral"
                    size="xs"
                    class="search-toggle"
                    :aria-pressed="options.wholeWord"
                    :aria-label="t('search.wholeWord')"
                    @click="toggleOption('wholeWord')"
                />
                <UButton
                    label=".*"
                    variant="ghost"
                    color="neutral"
                    size="xs"
                    class="search-toggle"
                    :aria-pressed="options.useRegex"
                    :aria-label="t('search.regex')"
                    @click="toggleOption('useRegex')"
                />
            </div>

            <div class="ml-auto">
                <AppTooltip
                    :text="t('search.runSearchHint')"
                    :delay-duration="1200"
                >
                    <UButton
                        :label="t('search.runSearch')"
                        variant="outline"
                        color="primary"
                        size="xs"
                        class="search-run-button"
                        :disabled="!searchQuery.trim()"
                        :aria-label="t('search.runSearch')"
                        @click="onSearchButton"
                    />
                </AppTooltip>
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { IResolvedSearchMatchOptions } from '@contracts/search';
import AppSearchInput from '@app/components/AppSearchInput.vue';

const { t } = useTypedI18n();

interface IProps {
    modelValue: string;
    totalMatches: number;
    options: IResolvedSearchMatchOptions;
}

interface IDocumentSearchBarExpose {
    focus: () => void;
}

const { modelValue, options } = defineProps<IProps>();

const emit = defineEmits<{
    'update:modelValue': [value: string];
    'update:options': [value: IResolvedSearchMatchOptions];
    search: [];
    next: [];
    previous: [];
}>();

const inputRef = useTemplateRef<{ focus: () => void }>('inputRef');

const searchQuery = computed({
    get: () => modelValue,
    set: (value: string) => {
        if (value === modelValue) {
            return;
        }
        emit('update:modelValue', value);
    },
});

function focus() {
    inputRef.value?.focus();
}

function onSearchButton() {
    emit('search');
    focus();
}

function toggleOption(key: keyof IProps['options']) {
    emit('update:options', {
        ...options,
        [key]: !options[key],
    });
    focus();
}

defineExpose<IDocumentSearchBarExpose>({ focus });
</script>

<style scoped>
.search-toggle-group {
    --search-toggle-radius: calc(var(--app-radius-md) - var(--app-hairline-height));

    display: inline-flex;
    align-items: stretch;
    height: var(--app-control-height-xs);
    border: 1px solid var(--ui-border);
    border-radius: var(--app-radius-md);
    overflow: hidden;
}

.search-toggle,
.search-run-button {
    font-size: var(--app-sidebar-caption-font-size);
    font-weight: 600;
}

.search-toggle {
    min-width: auto;
    border-radius: 0;
    padding-inline: var(--app-sidebar-row-padding-inline);
}

.search-toggle:first-child {
    border-start-start-radius: var(--search-toggle-radius);
    border-end-start-radius: var(--search-toggle-radius);
}

.search-toggle:last-child {
    border-start-end-radius: var(--search-toggle-radius);
    border-end-end-radius: var(--search-toggle-radius);
}

.search-toggle:focus {
    outline: none;
}

.search-toggle:focus-visible {
    position: relative;
    z-index: var(--app-z-local-raised);
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.search-toggle + .search-toggle {
    border-inline-start: var(--app-hairline-height) solid var(--ui-border);
}

.search-toggle:hover {
    background: var(--app-sidebar-control-hover-bg);
    color: var(--ui-text);
}

/* Grouped toggles press in like other grouped choices (`.app-choice`); the
   focus ring replaces the selected ring while it shows. */
.search-toggle[aria-pressed='true'] {
    background: var(--app-choice-selected-bg);
    color: var(--ui-text-highlighted);
}

.search-toggle[aria-pressed='true']:not(:focus-visible) {
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-choice-selected-border);
}

.search-run-button {
    height: var(--app-control-height-xs);
}

.search-run-button:focus-visible,
.document-search-bar :deep(input:focus-visible) {
    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

@media (forced-colors: active) {
    .search-toggle[aria-pressed='true'] {
        text-decoration: underline;
    }
}
</style>
