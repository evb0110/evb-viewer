<template>
    <div class="language-picker">
        <AppSearchInput
            ref="search"
            v-model="languageSearchQueryModel"
            icon="i-ph-magnifying-glass"
            :placeholder="t('ocr.languagePicker.searchPlaceholder')"
            :aria-label="t('ocr.languagePicker.searchPlaceholder')"
            :disabled="languageInventoryState !== 'ready'"
            enterkeyhint="search"
            class="language-search"
            @keydown.enter.prevent="selectFirstResult"
        />

        <div
            ref="list"
            class="language-picker-list app-scrollbar"
        >
            <p
                v-if="languageInventoryState !== 'ready'"
                class="language-status"
                :role="languageInventoryState === 'loading' ? 'status' : 'alert'"
            >
                {{
                    languageInventoryState === 'loading'
                        ? t('ocr.languagePicker.inventoryLoading')
                        : t('ocr.languagePicker.inventoryUnavailable')
                }}
            </p>
            <template v-else>
                <section
                    role="group"
                    :aria-labelledby="selectedId"
                    :aria-describedby="hasMultipleSelectedLanguages ? noteId : undefined"
                >
                    <h3 class="language-heading">
                        <span :id="selectedId">{{ t('ocr.languagePicker.groups.selected') }}</span>
                        <span
                            class="language-selection-count"
                            role="status"
                        >
                            {{
                                t('ocr.languagePicker.selectionCount', {
                                    selected: selectedLanguagesModel.length,
                                    max: maxLanguagesPerPage,
                                })
                            }}
                        </span>
                    </h3>

                    <div
                        v-for="item in selectedLanguageItems"
                        :key="item.value"
                        :data-language-code="item.value"
                        :data-primary="item.isPrimary ? 'true' : undefined"
                        class="language-selected"
                    >
                        <span class="language-name">
                            {{ item.label }}
                            <span
                                v-if="item.modelState !== 'ready' && item.modelState !== 'missing'"
                                class="language-state"
                                :class="{ 'is-error': item.modelState === 'error' }"
                            >
                                {{ t(`ocr.languageModelState.${item.modelState}`, undefined) }}
                            </span>
                        </span>
                        <span
                            v-if="item.isPrimary"
                            class="language-primary"
                            >{{ t('ocr.languagePicker.primaryBadge') }}</span
                        >
                        <AppButton
                            v-else
                            size="xs"
                            variant="ghost"
                            color="neutral"
                            class="language-promote"
                            wrap-label
                            :label="t('ocr.languagePicker.makePrimary')"
                            :aria-label="t('ocr.languagePicker.makePrimaryAria', { language: item.label })"
                            @click="changeLanguage(item.value, true)"
                        />
                        <AppButton
                            v-if="!item.isLastSelected"
                            size="xs"
                            variant="ghost"
                            color="neutral"
                            class="language-remove"
                            icon="i-ph-x"
                            :aria-label="t('ocr.languagePicker.removeAria', { language: item.label })"
                            @click="changeLanguage(item.value)"
                        />
                    </div>
                </section>
                <p
                    v-if="atLimit"
                    class="language-limit"
                    role="status"
                    >{{ t('ocr.languagePicker.atLimit') }}</p
                >

                <div
                    ref="available"
                    class="language-available app-scrollbar"
                >
                    <section
                        v-for="group in languagePickerGroups"
                        :key="group.key"
                        role="group"
                        :aria-labelledby="`${groupId}-${group.key}`"
                    >
                        <h3
                            :id="`${groupId}-${group.key}`"
                            :class="atLimit ? 'app-visually-hidden' : 'language-heading'"
                            >{{ group.label }}</h3
                        >
                        <div
                            v-for="item in group.items"
                            :key="item.value"
                            :data-language-code="item.value"
                        >
                            <AppCheckbox
                                class="language-choice"
                                variant="card"
                                :disabled="item.isDisabled"
                                :aria-label="item.label"
                                @update:model-value="changeLanguage(item.value)"
                            >
                                <template #label>
                                    <span class="language-name">{{ item.label }}</span>
                                    <span
                                        v-if="item.modelState === 'error' || item.modelState === 'downloading'"
                                        class="language-state"
                                        :class="{ 'is-error': item.modelState === 'error' }"
                                        >{{ t(`ocr.languageModelState.${item.modelState}`, undefined) }}</span
                                    >
                                    <span class="language-code">{{ item.value }}</span>
                                </template>
                            </AppCheckbox>
                        </div>
                    </section>
                    <p
                        v-if="languagePickerGroups.length === 0"
                        class="language-status"
                        role="status"
                        >{{ t('ocr.languagePicker.noResults') }}</p
                    >
                    <p
                        v-if="hasMultipleSelectedLanguages"
                        :id="noteId"
                        class="app-inspector-note language-multilingual-note"
                        role="note"
                        >{{ t('ocr.languagePicker.multiLanguageNote') }}</p
                    >
                </div>
            </template>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { TOcrLanguageCode } from '@contracts/ocrLanguages';
import AppSearchInput from '@app/components/AppSearchInput.vue';
import type { TOcrPopupView } from '@app/modules/ocr-panel/runtime/useOcrPopupPresenter';

