<template>
    <AppModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="t('djvu.convertDialog.title')"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('djvu.convertDialog.description') }}
            </span>
        </template>

        <template #body>
            <div class="convert-body">
                <dl class="convert-info">
                    <div class="convert-info-row convert-file-row">
                        <dt class="convert-info-label">{{ t('djvu.convertDialog.file') }}</dt>
                        <dd class="convert-info-value">{{ fileName }}</dd>
                    </div>
                    <div class="convert-info-row">
                        <dt class="convert-info-label">{{ t('djvu.convertDialog.pages') }}</dt>
                        <dd class="convert-info-value">
                            <span class="convert-page-count">
                                <span>{{ pageCountLabel }}</span>
                                <AppSpinner
                                    v-if="infoLoading"
                                    size="xs"
                                />
                            </span>
                        </dd>
                    </div>
                    <div class="convert-info-row">
                        <dt class="convert-info-label">{{ t('djvu.convertDialog.sourceResolution') }}</dt>
                        <dd class="convert-info-value">{{ sourceResolutionLabel }}</dd>
                    </div>
                </dl>

                <div
                    v-if="infoError"
                    role="alert"
                    class="convert-info-error"
                >
                    <p class="convert-info-error-text">{{ infoError }}</p>
                    <AppButton
                        :label="t('common.retry')"
                        color="neutral"
                        variant="outline"
                        size="xs"
                        @click="void loadInfo()"
                    />
                </div>

                <div class="convert-presets">
                    <AppRadioGroup
                        v-model="presetSelection"
                        :legend="t('djvu.convertDialog.method')"
                        :aria-label="t('djvu.convertDialog.method')"
                        :items="recommendedPresets"
                        variant="card"
                        class="convert-preset-group"
                    >
                        <template #label="{ item }">
                            <span class="convert-preset-label">
                                {{ item.label }}
                                <AppBadge
                                    v-if="item.isRecommended"
                                    size="xs"
                                    color="primary"
                                    variant="subtle"
                                    class="convert-preset-badge"
                                >
                                    {{ t('djvu.convertDialog.recommended') }}
                                </AppBadge>
                            </span>
                        </template>
                        <template #description="{ item }">
                            <span class="convert-preset-description">
                                {{ item.description }}
                                <span class="convert-preset-note">
                                    {{ item.note }}
                                </span>
                            </span>
                        </template>
                    </AppRadioGroup>

                    <AppCollapsible
                        :open="advancedRasterOpen"
                        :unmount-on-hide="false"
                        class="convert-advanced"
                        @update:open="setAdvancedRasterOpen"
                    >
                        <template #default="{ open: isAdvancedOpen }">
                            <button
                                type="button"
                                class="convert-advanced-toggle"
                                :aria-expanded="isAdvancedOpen ? 'true' : 'false'"
                            >
                                <AppIcon
                                    :name="isAdvancedOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                    class="convert-advanced-icon"
                                />
                                <span>{{ t('djvu.convertDialog.advancedRaster') }}</span>
                            </button>
                        </template>

                        <template #content>
                            <div class="convert-advanced-content">
                                <p class="convert-advanced-hint">
                                    {{ t('djvu.convertDialog.advancedRasterHint') }}
                                </p>
                                <AppRadioGroup
                                    v-model="presetSelection"
                                    :legend="t('djvu.convertDialog.advancedRaster')"
                                    :aria-label="t('djvu.convertDialog.advancedRaster')"
                                    :items="advancedDirectPresets"
                                    variant="card"
                                    class="convert-preset-group convert-preset-group--unlabelled"
                                >
                                    <template #label="{ item }">
                                        <span class="convert-preset-label">
                                            {{ item.label }}
                                            <span
                                                v-if="item.resultingDpi"
                                                class="convert-preset-dpi"
                                            >
                                                {{ item.resultingDpi }} {{ t('common.unitDpi') }}
                                            </span>
                                            <AppBadge
                                                v-if="item.isRecommended"
                                                size="xs"
                                                color="neutral"
                                                variant="subtle"
                                                class="convert-preset-badge"
                                            >
                                                {{ t('djvu.convertDialog.recommended') }}
                                            </AppBadge>
                                        </span>
                                    </template>
                                    <template #description="{ item }">
                                        <span class="convert-preset-description">
                                            {{ item.description }}
                                            <span v-if="item.disabledReason">
                                                {{ item.disabledReason }}
                                            </span>
                                            <span v-else-if="item.isEstimateLoading">
                                                {{ t('djvu.convertDialog.estimating') }}
                                            </span>
                                            <span v-else-if="(item.estimatedBytes ?? 0) > 0">
                                                ~{{ formatBytes(item.estimatedBytes ?? 0, { t, locale }) }}
                                            </span>
                                        </span>
                                    </template>
                                </AppRadioGroup>
                            </div>
                        </template>
                    </AppCollapsible>
                </div>

                <div
                    class="convert-option"
                    :class="{ 'is-unavailable': !info?.hasBookmarks }"
                >
                    <AppCheckbox
                        :model-value="preserveBookmarks"
                        :label="t('djvu.convertDialog.preserveBookmarks')"
                        :disabled="!info?.hasBookmarks"
                        @update:model-value="preserveBookmarks = $event === true"
                    />
                </div>
            </div>
        </template>

        <template #footer="{ close }">
            <AppButton
                v-if="!isCompactViewport"
                :label="t('common.cancel')"
                color="neutral"
                variant="outline"
                @click="close"
            />
            <AppButton
                :label="t('common.convert')"
                color="primary"
                :class="isCompactViewport ? 'app-compact-action' : undefined"
                :aria-busy="infoLoading"
                :disabled="infoLoading || info === null"
                @click="handleConvert"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import AppSpinner from '@app/components/AppSpinner.vue';
