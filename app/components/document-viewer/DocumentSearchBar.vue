<template>
    <div class="document-search-bar">
        <AppSearchInput
            ref="inputRef"
            v-model="searchQuery"
            class="document-search-bar-input"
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
                    <AppButton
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
                    <AppButton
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

        <div class="document-search-bar-options">
            <div class="search-toggle-group">
                <AppTooltip
                    v-for="toggle in searchToggles"
                    :key="toggle.key"
                    :text="t(toggle.label)"
                    usefulness="always"
                    :delay-duration="400"
                >
                    <AppButton
                        :label="toggle.symbol"
                        variant="ghost"
                        color="neutral"
                        size="xs"
                        class="search-toggle"
                        :aria-pressed="options[toggle.key]"
                        :aria-label="t(toggle.label)"
                        @click="toggleOption(toggle.key)"
                    />
                </AppTooltip>
            </div>

            <div class="document-search-bar-run">
                <AppTooltip
                    :text="t('search.runSearchHint')"
                    :delay-duration="1200"
                >
                    <AppButton
                        :label="t('search.runSearch')"
                        variant="solid"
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
const searchToggles = [
    { key: 'matchCase', label: 'search.caseSensitive', symbol: 'Aa' },
    { key: 'wholeWord', label: 'search.wholeWord', symbol: 'W' },
    { key: 'useRegex', label: 'search.regex', symbol: '.*' },
] as const satisfies readonly { readonly key: keyof IResolvedSearchMatchOptions; readonly label: string; readonly symbol: string }[];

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
.document-search-bar {
    --search-action-size: var(--app-control-height-sm);

    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    padding: var(--app-space-3xl) var(--app-sidebar-row-padding-inline) var(--app-space-9xl);
}

.document-search-bar-input {
    width: 100%;
}

.document-search-bar-options {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.document-search-bar-run {
    margin-inline-start: auto;
    max-inline-size: 100%;
}

.search-toggle-group {
    display: inline-flex;
    gap: var(--app-space-3xs);
}

.search-toggle,
.search-run-button {
    justify-content: center;
    min-block-size: var(--search-action-size);
    min-inline-size: var(--search-action-size);
    font-size: var(--app-sidebar-row-font-size);
    font-weight: var(--app-font-weight-semibold);
    border-radius: var(--app-control-radius);
}

.search-toggle {
    padding-inline: var(--app-space-sm);
}

.search-toggle:hover {
    background: var(--app-sidebar-control-hover-bg);
    color: var(--app-text);
}

.search-toggle[aria-pressed='true'] {
    background: var(--app-control-active-bg);
    color: var(--app-primary);
}

.search-run-button {
    padding-inline: var(--app-sidebar-row-padding-inline);
    max-inline-size: 100%;
}

@media (pointer: coarse) {
    .document-search-bar {
        --search-action-size: var(--app-compact-touch-target);
    }
}

@media (forced-colors: active) {
    .search-toggle[aria-pressed='true'] {
        text-decoration: underline;
    }
}
</style>
