<template>
    <div
        class="scan-cleanup-settings-content"
        :data-settings-tab-panel="tab"
    >
        <!-- The header reserves the same balanced gutters as the scrolling
        settings below it, so the tabs line up with every control. -->
        <header class="scan-cleanup-settings-header app-scroll-region--balanced">
            <ScanCleanupSegmented
                class="scan-cleanup-settings-tabs"
                :model-value="tab"
                :items="tabItems"
                :group-label="t('scanCleanup.settings.title')"
                @update:model-value="selectTab"
            />
        </header>

        <div class="scan-cleanup-settings-scroll app-scrollbar app-scroll-region--balanced">
            <ScanCleanupPageFindings
                v-if="!documentTab && pageFacts"
                part="hints"
                :facts="pageFacts"
                :page-number="pageNumber"
                @layout="emit('update-layout', $event)"
                @rotate="emit('update-rotation', $event)"
                @check-crop="emit('check-crop', $event)"
                @keep-size="emit('keep-size')"
                @keep-half="emit('keep-half', $event)"
            />

            <section
                v-if="documentTab || !lossless"
                class="scan-cleanup-option-group"
                data-settings-group="output"
            >
                <h3>{{ t('scanCleanup.output.label') }}</h3>
                <template v-if="documentTab">
                    <div class="scan-cleanup-selection-field">
                        <USelect
                            :model-value="documentOutputModelValue"
                            :items="documentOutputItems"
                            value-key="value"
                            class="w-full"
                            data-document-output
                            :aria-label="t('scanCleanup.output.label')"
                            @update:model-value="emit('update-document-output', $event)"
                        />
                        <p
                            class="scan-cleanup-option-description"
                            data-output-description
                            >{{ outputDescription }}</p
                        >
                    </div>
                    <!-- One composed note: the icon, the sentence and its Details
                    link wrap together instead of truncating the sentence. -->
                    <div
                        v-if="!lossless"
                        class="scan-cleanup-footnote"
                        data-rasterization-notice
                    >
                        <UIcon
                            name="i-ph-info"
                            class="scan-cleanup-footnote-icon"
                            aria-hidden="true"
                        />
                        <div class="scan-cleanup-footnote-text">
                            <span>{{ t('scanCleanup.imageOnly') }}</span>
                            <UPopover>
                                <UButton
                                    type="button"
                                    class="scan-cleanup-details-trigger"
                                    color="primary"
                                    variant="link"
                                    size="xs"
                                    :label="t('scanCleanup.details')"
                                />
                                <template #content>
                                    <div class="scan-cleanup-details-popover">
                                        <p>{{ t('scanCleanup.rasterNotice') }}</p>
                                        <p>{{ t('scanCleanup.lossNotice') }}</p>
                                    </div>
                                </template>
                            </UPopover>
                        </div>
                    </div>
                </template>
                <div
                    v-else
                    class="scan-cleanup-selection-field"
                >
                    <ScanCleanupSettingLabel
                        control="output-mode"
                        :label="t('scanCleanup.output.pageLabel')"
                        :mixed="outputModeOverride.mixed"
                        :overridden="overrideCounts.outputMode > 0"
                        @reset="emit('reset-control-override', 'output-mode')"
                    />
                    <USelect
                        :model-value="outputModeOverrideModelValue"
                        :items="outputModeOverrideItems"
                        value-key="value"
                        class="w-full"
                        data-page-output
                        :aria-label="t('scanCleanup.output.pageLabel')"
                        @update:model-value="emit('update-output-mode', $event)"
                    />
                </div>
            </section>

            <section
                class="scan-cleanup-option-group"
                data-settings-group="layout"
            >
                <h3>{{ t('scanCleanup.groups.layout') }}</h3>
                <div class="scan-cleanup-selection-field">
                    <ScanCleanupSettingLabel
                        control="layout"
                        :label="t('scanCleanup.layout.label')"
                        :mixed="layout.mixed"
                        :overridden="overrideCounts.layout > 0"
                        @reset="emit('reset-control-override', 'layout')"
                    />
                    <USelect
                        :model-value="layoutModelValue"
                        :items="layoutItems"
                        value-key="value"
                        class="w-full"
                        data-page-layout-control
                        :aria-label="t('scanCleanup.layout.label')"
                        @update:model-value="emit('update-layout', $event)"
                    />
                </div>

                <div class="scan-cleanup-selection-field">
                    <ScanCleanupSettingLabel
                        control="rotation"
                        :label="t('scanCleanup.settings.rotation')"
                        :mixed="rotation.mixed"
                        :overridden="overrideCounts.rotation > 0"
                        @reset="emit('reset-control-override', 'rotation')"
                    />
                    <ScanCleanupSegmented
                        :model-value="rotationModelValue"
                        :items="rotationSegments"
                        :group-label="t('scanCleanup.settings.rotation')"
                        @update:model-value="emit('update-rotation', $event)"
                    />
                </div>

                <div
                    v-if="documentTab && showReadingOrder"
                    class="scan-cleanup-selection-field"
                >
                    <ScanCleanupSettingLabel :label="t('scanCleanup.layout.readingOrder')" />
                    <ScanCleanupSegmented
                        :model-value="settings.readingOrder"
                        :items="readingOrderItems"
                        :group-label="t('scanCleanup.layout.readingOrder')"
                        @update:model-value="updateDocument('readingOrder', $event)"
                    />
                </div>

                <div
                    v-if="documentTab && !lossless"
                    class="scan-cleanup-check-field"
                >
                    <UCheckbox
                        class="scan-cleanup-check"
                        :model-value="settings.skipBlankPages"
                        :label="t('scanCleanup.crop.skipBlank')"
                        @update:model-value="updateDocument('skipBlankPages', $event === true)"
                    />
                    <span
                        v-if="blankPageCount > 0"
                        class="scan-cleanup-inline-note"
                        >{{ t('scanCleanup.crop.blankDetected', { count: blankPageCount }) }}</span
                    >
                </div>

                <ScanCleanupAutoValueRow
                    v-if="!documentTab && !lossless"
                    :label="manualSkewLabel"
                    :state="manualSkewState"
                    :value-text="manualSkewValueText"
                    @reset="emit('reset-manual-skew')"
                >
                    <template #entry>
                        <UInputNumber
                            class="scan-cleanup-manual-skew-input"
                            :model-value="manualSkewEntryValue"
                            :min="SCAN_CLEANUP_MANUAL_SKEW_MIN_DEGREES"
                            :max="SCAN_CLEANUP_MANUAL_SKEW_MAX_DEGREES"
                            :step="0.1"
                            :increment-disabled="manualSkew.mixed"
                            :decrement-disabled="manualSkew.mixed"
                            :aria-label="`${manualSkewLabel} (${manualSkewRange})`"
                            @update:model-value="emitManualSkew"
                        />
                    </template>
                </ScanCleanupAutoValueRow>
            </section>

            <section
                class="scan-cleanup-option-group"
                data-settings-group="crop-and-size"
            >
                <h3>{{ t('scanCleanup.groups.cropAndSize') }}</h3>
                <UCheckbox
                    v-if="documentTab"
                    class="scan-cleanup-check"
                    :model-value="settings.crop"
                    :label="t('scanCleanup.crop.label')"
                    @update:model-value="updateDocument('crop', $event === true)"
                />

                <div
                    class="scan-cleanup-margins-control"
                    @focusin="emit('margin-interaction', true)"
                    @focusout="handleMarginFocusOut"
                >
                    <ScanCleanupSettingLabel
                        control="margins"
                        :label="t('scanCleanup.margins.title')"
                        :mixed="margins.mixed"
                        :overridden="overrideCounts.margins > 0"
                        @reset="emit('reset-control-override', 'margins')"
                    >
                        <AppTooltip
                            :text="t('scanCleanup.margins.linkTooltip')"
                            usefulness="always"
                        >
                            <UButton
                                type="button"
                                class="scan-cleanup-margins-link"
                                :class="{ 'is-linked': marginsLinked }"
                                data-margins-link
                                color="neutral"
                                variant="ghost"
                                size="xs"
                                square
                                :icon="marginsLinked ? 'i-ph-link-simple' : 'i-ph-link-simple-break'"
                                role="switch"
                                :aria-checked="marginsLinked"
                                :aria-label="t('scanCleanup.margins.link')"
                                @click="emit('update:margins-linked', !marginsLinked)"
                            />
                        </AppTooltip>
                    </ScanCleanupSettingLabel>
                    <div
                        v-if="marginsLinked"
                        class="scan-cleanup-unit-field"
                        :style="{ '--scan-cleanup-value-chars': String(linkedMarginValue ?? '').length }"
                    >
                        <UInputNumber
                            data-margin-side="all"
                            :model-value="linkedMarginValue"
                            :min="0"
                            :max="SCAN_CLEANUP_MARGIN_MAX_MM"
                            :step="1"
                            :aria-label="t('scanCleanup.margins.all')"
                            @change="handleMarginChange('all', $event)"
                            @update:model-value="emitMargin('all', $event)"
                        />
                        <span
                            v-if="linkedMarginValue !== null"
                            class="scan-cleanup-unit-suffix"
                            aria-hidden="true"
                            >{{ t('scanCleanup.margins.unit') }}</span
                        >
                    </div>
                    <div
                        v-else
                        class="scan-cleanup-margins-grid"
                    >
                        <UFormField
                            v-for="side in marginSideFields"
                            :key="side.key"
                            :label="side.label"
                        >
                            <UInputNumber
                                :model-value="side.value"
                                :data-margin-side="side.key"
                                :min="0"
                                :max="SCAN_CLEANUP_MARGIN_MAX_MM"
                                :step="1"
                                @change="handleMarginChange(side.key, $event)"
                                @update:model-value="emitMargin(side.key, $event)"
                            />
                        </UFormField>
                    </div>
                </div>

                <UCheckbox
                    v-if="documentTab"
                    class="scan-cleanup-check"
                    :model-value="settings.matchPageSize"
                    :label="t('scanCleanup.pageSize.match')"
                    v-bind="lossless && settings.matchPageSize ? { description: t('scanCleanup.pageSize.matchLosslessNote') } : {}"
                    @update:model-value="updateDocument('matchPageSize', $event === true)"
                />

                <div
                    v-if="settings.matchPageSize"
                    class="scan-cleanup-selection-field"
                >
                    <ScanCleanupSettingLabel
                        control="placement"
                        :label="t('scanCleanup.settings.contentPlacement')"
                        :mixed="placementAlignment.mixed"
                        :overridden="overrideCounts.placement > 0"
                        @reset="emit('reset-control-override', 'placement')"
                    />
                    <!-- One radio group with two kinds of answer: follow the ink,
                    or pin the content to one of nine anchors on a page. -->
                    <div
                        ref="placementGroup"
                        class="scan-cleanup-placement"
                        role="radiogroup"
                        :aria-label="t('scanCleanup.settings.contentPlacement')"
                        @keydown="handlePlacementKeydown"
                    >
                        <button
                            v-if="inkAlignment"
                            type="button"
                            class="scan-cleanup-placement-ink"
                            :class="{ 'is-selected': inkAlignment.selected }"
                            role="radio"
                            :aria-checked="inkAlignment.selected"
                            :aria-label="inkAlignment.label"
                            :tabindex="placementTabIndex(inkAlignment.value)"
                            :data-placement-option="inkAlignment.value"
                            @click="emit('update-placement', inkAlignment.value)"
                        >
                            <UIcon
                                :name="inkAlignment.icon"
                                class="scan-cleanup-placement-ink-icon"
                                aria-hidden="true"
                            />
                            <span class="scan-cleanup-placement-ink-label">{{ inkAlignment.label }}</span>
                            <UIcon
                                v-if="inkAlignment.selected"
                                name="i-ph-check"
                                class="scan-cleanup-placement-ink-check"
                                aria-hidden="true"
                            />
                        </button>
                        <div class="scan-cleanup-placement-anchors">
                            <div class="scan-cleanup-placement-page">
                                <button
                                    v-for="item in anchorAlignments"
                                    :key="item.value"
                                    type="button"
                                    class="scan-cleanup-placement-anchor"
                                    :class="{ 'is-selected': item.selected }"
                                    role="radio"
                                    :aria-checked="item.selected"
                                    :aria-label="item.label"
                                    :tabindex="placementTabIndex(item.value)"
                                    :data-placement-option="item.value"
                                    :data-placement-anchor="item.value"
                                    @click="emit('update-placement', item.value)"
                                >
                                    <UIcon
                                        :name="item.icon"
                                        aria-hidden="true"
                                    />
                                </button>
                            </div>
                            <span
                                class="scan-cleanup-placement-caption"
                                :class="{ 'is-hint': !selectedAnchorLabel }"
                                >{{ selectedAnchorLabel || t('scanCleanup.settings.contentPlacementFixedHint') }}</span
                            >
                        </div>
                    </div>
                    <p
                        v-if="placementHint"
                        class="scan-cleanup-option-description"
                        >{{ placementHint }}</p
                    >
                </div>
            </section>

            <section
                v-if="hasManualRows"
                class="scan-cleanup-option-group"
                data-settings-group="manual"
            >
                <ScanCleanupAutoValueRow
                    v-if="manualSplitState !== 'auto'"
                    :label="t('scanCleanup.settings.manualSplit')"
                    :state="manualSplitState"
                    @reset="emit('reset-manual-split')"
                />
                <ScanCleanupAutoValueRow
                    v-if="contentBoxesState !== 'auto'"
                    :label="t('scanCleanup.settings.contentBox')"
                    :state="contentBoxesState"
                    @reset="emit('reset-content-boxes')"
                />
                <ScanCleanupAutoValueRow
                    v-if="documentManualSkewShown"
                    :label="manualSkewLabel"
                    :state="manualSkewState"
                    :value-text="manualSkewValueText"
                    @reset="emit('reset-manual-skew')"
                />
            </section>

            <div
                v-if="footerShown"
                class="scan-cleanup-settings-footer"
                :data-settings-footer="tab"
            >
                <template v-if="documentTab">
                    <UCollapsible
                        v-if="!lossless"
                        v-model:open="advancedOpen"
                        :unmount-on-hide="false"
                        class="scan-cleanup-advanced"
                    >
                        <template #default="{ open: isAdvancedOpen }">
                            <!-- A closed section still says when the B&W threshold is not
                            neutral. The badge describes the trigger instead of
                            renaming it, so the button stays "Advanced". -->
                            <button
                                ref="advancedToggle"
                                type="button"
                                class="scan-cleanup-advanced-toggle"
                                :aria-expanded="isAdvancedOpen ? 'true' : 'false'"
                                :aria-describedby="!isAdvancedOpen && settings.thickness !== 0 ? advancedBadgeId : undefined"
                            >
                                <span class="scan-cleanup-advanced-label">
                                    <span>{{ t('scanCleanup.advanced.title') }}</span>
                                    <span
                                        v-if="!isAdvancedOpen && settings.thickness !== 0"
                                        :id="advancedBadgeId"
                                        class="scan-cleanup-advanced-badge"
                                        data-advanced-badge
                                        aria-hidden="true"
                                        >{{ bwThresholdBadge }}</span
                                    >
                                </span>
                                <UIcon
                                    name="i-ph-caret-right"
                                    class="scan-cleanup-advanced-icon"
                                    :class="{ 'is-open': isAdvancedOpen }"
                                    aria-hidden="true"
                                />
                            </button>
                        </template>
                        <template #content>
                            <div class="scan-cleanup-advanced-content">
                                <div class="scan-cleanup-selection-field">
                                    <ScanCleanupSettingLabel :label="t('scanCleanup.advanced.binarization.label')" />
                                    <USelect
                                        :model-value="binarizationModelValue"
                                        :items="binarizationItems"
                                        value-key="value"
                                        class="w-full"
                                        :aria-label="t('scanCleanup.advanced.binarization.label')"
                                        @update:model-value="updateDocument('binarization', $event)"
                                    />
                                </div>
                                <div
                                    v-if="bwThresholdShown"
                                    ref="bwThresholdRow"
                                    class="scan-cleanup-bw-threshold"
                                    data-bw-threshold
                                >
                                    <div class="scan-cleanup-setting-row">
                                        <span class="scan-cleanup-field-name">{{ t('scanCleanup.advanced.bwThreshold.label') }}</span>
                                        <span
                                            class="scan-cleanup-value-readout"
                                            :class="{ 'is-changed': settings.thickness !== 0 }"
                                            data-bw-threshold-value
                                            aria-hidden="true"
                                            >{{ bwThresholdValue }}</span
                                        >
                                    </div>
                                    <USlider
                                        class="scan-cleanup-bw-threshold-slider"
                                        color="primary"
                                        size="sm"
                                        :min="-5"
                                        :max="5"
                                        :step="1"
                                        :model-value="settings.thickness"
                                        :aria-label="t('scanCleanup.advanced.bwThreshold.label')"
                                        :aria-describedby="bwThresholdNote ? bwThresholdNoteId : undefined"
                                        @update:model-value="emit('thickness-input', $event ?? settings.thickness)"
                                    />
                                    <div
                                        class="scan-cleanup-bw-threshold-scale"
                                        aria-hidden="true"
                                    >
                                        <span>{{ t('scanCleanup.advanced.bwThreshold.lessInk') }}</span>
                                        <span class="scan-cleanup-bw-threshold-zero" />
                                        <span>{{ t('scanCleanup.advanced.bwThreshold.moreInk') }}</span>
                                    </div>
                                    <p
                                        v-if="bwThresholdNote"
                                        :id="bwThresholdNoteId"
                                        class="scan-cleanup-option-description"
                                        data-bw-threshold-note
                                        >{{ bwThresholdNote }}</p
                                    >
                                </div>
                                <div
                                    v-if="bilevelOutput"
                                    class="scan-cleanup-selection-field"
                                >
                                    <ScanCleanupSettingLabel :label="t('scanCleanup.advanced.despeckle.label')" />
                                    <USelect
                                        :model-value="despeckleLevelModelValue"
                                        :items="despeckleItems"
                                        value-key="value"
                                        class="w-full"
                                        :aria-label="t('scanCleanup.advanced.despeckle.label')"
                                        @update:model-value="updateDocument('despeckleLevel', $event)"
                                    />
                                </div>
                                <UCheckbox
                                    class="scan-cleanup-check"
                                    :model-value="normalizeIlluminationModelValue"
                                    :label="t('scanCleanup.advanced.normalizeIllumination')"
                                    @update:model-value="updateDocument('normalizeIllumination', $event === true)"
                                />
                                <UCheckbox
                                    class="scan-cleanup-check"
                                    :model-value="autoDewarpModelValue"
                                    :label="t('scanCleanup.advanced.autoDewarp')"
                                    @update:model-value="updateDocument('autoDewarp', $event === true)"
                                />
                                <ScanCleanupAutoValueRow
                                    v-if="autoDewarpModelValue"
                                    :label="t('scanCleanup.advanced.autoDewarpDepth')"
                                    :state="autoDewarpDepthState"
                                    @reset="updateDocument('autoDewarpDepth', undefined)"
                                >
                                    <template #entry>
                                        <UInputNumber
                                            :model-value="autoDewarpDepthModelValue"
                                            :min="SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MIN"
                                            :max="SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MAX"
                                            :step="0.1"
                                            :placeholder="t('scanCleanup.advanced.autoDewarpDepthAutomatic')"
                                            :aria-label="t('scanCleanup.advanced.autoDewarpDepth')"
                                            @update:model-value="emitAutoDewarpDepth"
                                        />
                                    </template>
                                </ScanCleanupAutoValueRow>
                            </div>
                        </template>
                    </UCollapsible>

                    <UPopover
                        v-if="documentResettable"
                        v-model:open="resetOpen"
                        portal
                        :content="{ side: 'top', align: 'center' }"
                    >
                        <UButton
                            type="button"
                            class="scan-cleanup-footer-action"
                            data-reset-document
                            color="neutral"
                            variant="outline"
                            size="sm"
                            icon="i-ph-arrow-u-up-left"
                            :label="t('scanCleanup.settingsBadges.reset')"
                            :ui="{ label: 'scan-cleanup-footer-label' }"
                        />
                        <template #content>
                            <div class="scan-cleanup-reset-confirmation">
                                <strong>{{ t('scanCleanup.settings.resetDocument.confirm') }}</strong>
                                <span>{{ t('scanCleanup.settings.resetDocument.body') }}</span>
                                <span v-if="changedSettings.length > 0">{{ changedSettingsSummary }}</span>
                                <div class="scan-cleanup-reset-actions">
                                    <UButton
                                        type="button"
                                        color="neutral"
                                        variant="ghost"
                                        size="sm"
                                        :label="t('common.cancel')"
                                        @click="resetOpen = false"
                                    />
                                    <UButton
                                        type="button"
                                        color="primary"
                                        size="sm"
                                        data-reset-document-confirm
                                        :label="t('scanCleanup.pages.resetAction')"
                                        @click="confirmDocumentReset"
                                    />
                                </div>
                            </div>
                        </template>
                    </UPopover>
                </template>

                <template v-else>
                    <UDropdownMenu
                        :items="applyScopeItems"
                        :content="{ side: 'bottom', align: 'end' }"
                    >
                        <UButton
                            type="button"
                            class="scan-cleanup-footer-action"
                            data-copy-page-settings
                            color="neutral"
                            variant="outline"
                            size="sm"
                            :label="t('scanCleanup.settings.applyThisPageTo')"
                            trailing-icon="i-ph-caret-down"
                        />
                    </UDropdownMenu>
                    <AppTooltip
                        :text="selectionRunDisabledReason"
                        :disabled="selectionRunDisabledReason === ''"
                        usefulness="always"
                    >
                        <UButton
                            type="button"
                            class="scan-cleanup-footer-action"
                            data-run-selection
                            color="primary"
                            variant="soft"
                            size="sm"
                            icon="i-ph-play"
                            :label="selectionRunLabel"
                            :disabled="!canRunSelection"
                            @click="emit('run-selection')"
                        />
                    </AppTooltip>
                    <UButton
                        v-if="hasPageOverrides"
                        type="button"
                        class="scan-cleanup-footer-action"
                        data-reset-pages
                        color="neutral"
                        variant="ghost"
                        size="sm"
                        icon="i-ph-arrow-u-up-left"
                        :label="pageResetLabel"
                        @click="emit('reset-page-overrides')"
                    />
                    <ScanCleanupPageFindings
                        v-if="pageFacts"
                        part="details"
                        :facts="pageFacts"
                        :page-number="pageNumber"
                    />
                </template>
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import type {
    IScanCleanupKeepHalfSuggestion,
    IScanCleanupMarginsMm,
    IScanCleanupNormalizedRect,
    IScanCleanupNormalizedSplit,
    IScanCleanupOptions,
    TScanCleanupOutputHalf,
    TScanCleanupOutputMode,
    TScanCleanupPageAlignment,
    TScanCleanupPageLayoutOverride,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MAX,
    SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MIN,
    SCAN_CLEANUP_MANUAL_SKEW_MAX_DEGREES,
    SCAN_CLEANUP_MANUAL_SKEW_MIN_DEGREES,
    SCAN_CLEANUP_MARGIN_MAX_MM,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { DEFAULT_SCAN_CLEANUP_PAGE_OVERRIDE, getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { requirePageNumber } from '@contracts/pageNumbers';
import ScanCleanupAutoValueRow from '@app/modules/scan-cleanup/components/settings/ScanCleanupAutoValueRow.vue';
import ScanCleanupPageFindings from '@app/modules/scan-cleanup/components/settings/ScanCleanupPageFindings.vue';
import ScanCleanupSettingLabel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingLabel.vue';
import ScanCleanupSegmented from '@app/modules/scan-cleanup/components/ScanCleanupSegmented.vue';
import type { TScanCleanupOverrideControl, TScanCleanupSettingsTab } from '@app/modules/scan-cleanup/composables/useScanCleanupSelection';
import type { IScanCleanupPageFacts } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import type { IScanCleanupMixedValue } from '@app/modules/scan-cleanup/runtime/scanCleanupSelectionOverrides';
import type { TScanCleanupMarginTarget } from '@app/modules/scan-cleanup/runtime/updateScanCleanupMargins';
import {
    formatScanCleanupSettingsBadge,
    formatScanCleanupThickness,
} from '@app/modules/scan-cleanup/runtime/formatScanCleanupSettingsBadge';
import { SCAN_CLEANUP_MARGIN_SIDES, scanCleanupMarginsUniform } from '@app/modules/scan-cleanup/runtime/updateScanCleanupMargins';

interface ISelectItem<TValue extends string = string> {
    value: TValue;
    label: string;
    disabled?: boolean;
}

interface IScanCleanupOverrideCounts {
    layout: number;
    margins: number;
    outputMode: number;
    placement: number;
    rotation: number;
}

const {
    alignmentItems,
    applyScopeItems,
    blankPageCount,
    canRunSelection,
    changedSettings,
    contentBoxes,
    detectedSkewDegrees,
    hasDocumentOverrides,
    hasPageOverrides,
    layout,
    layoutItems,
    manualSplit,
    manualSkew,
    margins,
    marginsLinked,
    outputItems,
    outputModeOverride,
    outputModeOverrideItems,
    overrideCounts,
    pageFacts,
    pageNumber,
    placementAlignment,
    previewOutputMode,
    readingOrderItems,
    rotation,
    rotationItems,
    selectedCount,
    selectionRunDisabledReason,
    selectionRunLabel,
    settings,
    showReadingOrder,
    tab,
    totalPages,
} = defineProps<{
    alignmentItems: Array<{
        value: TScanCleanupPageAlignment;
        icon: string;
        label: string;
    }>;
    applyScopeItems: Array<
        | {
              label: string;
              type: 'label';
          }
        | {
              label: string;
              onSelect: () => void;
          }
    >;
    blankPageCount: number;
    /** Whether the Pages tab's pages can be cleaned up on their own now. */
    canRunSelection: boolean;
    /** Labels of the settings that differ from the defaults. */
    changedSettings: readonly string[];
    contentBoxes: IScanCleanupMixedValue<Partial<Record<TScanCleanupOutputHalf, IScanCleanupNormalizedRect>>>;
    /** The angle detection found for the page on screen, on the Pages tab with one page. */
    detectedSkewDegrees: number | undefined;
    /** Any page has its own settings, or the values every page inherits differ from the built-in ones. */
    hasDocumentOverrides: boolean;
    /** One of the Pages tab's pages has its own settings. */
    hasPageOverrides: boolean;
    layout: IScanCleanupMixedValue<IScanCleanupOptions['layoutMode'] | TScanCleanupPageLayoutOverride>;
    layoutItems: ISelectItem[];
    manualSplit: IScanCleanupMixedValue<IScanCleanupNormalizedSplit | null>;
    manualSkew: IScanCleanupMixedValue<number | undefined>;
    margins: IScanCleanupMixedValue<IScanCleanupMarginsMm>;
    marginsLinked: boolean;
    outputItems: Array<ISelectItem<IScanCleanupOptions['outputMode']> & { fullLabel: string }>;
    outputModeOverride: IScanCleanupMixedValue<TScanCleanupOutputMode | undefined>;
    outputModeOverrideItems: ISelectItem[];
    overrideCounts: IScanCleanupOverrideCounts;
    /** What is known about the page on the Pages tab with one page, for its findings. */
    pageFacts: IScanCleanupPageFacts | null;
    pageNumber: number;
    placementAlignment: IScanCleanupMixedValue<TScanCleanupPageAlignment>;
    /** The output mode of the page on screen; `undefined` while Auto has not decided it. */
    previewOutputMode: TScanCleanupOutputMode | undefined;
    readingOrderItems: Array<ISelectItem<IScanCleanupOptions['readingOrder']>>;
    rotation: IScanCleanupMixedValue<TScanCleanupPageRotation>;
    rotationItems: ISelectItem[];
    selectedCount: number;
    selectionRunDisabledReason: string;
    selectionRunLabel: string;
    settings: IScanCleanupOptions;
    /** Reading order only matters once some page is cut into two. */
    showReadingOrder: boolean;
    tab: TScanCleanupSettingsTab;
    totalPages: number;
}>();
const emit = defineEmits<{
    'check-crop': [half: TScanCleanupOutputHalf];
    'keep-size': [];
    'keep-half': [suggestion: IScanCleanupKeepHalfSuggestion];
    'margin-interaction': [active: boolean];
    'reset-control-override': [control: TScanCleanupOverrideControl];
    'reset-content-boxes': [];
    'reset-manual-split': [];
    'reset-manual-skew': [];
    'reset-page-overrides': [];
    'reset-settings': [];
    'run-selection': [];
    'thickness-input': [value: number | number[]];
    'update-document-output': [value: string | number];
    'update-layout': [value: string | number];
    'update-margin': [target: TScanCleanupMarginTarget, value: number];
    'update-manual-skew': [value: number | undefined];
    'update-output-mode': [value: string | number];
    'update:margins-linked': [value: boolean];
    'update-placement': [value: TScanCleanupPageAlignment];
    'update-rotation': [value: string | number];
    'update-setting': [key: keyof IScanCleanupOptions, value: IScanCleanupOptions[keyof IScanCleanupOptions]];
    'update:tab': [value: TScanCleanupSettingsTab];
}>();
const { t } = useTypedI18n();
const resetOpen = ref(false);
const advancedOpen = ref(false);
const advancedBadgeId = useId();
const bwThresholdNoteId = useId();
const lossless = computed(() => settings.preserveOriginalQuality === true);
const documentTab = computed(() => tab === 'document');
const tabItems = computed(() => [
    {
        value: 'document',
        label: t('scanCleanup.settings.tabs.document'),
        attrs: { 'data-settings-tab': 'document' },
    },
    {
        value: 'pages',
        label:
            selectedCount >= 2
                ? t('scanCleanup.settings.tabs.pages', { count: selectedCount })
                : t('scanCleanup.settings.tabs.page', { page: pageNumber }),
        attrs: { 'data-settings-tab': 'pages' },
    },
]);
const changedSettingsSummary = computed(() => t('scanCleanup.settings.changedFromDefaults', { settings: changedSettings.join(', ') }));
// Original images is a fifth output, stored as `preserveOriginalQuality`
// beside the raster mode it leaves untouched for when it is turned off.
const documentOutputItems = computed(() => [
    ...outputItems.map((item) => ({
        value: item.value,
        label: item.fullLabel,
    })),
    {
        value: 'original' as const,
        label: t('scanCleanup.output.preserveOriginalQuality'),
    },
]);
const documentOutputModelValue = computed(() => (lossless.value ? 'original' : settings.outputMode));
const pageResetLabel = computed(() =>
    selectedCount >= 2 ? t('scanCleanup.settings.resetPages', { count: selectedCount }) : t('scanCleanup.settings.resetPage'),
);
const alignmentChoices = computed(() =>
    alignmentItems.map((item) => ({
        ...item,
        selected: !placementAlignment.mixed && placementAlignment.value === item.value,
    })),
);
const inkAlignment = computed(() => alignmentChoices.value.find((item) => item.value === 'ink'));
const anchorAlignments = computed(() => alignmentChoices.value.filter((item) => item.value !== 'ink'));
const selectedAnchorLabel = computed(() => anchorAlignments.value.find((item) => item.selected)?.label ?? '');
const placementGroup = useTemplateRef<HTMLElement>('placementGroup');
const orderedPlacementValues = computed(() => [
    ...(inkAlignment.value ? [inkAlignment.value.value] : []),
    ...anchorAlignments.value.map((item) => item.value),
]);
const activePlacementTabValue = computed(
    () => alignmentChoices.value.find((item) => item.selected)?.value ?? orderedPlacementValues.value[0],
);

function placementTabIndex(value: TScanCleanupPageAlignment) {
    return value === activePlacementTabValue.value ? 0 : -1;
}

function handlePlacementKeydown(event: KeyboardEvent) {
    const values = orderedPlacementValues.value;
    if (values.length === 0) {
        return;
    }
    const target = event.target instanceof HTMLElement ? event.target.closest<HTMLElement>('[data-placement-option]') : null;
    const currentValue = target?.dataset.placementOption as TScanCleanupPageAlignment | undefined;
    const currentIndex = currentValue === undefined ? -1 : values.indexOf(currentValue);
    if (currentIndex < 0) {
        return;
    }
    let nextIndex = -1;
    switch (event.key) {
        case 'ArrowRight':
        case 'ArrowDown':
            nextIndex = (currentIndex + 1) % values.length;
            break;
        case 'ArrowLeft':
        case 'ArrowUp':
            nextIndex = (currentIndex - 1 + values.length) % values.length;
            break;
        case 'Home':
            nextIndex = 0;
            break;
        case 'End':
            nextIndex = values.length - 1;
            break;
        default:
            return;
    }
    event.preventDefault();
    const nextValue = values[nextIndex]!;
    const alreadySelected = alignmentChoices.value.some((choice) => choice.value === nextValue && choice.selected);
    if (!alreadySelected) {
        emit('update-placement', nextValue);
    }
    void nextTick(() => {
        placementGroup.value?.querySelector<HTMLElement>(`[data-placement-option="${nextValue}"]`)?.focus();
    });
}
const marginSideFields = computed(() =>
    SCAN_CLEANUP_MARGIN_SIDES.map((side) => ({
        key: side.key,
        label: t(side.labelKey),
        value: margins.mixed ? null : (margins.value?.[side.key] ?? null),
    })),
);
const binarizationModelValue = computed(() => settings.binarization ?? 'auto');
const despeckleLevelModelValue = computed(() => settings.despeckleLevel ?? ((settings.despeckle ?? true) ? 'normal' : 'off'));
const normalizeIlluminationModelValue = computed(() => settings.normalizeIllumination ?? true);
const autoDewarpModelValue = computed(() => settings.autoDewarp ?? false);
const autoDewarpDepthModelValue = computed(() => settings.autoDewarpDepth ?? null);
const outputDescription = computed(() =>
    lossless.value ? t('scanCleanup.output.losslessDisabledOptions') : t(`scanCleanup.output.description.${settings.outputMode}`),
);
// Automatic dewarping replaces the detected content boxes with a reshaped
// page, so `ink` has nothing to anchor to and every output falls back to the
// top-centre position. Say so where the choice is made rather than letting the
// preview quietly disagree with the setting.
const placementHint = computed(() =>
    !placementAlignment.mixed && placementAlignment.value === 'ink' && settings.autoDewarp === true
        ? t('scanCleanup.settings.inkNeedsContentBoxes')
        : '',
);
const binarizationItems = computed(() =>
    (['auto', 'otsu', 'sauvola', 'wolf'] as const).map((value) => ({
        value,
        label: t(`scanCleanup.advanced.binarization.${value}`),
    })),
);
const despeckleItems = computed(() =>
    (['off', 'cautious', 'normal', 'aggressive'] as const).map((value) => ({
        value,
        label: t(`scanCleanup.advanced.despeckle.${value}`),
    })),
);

const layoutModelValue = computed(() => (layout.mixed ? 'mixed' : (layout.value ?? 'auto')));
const rotationModelValue = computed(() => (rotation.mixed ? '' : String(rotation.value ?? 0)));
const rotationSegments = computed(() => rotationItems.filter((item) => item.value !== 'mixed'));
const outputModeOverrideModelValue = computed(() => (outputModeOverride.mixed ? 'mixed-values' : (outputModeOverride.value ?? 'auto')));
const linkedMarginValue = computed(() =>
    margins.mixed || !margins.value || !scanCleanupMarginsUniform(margins.value) ? null : margins.value.topMm,
);
const hasContentBoxes = computed(() => contentBoxes.mixed || Object.keys(contentBoxes.value ?? {}).length > 0);
const manualSkewState = computed(() => (manualSkew.mixed ? 'mixed' : manualSkew.value === undefined ? 'auto' : 'manual'));
const manualSkewLabel = computed(() => t('scanCleanup.settings.manualSkew'));
const manualSkewRange = computed(() =>
    t('scanCleanup.settings.manualSkewRange', {
        min: SCAN_CLEANUP_MANUAL_SKEW_MIN_DEGREES,
        max: SCAN_CLEANUP_MANUAL_SKEW_MAX_DEGREES,
    }),
);
// An automatic page starts the stepper from the angle detection found, so a
// nudge corrects that angle; otherwise from the neutral 0°, because a null
// number field steps to its minimum. Showing a value emits nothing: only an
// edit or a step writes an override, and a mixed selection stays empty.
const manualSkewEntryValue = computed(() => {
    if (manualSkew.mixed) {
        return null;
    }
    if (manualSkew.value !== undefined) {
        return manualSkew.value;
    }
    return selectedCount < 2 && detectedSkewDegrees !== undefined ? Number(detectedSkewDegrees.toFixed(1)) : 0;
});
const manualSkewValueText = computed(() => {
    const value = manualSkew.value;
    if (manualSkew.mixed || value === undefined) {
        return undefined;
    }
    return `${value > 0 ? '+' : ''}${value.toFixed(1)}°`;
});
const manualSplitState = computed(() => (manualSplit.mixed ? 'mixed' : manualSplit.value === null ? 'auto' : 'manual'));
const contentBoxesState = computed(() => (contentBoxes.mixed ? 'mixed' : hasContentBoxes.value ? 'manual' : 'auto'));
// The Document tab has no deskew entry: it only lists pages straightened by
// hand, so they can return to automatic in one place.
const documentManualSkewShown = computed(() => documentTab.value && !lossless.value && manualSkewState.value !== 'auto');
const hasManualRows = computed(
    () => manualSplitState.value !== 'auto' || contentBoxesState.value !== 'auto' || documentManualSkewShown.value,
);
// The B&W threshold and speckle removal only affect black-and-white output,
// which Auto produces for text pages, so they show while any page that is
// output can be black and white, whether by the document's mode or its own.
const bilevelOutput = computed(() => {
    if (lossless.value) {
        return false;
    }
    const overridePages = new Set(
        Object.keys(settings.pageOverrides)
            .map(Number)
            .filter((page) => Number.isSafeInteger(page) && page >= 1 && page <= totalPages),
    );
    return [
        ...(overridePages.size < totalPages ? [settings.pageOverrideDefaults ?? DEFAULT_SCAN_CLEANUP_PAGE_OVERRIDE] : []),
        ...[...overridePages].map((page) =>
            getScanCleanupPageOverride(settings.pageOverrides, requirePageNumber(page), settings.pageOverrideDefaults, settings.marginsMm),
        ),
    ].some((override) => !override.excluded && ['auto', 'bw', 'mixed'].includes(override.outputModeOverride ?? settings.outputMode));
});
// A threshold saved away from neutral stays in reach even when no page can
// use it now, so it can still be returned to 0.
const bwThresholdShown = computed(() => bilevelOutput.value || settings.thickness !== 0);
const advancedToggle = useTemplateRef<HTMLButtonElement>('advancedToggle');
const bwThresholdRow = useTemplateRef<HTMLElement>('bwThresholdRow');
// Returning the threshold to 0 can hide its row while the slider has keyboard
// focus. Focus then moves on to the next Advanced control, or back to the
// Advanced button when none follows, instead of dropping to the page body.
watch(
    bwThresholdShown,
    (shown) => {
        const row = bwThresholdRow.value;
        if (shown || !row?.contains(document.activeElement)) {
            return;
        }
        const next = Array.from(row.parentElement?.querySelectorAll<HTMLElement>('button, input, select, textarea, [tabindex]') ?? []).find(
            (element) =>
                !row.contains(element) &&
                element.tabIndex >= 0 &&
                !element.matches(':disabled') &&
                (row.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
        );
        void nextTick(() => (next?.isConnected ? next : advancedToggle.value)?.focus());
    },
    { flush: 'pre' },
);
const bwThresholdValue = computed(() => formatScanCleanupThickness(settings.thickness));
const bwThresholdBadge = computed(() => formatScanCleanupSettingsBadge(t, 'thickness', String(settings.thickness)));
// The slider is document-wide; the note says what it does to the page on
// screen, and waits for Auto to decide that page before saying either way.
const bwThresholdNote = computed(() => {
    switch (previewOutputMode) {
        case undefined:
            return t('scanCleanup.advanced.bwThreshold.previewUnresolved');
        case 'grayscale':
        case 'color':
            return t('scanCleanup.advanced.bwThreshold.previewUnaffected', { mode: t(`scanCleanup.output.${previewOutputMode}`) });
        default:
            return '';
    }
});
const documentResettable = computed(() => changedSettings.length > 0 || hasDocumentOverrides);
const footerShown = computed(() => !documentTab.value || !lossless.value || documentResettable.value);
const autoDewarpDepthState = computed(() => (settings.autoDewarpDepth === undefined ? 'auto' : 'manual'));

function selectTab(value: string) {
    if (value === 'document' || value === 'pages') {
        emit('update:tab', value);
    }
}

function confirmDocumentReset() {
    emit('reset-settings');
    resetOpen.value = false;
}

function emitMargin(target: TScanCleanupMarginTarget, value: number | null | undefined) {
    if (typeof value === 'number' && Number.isFinite(value)) {
        emit('update-margin', target, value);
    }
}

function handleMarginChange(target: TScanCleanupMarginTarget, value: unknown) {
    const rawValue = value instanceof Event && value.target instanceof HTMLInputElement ? value.target.value : value;
    if (rawValue === null || rawValue === undefined || rawValue === '') {
        return;
    }
    const nextValue = typeof rawValue === 'number' ? rawValue : Number(rawValue);
    if (!Number.isFinite(nextValue) || nextValue < 0 || nextValue > SCAN_CLEANUP_MARGIN_MAX_MM) {
        return;
    }
    const current = target === 'all' ? linkedMarginValue.value : margins.value?.[target];
    if (nextValue !== current) {
        emitMargin(target, nextValue);
    }
}

function handleMarginFocusOut(event: FocusEvent) {
    const control = event.currentTarget;
    if (control instanceof HTMLElement && event.relatedTarget instanceof Node && control.contains(event.relatedTarget)) {
        return;
    }
    emit('margin-interaction', false);
}

// The number field re-commits its shown value on blur, so tabbing through an
// automatic page would pin the angle it only displays. Only a changed value
// is an edit.
function emitManualSkew(value: number | null | undefined) {
    if (typeof value === 'number' && Number.isFinite(value) && value !== manualSkewEntryValue.value) {
        emit('update-manual-skew', value);
    }
}

function emitAutoDewarpDepth(value: number | null | undefined) {
    if (
        typeof value === 'number' &&
        Number.isFinite(value) &&
        value >= SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MIN &&
        value <= SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MAX
    ) {
        updateDocument('autoDewarpDepth', value);
    }
}

function updateDocument(key: keyof IScanCleanupOptions, value: unknown) {
    emit('update-setting', key, value as IScanCleanupOptions[keyof IScanCleanupOptions]);
}
</script>

<style scoped>
.scan-cleanup-settings-content {
    display: flex;
    height: 100%;
    min-height: 0;
    flex-direction: column;
}

/* The tabs sit in a bar as tall as the preview header beside it, so both
   headers share one baseline and one hairline. */
.scan-cleanup-settings-header {
    display: flex;
    box-sizing: border-box;
    height: var(--app-scan-header-height);
    min-height: var(--app-scan-header-height);
    flex: 0 0 var(--app-scan-header-height);
    align-items: center;
    overflow: hidden;
    border-block-end: var(--app-hairline-height) solid var(--app-sidebar-border);
    padding-inline: var(--app-space-12xl);
}

.scan-cleanup-settings-tabs {
    width: 100%;
}

/* One column that never grows past the rail: a long option such as a per-page
   output mode truncates inside its select instead of widening the panel. */
.scan-cleanup-settings-scroll {
    display: grid;
    min-height: 0;
    grid-template-columns: minmax(0, 1fr);
    flex: 1;
    align-content: start;
    overflow: hidden auto;
    overscroll-behavior: contain;
    padding: 0 var(--app-space-12xl) var(--app-space-16xl);
}

/* Sections stack with even rhythm: a caps heading, then fields spaced alike,
   and one hairline between sections, the footer included. */
.scan-cleanup-option-group {
    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-9xl);
    padding-block: var(--app-space-12xl) var(--app-space-15xl);
}

.scan-cleanup-option-group + .scan-cleanup-option-group,
.scan-cleanup-option-group + .scan-cleanup-settings-footer {
    border-block-start: var(--app-hairline-height) solid var(--app-sidebar-border);
}

.scan-cleanup-option-group h3 {
    margin: 0;
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: var(--app-letter-spacing-caps);
    line-height: var(--app-line-height-snug);
    text-transform: uppercase;
}

.scan-cleanup-selection-field,
.scan-cleanup-check-field,
.scan-cleanup-bw-threshold,
.scan-cleanup-margins-control {
    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
}

.scan-cleanup-option-description,
.scan-cleanup-inline-note {
    margin: 0;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

/* Selects, steppers and checkbox labels share the inspector's text size. */
.scan-cleanup-settings-scroll :deep(button[data-slot='base']),
.scan-cleanup-settings-scroll :deep(input[data-slot='base']) {
    font-size: var(--app-text-size-body-sm);
}

/* A checkbox is optically centred on its label's first line, so a label
   that wraps hangs under its own text rather than under the box. */
.scan-cleanup-check :deep([data-slot='container']) {
    height: var(--app-line-height-control);
}

.scan-cleanup-check :deep([data-slot='wrapper']) {
    margin-inline-start: var(--app-space-3xl);
}

.scan-cleanup-check :deep([data-slot='label']) {
    color: var(--ui-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-control);
}

.scan-cleanup-check :deep([data-slot='description']) {
    margin-block-start: var(--app-space-2xs);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

/* A note under a checkbox starts where the label's text starts. */
.scan-cleanup-check-field > .scan-cleanup-inline-note {
    padding-inline-start: calc(var(--app-icon-size-md) + var(--app-space-3xl));
}

/* The image-only notice: icon, sentence and Details link wrap as one note. */
.scan-cleanup-footnote {
    display: flex;
    min-width: 0;
    align-items: flex-start;
    gap: var(--app-space-3xl);
    border-radius: var(--app-radius-md);
    background: var(--ui-bg-elevated);
    padding: var(--app-space-3xl) var(--app-space-5xl);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

.scan-cleanup-footnote-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    margin-block-start: var(--app-space-2xs);
    color: var(--ui-text-dimmed);
}

.scan-cleanup-footnote-text {
    display: flex;
    min-width: 0;
    flex-wrap: wrap;
    align-items: baseline;
    column-gap: var(--app-space-md);
}

.scan-cleanup-details-trigger {
    padding: 0;
    font-size: inherit;
    font-weight: var(--app-font-weight-semibold);
    line-height: inherit;
}

.scan-cleanup-details-trigger:focus-visible {
    border-radius: var(--app-radius-xs);
    outline: var(--app-hairline-height) solid var(--ui-primary);
    outline-offset: var(--app-space-3xs);
}

.scan-cleanup-details-popover {
    display: grid;
    max-width: var(--app-scan-details-width);
    gap: var(--app-space-9xl);
    padding: var(--app-space-12xl);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-body-sm);
}

/* A field name with its value read out at the row's end. */
.scan-cleanup-setting-row {
    display: flex;
    min-width: 0;
    min-height: var(--app-control-height-xs);
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
}

.scan-cleanup-field-name {
    min-width: 0;
    color: var(--ui-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.scan-cleanup-value-readout {
    display: inline-grid;
    box-sizing: border-box;
    min-width: var(--app-control-height-sm);
    height: var(--app-scan-settings-affordance-height);
    flex: none;
    place-items: center;
    border-radius: var(--app-radius-full);
    background: var(--ui-bg-elevated);
    padding-inline: var(--app-space-3xl);
    color: var(--ui-text-toned);
    font-size: var(--app-text-size-caption);
    font-variant-numeric: tabular-nums;
    font-weight: var(--app-font-weight-semibold);
}

.scan-cleanup-value-readout.is-changed {
    background: var(--app-accent-soft-bg);
    color: var(--ui-primary);
}

.scan-cleanup-bw-threshold-slider :deep([data-slot='track']) {
    height: var(--app-range-track-height);
}

/* The scale under the slider: its ends, and a tick under the default. */
.scan-cleanup-bw-threshold-scale {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
    align-items: start;
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-caption);
    line-height: var(--app-line-height-snug);
}

.scan-cleanup-bw-threshold-scale > :last-child {
    text-align: end;
}

.scan-cleanup-bw-threshold-zero {
    width: var(--app-hairline-height);
    height: var(--app-space-lg);
    background: var(--ui-border);
}

/* The stepper's unit follows its number. The field reserves the unit's width
   at its end, so the number and unit stay centred between the steps as one
   reading; tabular digits are 1ch wide, which places the unit after them. */
.scan-cleanup-unit-field {
    --scan-cleanup-stepper-inset: calc(var(--app-control-height-sm) + var(--app-space-sm));
    --scan-cleanup-unit-space: calc(2ch + var(--app-space-sm));

    position: relative;
    display: grid;
    font-size: var(--app-text-size-body-sm);
}

.scan-cleanup-unit-field :deep(input[data-slot='base']) {
    padding-inline: var(--scan-cleanup-stepper-inset) calc(var(--scan-cleanup-stepper-inset) + var(--scan-cleanup-unit-space));
    font-variant-numeric: tabular-nums;
}

.scan-cleanup-unit-suffix {
    position: absolute;
    inset-block: 0;
    inset-inline-start: calc(50% - var(--scan-cleanup-unit-space) / 2 + var(--scan-cleanup-value-chars, 1) * 0.5ch + var(--app-space-sm));
    display: flex;
    align-items: center;
    color: var(--ui-text-dimmed);
    pointer-events: none;
}

/* A standalone toggle, raised like the toolbar's toggles. */
.scan-cleanup-margins-link.is-linked {
    background: var(--app-control-active-bg);
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-control-active-border);
    color: var(--ui-text);
}

.scan-cleanup-margins-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--app-space-3xl) var(--app-space-5xl);
}

.scan-cleanup-margins-grid :deep(label[data-slot='label']) {
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
}

.scan-cleanup-margins-grid :deep(input[data-slot='base']) {
    font-variant-numeric: tabular-nums;
}

/* Content placement: following the ink is one full-width choice; the nine
   fixed anchors sit on a small page, the chosen one named beside it. */
.scan-cleanup-placement {
    display: grid;
    min-width: 0;
    gap: var(--app-space-3xl);
}

.scan-cleanup-placement-ink {
    display: flex;
    box-sizing: border-box;
    min-width: 0;
    min-height: var(--app-control-height-sm);
    align-items: center;
    gap: var(--app-space-3xl);
    border: var(--app-hairline-height) solid var(--ui-border);
    border-radius: var(--app-radius-lg);
    background: var(--ui-bg);
    padding: var(--app-space-sm) var(--app-space-5xl);
    color: var(--ui-text);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
    text-align: start;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast);
}