import { formatBytes } from '@app/utils/formatters';

import type { TDocumentRef } from '@contracts/documentRef';
import type { IDjvuPageSize, IDjvuSizeEstimate } from '@contracts/electronApiDjvu';
import {
    DJVU_PDF_CONVERSION_PRESET_SUBSAMPLES,
    estimateDjvuPdfConversionSource,
    evaluateDjvuPdfConversionPolicy,
} from '@contracts/djvuConversionPolicy';
import {
    DJVU_COMPACT_DJVU_AWARE_PRESET_VALUE,
    DJVU_COMPACT_ARCHIVAL_PRESET_VALUE,
    DJVU_COMPACT_BALANCED_PRESET_VALUE,
    DJVU_COMPACT_SMALL_PRESET_VALUE,
    createDirectDjvuConvertDialogPresetValue,
    resolveDjvuConvertDialogSelection,
    resolveRecommendedAdvancedDirectPresetValue,
    type TDjvuConvertDialogPdfStrategy,
    type TDjvuConvertDialogPresetValue,
} from '@app/modules/djvu-viewer/runtime/djvuConvertDialogPresets';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getDocumentRefBaseName } from '@app/utils/documentRef';
import { getDjvuCapability } from '@app/utils/getDjvuCapability';

const { t, locale } = useTypedI18n();

const { djvuPath } = defineProps<{ djvuPath: TDocumentRef | null }>();

const emit = defineEmits<IDjvuConvertDialogEmits>();

const open = defineModel<boolean>('open', { required: true });
const { isCompactViewport } = useCompactViewport();
useBackDismissal(
    () => open.value && isCompactViewport.value,
    () => {
        open.value = false;
    },
);

interface IInfo {
    pageCount: number;
    sourceDpi: number;
    hasBookmarks: boolean;
    pageSizes?: readonly IDjvuPageSize[] | null;
}

type TDjvuConvertDialogEmitArgs = [subsample: number, preserveBookmarks: boolean, pdfStrategy: TDjvuConvertDialogPdfStrategy];

interface IDjvuConvertDialogEmits {
    convert: TDjvuConvertDialogEmitArgs;
}

interface IResolvedPreset {
    value: TDjvuConvertDialogPresetValue;
    subsample: number;
    pdfStrategy: TDjvuConvertDialogPdfStrategy;
    label: string;
    description: string;
    note?: string;
    resultingDpi?: number;
    estimatedBytes?: number;
    isEstimateLoading?: boolean;
    isRecommended?: boolean;
    disabledReason?: string;
    disabled?: boolean;
}