const props = defineProps<{ view: TOcrPopupView; touch: boolean }>();
const { t } = useTypedI18n();
const {
    languageSearchQueryModel,
    languagePickerGroups,
    selectedLanguageItems,
    selectedLanguagesModel,
    languageInventoryState,
    hasMultipleSelectedLanguages,
    maxLanguagesPerPage,
    toggleLanguageSelection,
    promotePrimaryLanguage,
} = props.view;
const selectedId = useId();
const groupId = useId();
const noteId = useId();
const search = useTemplateRef('search');
const list = useTemplateRef<HTMLElement>('list');
const available = useTemplateRef<HTMLElement>('available');
const atLimit = computed(() => selectedLanguagesModel.value.length === maxLanguagesPerPage);

function focusSearch() {
    search.value?.focus();
}

function changeLanguage(code: TOcrLanguageCode, promote = false) {
    const scrollTop = available.value?.scrollTop ?? 0;
    if (promote) {
        promotePrimaryLanguage(code);
    } else {
        toggleLanguageSelection(code);
    }
    const filtered = Boolean(languageSearchQueryModel.value);
    languageSearchQueryModel.value = '';
    void nextTick(() => {
        if (!props.touch || filtered) {
            focusSearch();
        } else {
            list.value
                ?.querySelector<HTMLButtonElement>(
                    `[data-language-code="${code}"] .language-remove, [data-language-code="${code}"] [role="checkbox"]`,
                )
                ?.focus({ preventScroll: true });
        }
        if (available.value && !filtered) {
            available.value.scrollTop = scrollTop;
        }
    });
}

function selectFirstResult(event: KeyboardEvent) {
    const first = languagePickerGroups.value[0]?.items[0];
    if (!event.isComposing && first && !first.isDisabled) {
        changeLanguage(first.value);
    }
}

watch(
    languageSearchQueryModel,
    () => {
        if (available.value) {
            available.value.scrollTop = 0;
        }
        if (list.value) {
            list.value.scrollTop = 0;
        }
    },
    { flush: 'post' },
);

defineExpose({ focusSearch });
</script>

<style scoped>
.language-picker {
    display: flex;
    flex: 1 1 auto;
    flex-direction: column;
    min-block-size: 0;
}

.language-search {
    --app-input-min-height: calc(var(--app-control-height-md) + var(--app-space-sm));
    --app-input-font-size: var(--app-text-size-body);

    width: 100%;
    margin-block: var(--app-space-sm);
}

.language-picker-list {
    min-block-size: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
}

.language-heading,
.language-limit {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-lg);
    margin-block: var(--app-space-9xl) var(--app-space-lg);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text-muted);
}

.language-selection-count {
    flex: none;
    font-variant-numeric: tabular-nums;
}

.language-selected {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    min-block-size: var(--app-control-height-md);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
}

.language-name {
    min-inline-size: 0;
    overflow-wrap: anywhere;
    margin-inline-end: auto;
}

.language-state,
.language-code {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
}

.language-selected .language-state {
    display: block;
}

.language-state.is-error {
    color: var(--app-error);
}

.language-primary {
    color: var(--app-primary);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-semibold);
}

.language-promote,
.language-remove {
    flex: none;
    justify-content: center;
    min-block-size: var(--app-space-17xl);
    max-inline-size: 45%;
    font-weight: normal;
}

.language-remove {
    min-inline-size: var(--app-space-17xl);
}

.language-available {
    block-size: calc(var(--app-ocr-language-list-height) + var(--app-space-19xl));
    overflow-y: auto;
    overscroll-behavior: contain;
}

.language-available .language-heading,
.language-limit {
    border-block-end: var(--app-hairline-height) solid var(--app-border);
    padding-block-end: var(--app-space-lg);
    margin-block-end: 0;
}

.language-choice {
    --app-checkbox-label-display: flex;
    --app-checkbox-label-size: var(--app-text-size-body);
    --app-checkbox-label-min-width: 0;
    --app-checkbox-label-weight: normal;
    --app-checkbox-wrapper-margin-start: var(--app-space-9xl);

    align-items: center;
    min-block-size: calc(var(--app-control-height-md) + var(--app-space-3xs));
    padding: var(--app-space-sm) var(--app-space-3xl);
    border: 0;
    border-radius: var(--app-radius-xs);
    cursor: pointer;
}

.language-choice :deep(.app-checkbox__wrapper) {
    min-inline-size: 0;
}

.language-choice :deep(.app-checkbox__label) {
    gap: var(--app-space-lg);
}

.language-choice:has(:focus-visible) {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: calc(-1 * var(--app-drop-indicator-height));
}

.language-choice.is-disabled {
    cursor: default;
    opacity: var(--app-opacity-disabled);
}

.language-multilingual-note,
.language-status {
    color: var(--app-text-muted);
    margin-block: var(--app-space-9xl);
    font-size: var(--app-text-size-meta);
}

.language-status {
    text-align: center;
}

/* One scroll region for short screens. The search field and actions remain reachable. */
@media (height <= 42rem) {
    .language-available {
        block-size: auto;
        overflow-y: visible;
    }
}

html[data-shell-layout='compact'] .language-available {
    block-size: auto;
    overflow-y: visible;
}

@media (width <= 40rem), (pointer: coarse) {
    .language-selected,
    .language-choice,
    .language-promote,
    .language-remove {
        min-block-size: var(--app-compact-touch-target);
    }

    .language-remove {
        min-inline-size: var(--app-compact-touch-target);
    }
}
</style>