.scan-cleanup-placement-ink-label {
    min-width: 0;
    flex: 1;
}

.scan-cleanup-placement-ink-icon,
.scan-cleanup-placement-ink-check {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
    flex: none;
}

.scan-cleanup-placement-ink-icon {
    color: var(--ui-text-dimmed);
}

.scan-cleanup-placement-ink:hover:not(:disabled, .is-selected) {
    border-color: var(--app-choice-selected-border);
    background: var(--app-toolbar-control-hover-bg);
}

/* Selected reads like the app's other selected choices; the check carries
   the accent. */
.scan-cleanup-placement-ink.is-selected {
    border-color: var(--app-choice-selected-border);
    background: var(--app-choice-selected-bg);
}

.scan-cleanup-placement-ink.is-selected .scan-cleanup-placement-ink-icon,
.scan-cleanup-placement-ink-check {
    color: var(--ui-primary);
}

.scan-cleanup-placement-anchors {
    display: flex;
    min-width: 0;
    align-items: center;
    gap: var(--app-space-9xl);
}

.scan-cleanup-placement-page {
    display: grid;
    flex: none;
    grid-template-columns: repeat(3, var(--app-control-height-xs));
    grid-auto-rows: var(--app-control-height-xs);
    gap: var(--app-space-3xs);
    border: var(--app-hairline-height) solid var(--ui-border);
    border-radius: var(--app-radius-lg);
    background: var(--app-toolbar-group-bg);
    padding: var(--app-space-3xs);
}