// Each load replaces the snapshot whole, so its up to 10,000 page sizes need no
// per-object reactive proxies.
const info = shallowRef<IInfo | null>(null);
const infoLoading = ref(false);
const infoError = ref<string | null>(null);
const estimates = shallowRef<IDjvuSizeEstimate[]>([]);
const estimatesLoading = ref(false);
let dialogGeneration = 0;
const selectedPresetValue = ref<TDjvuConvertDialogPresetValue>(DJVU_COMPACT_BALANCED_PRESET_VALUE);
const preserveBookmarks = ref(true);
const advancedRasterOpen = ref(false);
const selectedConversion = computed(() => resolveDjvuConvertDialogSelection(selectedPresetValue.value));
// Both preset groups choose through this: switching into direct raster opens
// its options once, and later choices leave a manual collapse alone.
const presetSelection = computed({
    get: () => selectedPresetValue.value,
    set: (value: TDjvuConvertDialogPresetValue) => {
        if (selectedConversion.value.pdfStrategy !== 'direct' && resolveDjvuConvertDialogSelection(value).pdfStrategy === 'direct') {
            setAdvancedRasterOpen(true);
        }
        selectedPresetValue.value = value;
    },
});
const recommendedPresets = computed<IResolvedPreset[]>(() => [
    {
        value: DJVU_COMPACT_SMALL_PRESET_VALUE,
        subsample: 4,
        pdfStrategy: 'compact-djvu-aware',
        label: t('djvu.convertDialog.compact'),
        description: t('djvu.convertDialog.quarterResolution'),
        note: t('djvu.convertDialog.sourceDetailCompactSizeNote'),
    },
    {
        value: DJVU_COMPACT_BALANCED_PRESET_VALUE,
        subsample: 2,
        pdfStrategy: 'compact-djvu-aware',
        label: t('djvu.convertDialog.sourceDetailCompact'),
        description: t('djvu.convertDialog.sourceDetailCompactDescription'),
        note: t('djvu.convertDialog.sourceDetailCompactSizeNote'),
        isRecommended: true,
    },
    {
        value: DJVU_COMPACT_ARCHIVAL_PRESET_VALUE,
        subsample: 1,
        pdfStrategy: 'compact-djvu-aware',
        label: t('djvu.convertDialog.fullQuality'),
        description: t('djvu.convertDialog.original'),
        note: t('djvu.convertDialog.sourceDetailCompactSizeNote'),
    },
]);
// One source-pixel aggregate per info snapshot, shared by every policy decision.
const conversionSource = computed(() =>
    info.value
        ? estimateDjvuPdfConversionSource({
              pageCount: info.value.pageCount,
              sourceDpi: info.value.sourceDpi,
              ...(info.value.pageSizes === undefined ? {} : { pageSizes: info.value.pageSizes }),
          })
        : null,
);
const advancedDirectPresets = computed<IResolvedPreset[]>(() => {
    const estimateBySubsample = new Map(estimates.value.map((estimate) => [estimate.subsample, estimate] as const));
    const source = conversionSource.value;
    const recommendedDirectValue = info.value && source ? resolveRecommendedAdvancedDirectPresetValue(info.value.pageCount, source) : null;

    return DJVU_PDF_CONVERSION_PRESET_SUBSAMPLES.map((subsample) => {
        const estimate = estimateBySubsample.get(subsample);
        const policy = source && evaluateDjvuPdfConversionPolicy(source, subsample);
        const isBlocked = Boolean(policy && !policy.isAllowed);
        const value = createDirectDjvuConvertDialogPresetValue(subsample);
        const resultingDpi = estimate?.resultingDpi ?? resolveResultingDpi(subsample);
        return {
            value,
            subsample,
            pdfStrategy: 'direct' as const,
            label: estimate?.label ?? resolveEstimateLabel(subsample),
            description: estimate?.description ?? resolveEstimateDescription(subsample),
            isEstimateLoading: estimatesLoading.value && !estimate,
            isRecommended: value === recommendedDirectValue,
            ...(resultingDpi === undefined ? {} : { resultingDpi }),
            ...(estimate?.estimatedBytes === undefined ? {} : { estimatedBytes: estimate.estimatedBytes }),
            ...(isBlocked ? { disabledReason: t('djvu.convertDialog.directDisabledReason') } : {}),
            ...(estimatesLoading.value || isBlocked ? { disabled: true } : {}),
        };
    });
});
const selectedConversionPolicy = computed(() => {
    const source = selectedConversion.value.pdfStrategy === 'direct' ? conversionSource.value : null;
    return source && evaluateDjvuPdfConversionPolicy(source, selectedConversion.value.subsample);
});

const fileName = computed(() => getDocumentRefBaseName(djvuPath) ?? '');
const pageCountLabel = computed(() =>
    info.value ? info.value.pageCount.toLocaleString(locale.value) : infoLoading.value ? t('common.loading') : '-',
);
const sourceResolutionLabel = computed(() =>
    info.value ? `${info.value.sourceDpi} ${t('common.unitDpi')}` : infoLoading.value ? t('common.loading') : '-',
);

function resolveEstimateLabel(subsample: number) {
    switch (subsample) {
        case 1:
            return t('djvu.convertDialog.fullQuality');
        case 2:
            return t('djvu.convertDialog.goodQuality');
        default:
            return t('djvu.convertDialog.compact');
    }
}

function resolveEstimateDescription(subsample: number) {
    switch (subsample) {
        case 1:
            return t('djvu.convertDialog.original');
        case 2:
            return t('djvu.convertDialog.halfResolution');
        default:
            return t('djvu.convertDialog.quarterResolution');
    }
}

function resolveResultingDpi(subsample: number) {
    if (!info.value) {
        return undefined;
    }

    return Math.round(info.value.sourceDpi / subsample);
}

async function loadInfo() {
    dialogGeneration += 1;
    info.value = null;
    infoError.value = null;
    estimates.value = [];
    estimatesLoading.value = false;
    if (!open.value || !djvuPath) {
        infoLoading.value = false;
        return;
    }

    const generation = dialogGeneration;
    const requestPath = djvuPath;

    selectedPresetValue.value = DJVU_COMPACT_BALANCED_PRESET_VALUE;
    advancedRasterOpen.value = false;
    preserveBookmarks.value = true;
    infoLoading.value = true;

    try {
        const djvu = getDjvuCapability();
        const djvuInfo = await djvu.getInfo(requestPath);
        if (generation !== dialogGeneration) {
            return;
        }
        info.value = {
            ...djvuInfo,
            pageSizes: null,
        };

        const pageSizes = await djvu.getPageSizes(requestPath).catch((pageSizeError: unknown) => {
            BrowserLogger.warn('djvu-convert-dialog', 'Failed to load DjVu page sizes for conversion policy', {
                path: requestPath,
                error: pageSizeError,
            });
            return null;
        });
        if (generation !== dialogGeneration) {
            return;
        }
        info.value = {
            ...djvuInfo,
            pageSizes,
        };
    } catch (error) {
        if (generation !== dialogGeneration) {
            return;
        }
        infoError.value = error instanceof Error && error.message.trim().length > 0 ? error.message : t('errors.djvu.open');
        BrowserLogger.warn('djvu-convert-dialog', 'Failed to load DjVu conversion info', {
            path: requestPath,
            error,
        });
    } finally {
        if (generation === dialogGeneration) {
            infoLoading.value = false;
        }
    }
}

watch(
    [open, () => djvuPath],
    (_vals, _prev, onCleanup) => {
        onCleanup(() => {
            dialogGeneration += 1;
        });
        void loadInfo();
    },
    { immediate: true },
);

onBeforeUnmount(() => {
    dialogGeneration += 1;
});

function setAdvancedRasterOpen(nextOpen: boolean) {
    const wasOpen = advancedRasterOpen.value;
    advancedRasterOpen.value = nextOpen;
    if (nextOpen && !wasOpen) {
        void loadEstimates();
    }
}

async function loadEstimates() {
    if (!open.value || !djvuPath) {
        return;
    }
    if (estimatesLoading.value || estimates.value.length > 0) {
        return;
    }

    const generation = dialogGeneration;
    const requestPath = djvuPath;
    estimatesLoading.value = true;

    try {
        const sizeEstimates = await getDjvuCapability().estimateSizes(requestPath);
        if (generation !== dialogGeneration) {
            return;
        }
        estimates.value = sizeEstimates;
    } catch (error) {
        if (generation !== dialogGeneration) {
            return;
        }
        BrowserLogger.warn('djvu-convert-dialog', 'Failed to load DjVu conversion estimates', {
            path: requestPath,
            error,
        });
    } finally {
        if (generation === dialogGeneration) {
            estimatesLoading.value = false;
        }
    }
}