.scan-cleanup-placement-anchor {
    display: grid;
    place-items: center;
    border: 0;
    border-radius: var(--app-radius-xs);
    background: transparent;
    padding: 0;
    color: var(--ui-text-dimmed);
    cursor: pointer;
    font-size: var(--app-icon-size-xs);
    transition:
        background-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.scan-cleanup-placement-anchor:hover:not(:disabled, .is-selected) {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--ui-text);
}

.scan-cleanup-placement-anchor.is-selected {
    background: var(--ui-primary);
    color: var(--ui-primary-fg);
}

.scan-cleanup-placement-ink:focus-visible,
.scan-cleanup-placement-anchor:focus-visible {
    outline: var(--app-hairline-height) solid var(--ui-primary);
    outline-offset: var(--app-hairline-height);
}

.scan-cleanup-placement-ink:disabled,
.scan-cleanup-placement-anchor:disabled {
    cursor: not-allowed;
}

.scan-cleanup-placement-caption {
    min-width: 0;
    color: var(--ui-text-toned);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-body);
}

.scan-cleanup-placement-caption.is-hint {
    color: var(--ui-text-dimmed);
    font-weight: inherit;
}

/* One track as wide as the rail: a long translated label wraps inside it
   instead of widening the track and pushing the Advanced row past the rail. */