function handleConvert() {
    if (infoLoading.value || info.value === null) {
        return;
    }
    const policy = selectedConversionPolicy.value;
    if (policy && !policy.isAllowed) {
        selectedPresetValue.value = DJVU_COMPACT_DJVU_AWARE_PRESET_VALUE;
    }
    const selection = resolveDjvuConvertDialogSelection(selectedPresetValue.value);
    open.value = false;
    // The checkbox shows only for a readable outline; without one there is nothing to keep.
    emit('convert', selection.subsample, preserveBookmarks.value && info.value?.hasBookmarks === true, selection.pdfStrategy);
}
</script>

<style scoped>
.convert-body {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
}

.convert-page-count {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.convert-presets {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.convert-preset-group :deep([data-slot='fieldset']) {
    row-gap: var(--app-space-3xl);
}

.convert-preset-group--unlabelled :deep([data-slot='legend']) {
    position: absolute;
    width: var(--app-hairline-height);
    height: var(--app-hairline-height);
    margin: calc(-1 * var(--app-hairline-height));
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
}

.convert-preset-group :deep([data-slot='item']) {
    cursor: pointer;
}

:where(.convert-preset-group) :deep([data-slot='label']) {
    font-weight: 400;
}

.convert-preset-group :deep([data-slot='description']) {
    font-size: var(--app-font-size-xs);
    line-height: var(--app-line-height-xs);
}

.convert-option.is-unavailable {
    visibility: hidden;
}

.convert-info {
    display: grid;
    grid-template-columns: fit-content(50%) minmax(0, 1fr);
    align-items: start;
    gap: var(--app-space-sm) var(--app-space-3xl);
    font-size: var(--app-text-size-body-sm);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .convert-info {
        grid-template-columns: minmax(0, 1fr) fit-content(45%);
    }
}

.convert-info-row {
    display: contents;
}

.convert-info-label {
    min-width: 0;
    color: var(--app-text-muted);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .convert-info-label {
        hyphens: auto;
        overflow-wrap: anywhere;
    }
}

.convert-info-value {
    min-width: 0;
    color: var(--app-text);
    font-weight: var(--app-font-weight-medium);
    overflow-wrap: anywhere;
}

.convert-preset-group :deep([data-slot='legend']) {
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .convert-info-row:not(.convert-file-row) > .convert-info-value {
        text-align: end;
    }

    html[data-shell-runtime='browser'] .convert-file-row > * {
        grid-column: 1 / -1;
    }
}

.convert-preset-label {
    display: flex;
    align-items: center;
    min-width: 0;
    gap: var(--app-space-lg);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    color: var(--app-text);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .convert-preset-label {
        flex-wrap: wrap;
        gap: var(--app-space-xs) var(--app-space-sm);
    }
}

.convert-preset-dpi {
    color: var(--app-text-muted);
    font-weight: normal;
    font-size: var(--app-text-size-kicker);
}

.convert-preset-badge {
    flex-shrink: 0;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .convert-preset-badge {
        font-size: var(--app-text-size-caption);
    }
}

.convert-preset-description {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-2xs);
    font-size: var(--app-text-size-kicker);
    color: var(--app-text-muted);
    margin-top: var(--app-space-3xs);
}

.convert-advanced {
    display: flex;
    flex-direction: column;
    padding-top: var(--app-space-md);
}

.convert-advanced-toggle {
    display: flex;
    align-items: center;
    gap: var(--app-space-lg);
    border: none;
    background: transparent;
    padding: var(--app-space-sm) 0;
    color: var(--app-text);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .convert-advanced-toggle {
        min-block-size: var(--app-compact-touch-target);
    }

    html[data-shell-runtime='browser'] .convert-advanced-content :deep([data-slot='item']) {
        min-block-size: var(--app-compact-touch-target);
    }
}

.convert-advanced-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--app-text-dimmed);
}

.convert-advanced-content {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-lg);
    padding-top: var(--app-space-sm);
}

.convert-advanced-hint {
    margin: 0;
    font-size: var(--app-text-size-kicker);
    color: var(--app-text-muted);
}

.convert-option {
    padding-top: var(--app-space-sm);
}

.convert-info-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-md);
    padding: var(--app-space-sm) var(--app-space-md);
    border: 1px solid var(--app-error);
    border-radius: var(--app-radius);
    font-size: var(--app-text-size-kicker);
    color: var(--app-error);
}

.convert-info-error-text {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
}
</style>