.scan-cleanup-settings-footer {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-3xl);
    padding-block-start: var(--app-space-sm);
}

.scan-cleanup-footer-action {
    width: 100%;
    justify-content: center;
}

.scan-cleanup-footer-action :deep(.scan-cleanup-footer-label) {
    text-align: center;
    white-space: normal;
}

.scan-cleanup-reset-confirmation {
    display: grid;
    max-width: var(--app-scan-reset-confirmation-width);
    gap: var(--app-space-5xl);
    padding: var(--app-space-9xl);
    color: var(--ui-text);
    font-size: var(--app-text-size-body-sm);
}

.scan-cleanup-reset-confirmation > span {
    color: var(--ui-text-muted);
}

.scan-cleanup-reset-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--app-space-sm);
}

.scan-cleanup-advanced,
.scan-cleanup-advanced-content {
    display: grid;
    min-width: 0;
}

.scan-cleanup-advanced-content {
    gap: var(--app-space-9xl);
    padding-block: var(--app-space-sm) var(--app-space-9xl);
}

/* The disclosure is a full-width row: its title, a badge while it hides a
   changed value, and a chevron in its own end track that turns down while it
   is open. When the rail is too narrow for title and badge side by side, the
   badge moves under the title, so the chevron always stays in view. */
.scan-cleanup-advanced-toggle {
    display: grid;
    width: 100%;
    min-width: 0;
    min-height: var(--app-control-height-sm);
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--app-space-3xl);
    border: 0;
    border-radius: var(--app-radius-md);
    background: transparent;
    padding: 0;
    color: var(--ui-text-toned);
    cursor: pointer;
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: var(--app-letter-spacing-caps);
    text-align: start;
    text-transform: uppercase;
}

.scan-cleanup-advanced-toggle:hover {
    color: var(--ui-text);
}

.scan-cleanup-advanced-toggle:focus-visible {
    outline: var(--app-hairline-height) solid var(--ui-primary);
    outline-offset: var(--app-space-xs);
}

.scan-cleanup-advanced-label {
    display: flex;
    min-width: 0;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-xs) var(--app-space-3xl);
}

.scan-cleanup-advanced-badge {
    min-width: 0;
    max-width: 100%;
    border-radius: var(--app-radius-full);
    background: var(--ui-bg-elevated);
    padding-inline: var(--app-space-3xl);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-caption);
    font-variant-numeric: tabular-nums;
    font-weight: var(--app-font-weight-medium);
    letter-spacing: normal;
    line-height: var(--app-scan-settings-affordance-height);
    overflow-wrap: anywhere;
    text-transform: none;
}

.scan-cleanup-advanced-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    color: var(--ui-text-dimmed);
    transition: transform var(--app-transition-standard);
}

.scan-cleanup-advanced-icon.is-open {
    transform: rotate(90deg);
}

@media (prefers-reduced-motion: reduce) {
    .scan-cleanup-advanced-icon {
        transition: none;
    }
}
</style>
