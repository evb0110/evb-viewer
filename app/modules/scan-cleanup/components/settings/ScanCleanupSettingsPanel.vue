<template>
    <div
        class="scan-cleanup-settings-content"
        :data-settings-tab-panel="tab"
    >
        <!-- The header reserves the same balanced gutters as the scrolling
        settings below it, so the tabs line up with every control. -->
        <div class="scan-cleanup-settings-header app-scroll-region--balanced">
            <AppSegmentedControl
                class="scan-cleanup-settings-tabs"
                variant="tabs"
                :model-value="tab"
                :items="tabItems"
                :group-label="t('toolbar.settings')"
                @update:model-value="selectTab"
            />
        </div>

        <div class="scan-cleanup-settings-scroll app-scrollbar app-scroll-region--balanced">
            <div class="scan-cleanup-settings-body">
                <p
                    v-if="compact && outputEstimate"
                    class="app-inspector-note"
                    >{{ outputEstimate }}</p
                >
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
                    class="app-inspector-section"
                    data-settings-group="output"
                >
                    <template v-if="documentTab">
                        <h3 class="app-inspector-title">{{ t('scanCleanup.output.label') }}</h3>
                        <div class="scan-cleanup-field-stack">
                            <AppSelect
                                :model-value="documentOutputModelValue"
                                :items="documentOutputItems"
                                wrap-value
                                class="scan-inspector-select"
                                content-class="scan-inspector-select-content"
                                data-document-output
                                :aria-label="t('scanCleanup.output.label')"
                                @update:model-value="emit('update-document-output', $event)"
                            />
                            <p
                                class="app-inspector-note"
                                data-output-description
                                >{{ outputDescription }}</p
                            >
                        </div>
                        <!-- One composed note: the icon, the sentence and its Details
                        link wrap together instead of truncating the sentence. -->
                        <div
                            v-if="!lossless"
                            class="scan-cleanup-footnote app-inspector-note"
                            data-rasterization-notice
                        >
                            <AppIcon
                                name="i-ph-info"
                                class="scan-cleanup-footnote-icon"
                                aria-hidden="true"
                            />
                            <div class="scan-cleanup-footnote-text">
                                <span>{{ t('scanCleanup.imageOnly') }}</span>
                                <details
                                    v-if="compact"
                                    class="scan-cleanup-inline-details"
                                >
                                    <summary class="scan-cleanup-details-trigger">{{ t('activity.details') }}</summary>
                                    <div class="scan-cleanup-details-copy">
                                        <p>{{ t('scanCleanup.rasterNotice') }}</p>
                                        <p>{{ t('scanCleanup.lossNotice') }}</p>
                                    </div>
                                </details>
                                <AppPopover v-else>
                                    <AppButton
                                        type="button"
                                        class="scan-cleanup-details-trigger"
                                        color="primary"
                                        variant="link"
                                        size="xs"
                                        :label="t('activity.details')"
                                    />
                                    <template #content>
                                        <div
                                            class="scan-cleanup-details-popover app-floating-scroll-region app-scrollbar"
                                            tabindex="0"
                                            role="region"
                                            :aria-label="t('activity.details')"
                                        >
                                            <p>{{ t('scanCleanup.rasterNotice') }}</p>
                                            <p>{{ t('scanCleanup.lossNotice') }}</p>
                                        </div>
                                    </template>
                                </AppPopover>
                            </div>
                        </div>
                    </template>
                    <div
                        v-else
                        class="scan-cleanup-primary-field"
                        data-settings-field="output-mode"
                    >
                        <ScanCleanupSettingLabel
                            as-heading
                            control="output-mode"
                            :label="t('scanCleanup.output.label')"
                            :mixed="outputModeOverride.mixed"
                            :overridden="overrideCounts.outputMode > 0"
                            @reset="emit('reset-control-override', 'output-mode')"
                        />
                        <AppSelect
                            :model-value="outputModeOverrideModelValue"
                            :items="outputModeOverrideItems"
                            wrap-value
                            class="scan-inspector-select"
                            content-class="scan-inspector-select-content"
                            data-page-output
                            :aria-label="t('scanCleanup.output.pageLabel')"
                            @update:model-value="emit('update-output-mode', $event)"
                        />
                        <p
                            v-if="pageAutoOutputNote"
                            class="app-inspector-note"
                            data-page-output-reason
                            >{{ pageAutoOutputNote }}</p
                        >
                    </div>
                </section>

                <section
                    class="app-inspector-section"
                    data-settings-group="layout"
                >
                    <div
                        class="scan-cleanup-primary-field"
                        data-settings-field="layout"
                    >
                        <ScanCleanupSettingLabel
                            as-heading
                            v-bind="documentTab ? {} : { control: 'layout' }"
                            :label="t('scanCleanup.groups.layout')"
                            :mixed="layout.mixed"
                            :overridden="overrideCounts.layout > 0"
                            @reset="emit('reset-control-override', 'layout')"
                        />
                        <AppSelect
                            :model-value="layoutModelValue"
                            :items="layoutItems"
                            wrap-value
                            class="scan-inspector-select"
                            content-class="scan-inspector-select-content"
                            data-page-layout-control
                            :aria-label="t('scanCleanup.layout.label')"
                            @update:model-value="emit('update-layout', $event)"
                        />
                    </div>

                    <div
                        class="app-inspector-row scan-cleanup-row"
                        :class="{ 'is-stacked': isMultiPageTab || compact }"
                        data-settings-field="rotation"
                    >
                        <ScanCleanupSettingLabel
                            v-bind="documentTab ? {} : { control: 'rotation' }"
                            :label="t('annotations.rotation')"
                            :mixed="rotation.mixed"
                            :overridden="overrideCounts.rotation > 0"
                            @reset="emit('reset-control-override', 'rotation')"
                        />
                        <AppSegmentedControl
                            class="scan-cleanup-rotation-control"
                            :model-value="rotationModelValue"
                            :items="rotationSegments"
                            :group-label="t('annotations.rotation')"
                            @update:model-value="emit('update-rotation', $event)"
                        />
                    </div>

                    <div
                        v-if="documentTab && showReadingOrder"
                        class="scan-cleanup-field-stack"
                        data-settings-field="reading-order"
                    >
                        <ScanCleanupSettingLabel :label="t('scanCleanup.layout.readingOrder')" />
                        <AppSegmentedControl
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
                        <AppCheckbox
                            class="scan-cleanup-check"
                            :model-value="settings.skipBlankPages"
                            :label="t('scanCleanup.crop.skipBlank')"
                            @update:model-value="updateDocument('skipBlankPages', $event === true)"
                        />
                        <span
                            v-if="blankPageCount > 0"
                            class="scan-cleanup-inline-note app-inspector-note"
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
                            <AppInputNumber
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
                    class="app-inspector-section"
                    data-settings-group="crop-and-size"
                >
                    <h3 class="app-inspector-title">{{ t('scanCleanup.groups.cropAndSize') }}</h3>
                    <AppCheckbox
                        v-if="documentTab"
                        class="scan-cleanup-check"
                        :model-value="settings.crop"
                        :label="t('scanCleanup.crop.label')"
                        @update:model-value="updateDocument('crop', $event === true)"
                    />

                    <div
                        class="scan-cleanup-margins-control"
                        data-settings-field="margins"
                        @focusin="emit('margin-interaction', true)"
                        @focusout="handleMarginFocusOut"
                    >
                        <div
                            class="app-inspector-row scan-cleanup-row scan-cleanup-margins-row"
                            :class="{
                                'is-stacked': (isMultiPageTab || compact) && marginsLinked,
                                'is-unlinked': !marginsLinked,
                            }"
                        >
                            <ScanCleanupSettingLabel
                                v-bind="documentTab ? {} : { control: 'margins' }"
                                :label="t('scanCleanup.margins.title')"
                                :mixed="margins.mixed"
                                :overridden="overrideCounts.margins > 0"
                                @reset="emit('reset-control-override', 'margins')"
                            />
                            <div
                                class="scan-cleanup-margins-value"
                                :class="{ 'is-unlinked': !marginsLinked }"
                            >
                                <div
                                    v-if="marginsLinked"
                                    class="scan-cleanup-unit-field"
                                    :style="{ '--scan-cleanup-value-chars': String(linkedMarginValue ?? '').length }"
                                >
                                    <AppInputNumber
                                        data-margin-side="all"
                                        density="compact"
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
                                        >{{ t('crop.unitMillimeters') }}</span
                                    >
                                </div>
                                <AppTooltip
                                    :text="t('scanCleanup.margins.linkTooltip')"
                                    usefulness="always"
                                >
                                    <AppButton
                                        type="button"
                                        class="scan-cleanup-margins-link"
                                        :class="{ 'is-linked': marginsLinked }"
                                        data-margins-link
                                        color="neutral"
                                        variant="ghost"
                                        size="sm"
                                        square
                                        :icon="marginsLinked ? 'i-ph-link-simple' : 'i-ph-link-simple-break'"
                                        role="switch"
                                        :aria-checked="marginsLinked"
                                        :aria-label="t('scanCleanup.margins.link')"
                                        @click="emit('update:margins-linked', !marginsLinked)"
                                    />
                                </AppTooltip>
                            </div>
                        </div>
                        <div
                            v-if="!marginsLinked"
                            class="scan-cleanup-margins-grid"
                        >
                            <AppFormField
                                v-for="side in marginSideFields"
                                :key="side.key"
                                :label="side.label"
                            >
                                <div
                                    class="scan-cleanup-unit-field"
                                    :style="{ '--scan-cleanup-value-chars': String(side.value ?? '').length }"
                                >
                                    <AppInputNumber
                                        :model-value="side.value"
                                        :data-margin-side="side.key"
                                        density="compact"
                                        :min="0"
                                        :max="SCAN_CLEANUP_MARGIN_MAX_MM"
                                        :step="1"
                                        @change="handleMarginChange(side.key, $event)"
                                        @update:model-value="emitMargin(side.key, $event)"
                                    />
                                    <span
                                        v-if="side.value !== null"
                                        class="scan-cleanup-unit-suffix"
                                        aria-hidden="true"
                                        >{{ t('crop.unitMillimeters') }}</span
                                    >
                                </div>
                            </AppFormField>
                        </div>
                    </div>

                    <AppCheckbox
                        v-if="documentTab"
                        class="scan-cleanup-check"
                        :model-value="settings.matchPageSize"
                        :label="t('scanCleanup.pageSize.match')"
                        @update:model-value="updateDocument('matchPageSize', $event === true)"
                    />

                    <div
                        v-if="documentTab && settings.matchPageSize && matchedSizeSummary"
                        class="scan-cleanup-matched-size-summary app-inspector-note"
                        data-matched-size-summary
                    >
                        <span data-matched-size-dimensions>{{ matchedSizeSummary.dimensionsText }}</span>
                        <div
                            v-if="matchedSizeSummary.drivers.length > 0"
                            class="scan-cleanup-matched-size-drivers"
                        >
                            <template
                                v-for="(driver, index) in matchedSizeSummary.drivers"
                                :key="driver.key"
                            >
                                <span
                                    v-if="index > 0"
                                    aria-hidden="true"
                                    >·</span
                                >
                                <span class="scan-cleanup-matched-size-driver">
                                    <span>{{ driver.prefix }}</span>
                                    <button
                                        type="button"
                                        class="scan-cleanup-matched-size-link"
                                        :data-matched-size-driver="driver.key"
                                        :disabled="disabled"
                                        @click="emit('inspect-page', driver.pageNumber)"
                                        >{{ driver.pageLabel }}</button
                                    >
                                </span>
                            </template>
                        </div>
                    </div>

                    <div
                        v-if="settings.matchPageSize"
                        class="scan-cleanup-field-stack"
                        data-settings-field="placement"
                    >
                        <ScanCleanupSettingLabel
                            v-bind="documentTab ? {} : { control: 'placement' }"
                            :label="t('scanCleanup.settings.contentPlacement')"
                            :label-id="placementLabelId"
                            :mixed="placementAlignment.mixed"
                            :overridden="overrideCounts.placement > 0"
                            @reset="resetPlacementOverride"
                        />
                        <AppPopover
                            v-model:open="placementOpen"
                            portal
                            :content="{ side: 'bottom', align: 'end', sideOffset: 6 }"
                        >
                            <button
                                ref="placementTrigger"
                                type="button"
                                class="scan-cleanup-placement-trigger"
                                :class="{ 'is-mixed': placementAlignment.mixed }"
                                data-placement-trigger
                                :disabled="disabled"
                                aria-haspopup="dialog"
                                :aria-expanded="placementOpen ? 'true' : 'false'"
                                :aria-labelledby="`${placementLabelId} ${placementValueId}`"
                            >
                                <AppIcon
                                    v-if="currentPlacement"
                                    :name="currentPlacement.icon"
                                    class="scan-cleanup-placement-trigger-icon"
                                    aria-hidden="true"
                                />
                                <AppTooltip
                                    :text="placementTriggerLabel"
                                    usefulness="overflow"
                                    :disabled="placementOpen"
                                >
                                    <span
                                        :id="placementValueId"
                                        class="scan-cleanup-placement-trigger-label"
                                        >{{ placementTriggerLabel }}</span
                                    >
                                </AppTooltip>
                                <AppIcon
                                    name="i-ph-caret-down"
                                    class="scan-cleanup-placement-trigger-caret"
                                    :class="{ 'is-open': placementOpen }"
                                    aria-hidden="true"
                                />
                            </button>
                            <template #content>
                                <!-- One radio group revealed on demand: follow the ink,
                                or pin the content to one of nine anchors on a page. -->
                                <div
                                    ref="placementGroup"
                                    class="scan-cleanup-placement-popover app-floating-scroll-region app-scrollbar"
                                    role="radiogroup"
                                    :aria-label="t('scanCleanup.settings.contentPlacement')"
                                    :inert="!placementOpen"
                                    @keydown.escape.prevent.stop="closePlacementPopover(true)"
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
                                        @click="choosePlacement(inkAlignment.value)"
                                        @keydown="handlePlacementKeydown($event, inkAlignment.value)"
                                    >
                                        <AppIcon
                                            :name="inkAlignment.icon"
                                            class="scan-cleanup-placement-ink-icon"
                                            aria-hidden="true"
                                        />
                                        <span class="scan-cleanup-placement-ink-label">{{ inkAlignment.label }}</span>
                                        <AppIcon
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
                                                @mouseenter="hoveredAnchorLabel = item.label"
                                                @mouseleave="hoveredAnchorLabel = ''"
                                                @focus="hoveredAnchorLabel = item.label"
                                                @blur="hoveredAnchorLabel = ''"
                                                @click="choosePlacement(item.value)"
                                                @keydown="handlePlacementKeydown($event, item.value)"
                                            >
                                                <AppIcon
                                                    :name="item.icon"
                                                    aria-hidden="true"
                                                />
                                            </button>
                                        </div>
                                        <span
                                            class="scan-cleanup-placement-caption"
                                            :class="{ 'is-hint': !placementAnchorCaption }"
                                            >{{ placementAnchorCaption || t('scanCleanup.settings.contentPlacementFixedHint') }}</span
                                        >
                                    </div>
                                </div>
                            </template>
                        </AppPopover>
                        <p
                            v-if="placementHint"
                            class="app-inspector-note"
                            >{{ placementHint }}</p
                        >
                    </div>
                </section>

                <section
                    v-if="hasManualRows"
                    class="app-inspector-section"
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

                <section
                    v-if="footerShown"
                    class="app-inspector-section scan-cleanup-settings-footer"
                    :data-settings-footer="tab"
                >
                    <template v-if="documentTab">
                        <AppCollapsible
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
                                    class="app-disclosure scan-cleanup-advanced-toggle"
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
                                    <AppIcon
                                        name="i-ph-caret-right"
                                        class="scan-cleanup-advanced-icon"
                                        :class="{ 'is-open': isAdvancedOpen }"
                                        aria-hidden="true"
                                    />
                                </button>
                            </template>
                            <template #content>
                                <div class="scan-cleanup-advanced-content">
                                    <div class="scan-cleanup-field-stack">
                                        <ScanCleanupSettingLabel :label="t('scanCleanup.advanced.binarization.label')" />
                                        <AppSelect
                                            :model-value="binarizationModelValue"
                                            :items="binarizationItems"
                                            wrap-value
                                            class="scan-inspector-select"
                                            content-class="scan-inspector-select-content"
                                            :aria-label="t('scanCleanup.advanced.binarization.label')"
                                            :aria-describedby="binarizationDescriptionId"
                                            @update:model-value="updateDocument('binarization', $event)"
                                        />
                                        <p
                                            :id="binarizationDescriptionId"
                                            class="app-inspector-note"
                                            data-binarization-description
                                            >{{ binarizationDescription }}</p
                                        >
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
                                        <AppSlider
                                            :min="-5"
                                            :max="5"
                                            :step="1"
                                            :disabled="disabled"
                                            :model-value="settings.thickness"
                                            :aria-label="t('scanCleanup.advanced.bwThreshold.label')"
                                            :aria-describedby="bwThresholdNote ? bwThresholdNoteId : undefined"
                                            @update:model-value="emit('thickness-input', $event)"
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
                                            class="app-inspector-note"
                                            data-bw-threshold-note
                                            >{{ bwThresholdNote }}</p
                                        >
                                    </div>
                                    <div
                                        v-if="bilevelOutput"
                                        class="scan-cleanup-field-stack"
                                    >
                                        <ScanCleanupSettingLabel :label="t('scanCleanup.advanced.despeckle.label')" />
                                        <AppSelect
                                            :model-value="despeckleLevelModelValue"
                                            :items="despeckleItems"
                                            wrap-value
                                            class="scan-inspector-select"
                                            content-class="scan-inspector-select-content"
                                            :aria-label="t('scanCleanup.advanced.despeckle.label')"
                                            @update:model-value="updateDocument('despeckleLevel', $event)"
                                        />
                                    </div>
                                    <AppCheckbox
                                        class="scan-cleanup-check"
                                        :model-value="normalizeIlluminationModelValue"
                                        :label="t('scanCleanup.advanced.normalizeIllumination')"
                                        @update:model-value="updateDocument('normalizeIllumination', $event === true)"
                                    />
                                    <AppCheckbox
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
                                            <AppInputNumber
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
                        </AppCollapsible>

                        <AppPopover
                            v-if="documentResettable"
                            v-model:open="resetOpen"
                            portal
                            :content="{ side: 'top', align: 'center' }"
                        >
                            <AppButton
                                type="button"
                                class="scan-cleanup-footer-action"
                                wrap-label
                                data-reset-document
                                color="neutral"
                                variant="outline"
                                size="sm"
                                icon="i-ph-arrow-u-up-left"
                                :label="t('scanCleanup.settingsBadges.reset')"
                            />
                            <template #content>
                                <div
                                    class="scan-cleanup-reset-confirmation"
                                    :inert="!resetOpen"
                                >
                                    <strong>{{ t('scanCleanup.settings.resetDocument.confirm') }}</strong>
                                    <span>{{ t('scanCleanup.settings.resetDocument.body') }}</span>
                                    <span v-if="changedSettings.length > 0">{{ changedSettingsSummary }}</span>
                                    <div class="scan-cleanup-reset-actions">
                                        <AppButton
                                            type="button"
                                            color="neutral"
                                            variant="ghost"
                                            size="sm"
                                            :label="t('common.cancel')"
                                            @click="resetOpen = false"
                                        />
                                        <AppButton
                                            type="button"
                                            color="primary"
                                            size="sm"
                                            data-reset-document-confirm
                                            :label="t('textReview.reset')"
                                            @click="confirmDocumentReset"
                                        />
                                    </div>
                                </div>
                            </template>
                        </AppPopover>
                    </template>

                    <template v-else>
                        <AppDropdownMenu
                            :items="applyScopeItems"
                            :content="{ side: 'bottom', align: 'end' }"
                        >
                            <AppButton
                                type="button"
                                class="scan-cleanup-footer-action"
                                wrap-label
                                data-copy-page-settings
                                color="neutral"
                                variant="outline"
                                size="sm"
                                :label="t('scanCleanup.settings.applyThisPageTo')"
                                trailing-icon="i-ph-caret-down"
                            />
                        </AppDropdownMenu>
                        <AppTooltip
                            :text="selectionRunDisabledReason"
                            :disabled="selectionRunDisabledReason === ''"
                            usefulness="always"
                        >
                            <AppButton
                                type="button"
                                class="scan-cleanup-footer-action"
                                wrap-label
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
                        <AppButton
                            v-if="hasPageOverrides"
                            type="button"
                            class="scan-cleanup-footer-action"
                            wrap-label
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
                </section>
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
    TScanCleanupOutputModeRecommendationReason,
    TScanCleanupPageAlignment,
    TScanCleanupPageLayoutOverride,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupMatchedSizeDriver, IScanCleanupMatchedSizeReview } from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import {
    SCAN_CLEANUP_ALIGNMENTS,
    SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MAX,
    SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MIN,
    SCAN_CLEANUP_MANUAL_SKEW_MAX_DEGREES,
    SCAN_CLEANUP_MANUAL_SKEW_MIN_DEGREES,
    SCAN_CLEANUP_MARGIN_MAX_MM,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { DEFAULT_SCAN_CLEANUP_PAGE_OVERRIDE, getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { requirePageNumber } from '@contracts/pageNumbers';
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import AppSlider from '@app/components/AppSlider.vue';
import ScanCleanupAutoValueRow from '@app/modules/scan-cleanup/components/settings/ScanCleanupAutoValueRow.vue';
import ScanCleanupPageFindings from '@app/modules/scan-cleanup/components/settings/ScanCleanupPageFindings.vue';
import ScanCleanupSettingLabel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingLabel.vue';
import type { TScanCleanupOverrideControl, TScanCleanupSettingsTab } from '@app/modules/scan-cleanup/composables/useScanCleanupSelection';
import type { TTranslationKey } from '@i18n-app';
import type { IScanCleanupPageFacts } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import { scanCleanupOutputModeLabel } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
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
    compact = false,
    contentBoxes,
    detectedSkewDegrees,
    disabled = false,
    hasDocumentOverrides,
    hasPageOverrides,
    layout,
    layoutItems,
    manualSplit,
    manualSkew,
    margins,
    marginsLinked,
    matchedSizeReview = null,
    outputEstimate,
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
    compact?: boolean;
    outputEstimate?: string;
    contentBoxes: IScanCleanupMixedValue<Partial<Record<TScanCleanupOutputHalf, IScanCleanupNormalizedRect>>>;
    /** The angle detection found for the page on screen, on the Pages tab with one page. */
    detectedSkewDegrees: number | undefined;
    disabled?: boolean;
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
    matchedSizeReview?: IScanCleanupMatchedSizeReview | null;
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
    'inspect-page': [page: number];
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
// Allow long translated select values and option labels to wrap within the
// narrow inspector rail without truncating or colliding with the trailing icon.
const resetOpen = ref(false);
const advancedOpen = ref(false);
const placementOpen = ref(false);
const hoveredAnchorLabel = ref('');
const advancedBadgeId = useId();
const binarizationDescriptionId = useId();
const bwThresholdNoteId = useId();
const placementLabelId = useId();
const placementValueId = useId();
const lossless = computed(() => settings.preserveOriginalQuality === true);
const documentTab = computed(() => tab === 'document');
const isMultiPageTab = computed(() => !documentTab.value && selectedCount >= 2);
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
                : t('searchResults.page', { page: pageNumber }),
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
const currentPlacement = computed(() => alignmentChoices.value.find((item) => item.selected) ?? null);
const selectedAnchorLabel = computed(() => anchorAlignments.value.find((item) => item.selected)?.label ?? '');
const placementAnchorCaption = computed(() => hoveredAnchorLabel.value || selectedAnchorLabel.value);
const placementTriggerLabel = computed(() =>
    placementAlignment.mixed ? t('scanCleanup.settings.mixed') : (currentPlacement.value?.label ?? ''),
);
const PLACEMENT_GRID_COLUMNS = 3;
const placementTrigger = useTemplateRef<HTMLButtonElement>('placementTrigger');
const placementGroup = useTemplateRef<HTMLElement>('placementGroup');
const activePlacementTabValue = computed<TScanCleanupPageAlignment>(() => currentPlacement.value?.value ?? 'ink');

watch(placementOpen, (open) => {
    hoveredAnchorLabel.value = '';
    if (!open) {
        return;
    }
    void nextTick(() => {
        if (!placementOpen.value) {
            return;
        }
        placementGroup.value?.querySelector<HTMLElement>(`[data-placement-option="${activePlacementTabValue.value}"]`)?.focus();
    });
});
watch([() => settings.matchPageSize, () => tab, () => disabled], () => {
    placementOpen.value = false;
    if (disabled) {
        resetOpen.value = false;
    }
});

function placementTabIndex(value: TScanCleanupPageAlignment) {
    return value === activePlacementTabValue.value ? 0 : -1;
}

function closePlacementPopover(restoreFocus = false) {
    placementOpen.value = false;
    if (restoreFocus) {
        void nextTick(() => placementTrigger.value?.focus());
    }
}

function choosePlacement(value: TScanCleanupPageAlignment) {
    if (placementAlignment.mixed || placementAlignment.value !== value) {
        emit('update-placement', value);
    }
    closePlacementPopover(true);
}

function resetPlacementOverride() {
    closePlacementPopover();
    emit('reset-control-override', 'placement');
}

// `SCAN_CLEANUP_ALIGNMENTS` is always `ink` at index 0 followed by the 3x3
// anchor grid in row-major order (indices 1..9).
function resolveNextPlacementValue(currentValue: TScanCleanupPageAlignment, key: string): TScanCleanupPageAlignment | null {
    const count = SCAN_CLEANUP_ALIGNMENTS.length;
    const index = SCAN_CLEANUP_ALIGNMENTS.indexOf(currentValue);
    switch (key) {
        case 'ArrowRight':
            return SCAN_CLEANUP_ALIGNMENTS[(index + 1) % count] ?? null;
        case 'ArrowLeft':
            return SCAN_CLEANUP_ALIGNMENTS[(index - 1 + count) % count] ?? null;
        case 'ArrowDown':
            if (index === 0) {
                return 'top-center';
            }
            return index + PLACEMENT_GRID_COLUMNS < count ? (SCAN_CLEANUP_ALIGNMENTS[index + PLACEMENT_GRID_COLUMNS] ?? null) : 'ink';
        case 'ArrowUp':
            if (index === 0) {
                return 'bottom-center';
            }
            return index > PLACEMENT_GRID_COLUMNS ? (SCAN_CLEANUP_ALIGNMENTS[index - PLACEMENT_GRID_COLUMNS] ?? null) : 'ink';
        case 'Home':
            return SCAN_CLEANUP_ALIGNMENTS[0];
        case 'End':
            return SCAN_CLEANUP_ALIGNMENTS[count - 1] ?? null;
        default:
            return null;
    }
}

function handlePlacementKeydown(event: KeyboardEvent, currentValue: TScanCleanupPageAlignment) {
    const nextValue = resolveNextPlacementValue(currentValue, event.key);
    if (nextValue === null) {
        return;
    }
    event.preventDefault();
    if (placementAlignment.mixed || placementAlignment.value !== nextValue) {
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
const binarizationDescription = computed(() => t(`scanCleanup.advanced.binarization.description.${binarizationModelValue.value}`));
const despeckleLevelModelValue = computed(() => settings.despeckleLevel ?? ((settings.despeckle ?? true) ? 'normal' : 'off'));
const normalizeIlluminationModelValue = computed(() => settings.normalizeIllumination ?? true);
const autoDewarpModelValue = computed(() => settings.autoDewarp ?? false);
const autoDewarpDepthModelValue = computed(() => settings.autoDewarpDepth ?? null);
const outputDescription = computed(() =>
    lossless.value ? t('scanCleanup.output.losslessDisabledOptions') : t(`scanCleanup.output.description.${settings.outputMode}`),
);
const MODE_REASON_KEYS = {
    blank: 'scanCleanup.pages.diagnostics.modeReason.blank',
    'color-chroma': 'scanCleanup.pages.diagnostics.modeReason.color-chroma',
    'text-with-pictures': 'scanCleanup.pages.diagnostics.modeReason.text-with-pictures',
    'continuous-tone': 'scanCleanup.pages.diagnostics.modeReason.continuous-tone',
    'bimodal-text': 'scanCleanup.pages.diagnostics.modeReason.bimodal-text',
    'uncertain-tonal': 'scanCleanup.pages.diagnostics.modeReason.uncertain-tonal',
} as const satisfies Record<TScanCleanupOutputModeRecommendationReason, TTranslationKey>;
const pageAutoOutputNote = computed(() => {
    if (
        documentTab.value ||
        isMultiPageTab.value ||
        lossless.value ||
        outputModeOverride.mixed ||
        outputModeOverride.value !== undefined ||
        settings.outputMode !== 'auto'
    ) {
        return '';
    }
    const recommended = pageFacts?.recommendedOutputMode ?? pageFacts?.diagnostics?.recommendedOutputMode;
    if (recommended === undefined) {
        return '';
    }
    const modeLabel = scanCleanupOutputModeLabel(t, recommended);
    const reason = pageFacts?.recommendedOutputModeReason ?? pageFacts?.diagnostics?.recommendedOutputModeReason;
    return reason === undefined ? modeLabel : `${modeLabel} · ${t(MODE_REASON_KEYS[reason])}`;
});
const POINTS_PER_MM = 72 / 25.4;
const MATCHED_SIZE_TYPICAL_DELTA_RATIO = 1.04;
function pointsToRoundedMm(points: number) {
    return Math.round(points / POINTS_PER_MM);
}
function formatMatchedSizeDriverPage(driver: IScanCleanupMatchedSizeDriver) {
    if (driver.half === 'left' || driver.half === 'right') {
        return t('scanCleanup.pageSize.driverPageHalf', {
            page: driver.pageNumber,
            half: t(driver.half === 'left' ? 'scanCleanup.pageSize.halfLeft' : 'scanCleanup.pageSize.halfRight'),
        });
    }
    return t('annotations.onPage', { page: driver.pageNumber });
}
const matchedSizeSummary = computed(() => {
    const review = matchedSizeReview;
    if (!review) {
        return null;
    }
    const widthMm = pointsToRoundedMm(review.targetWidthPoints);
    const heightMm = pointsToRoundedMm(review.targetHeightPoints);
    const refWidthPoints = review.referenceWidthPoints;
    const refHeightPoints = review.referenceHeightPoints;
    const refWidthMm = refWidthPoints === undefined ? undefined : pointsToRoundedMm(refWidthPoints);
    const refHeightMm = refHeightPoints === undefined ? undefined : pointsToRoundedMm(refHeightPoints);
    const showTypical =
        refWidthPoints !== undefined &&
        refHeightPoints !== undefined &&
        refWidthMm !== undefined &&
        refHeightMm !== undefined &&
        (review.targetWidthPoints >= refWidthPoints * MATCHED_SIZE_TYPICAL_DELTA_RATIO ||
            review.targetHeightPoints >= refHeightPoints * MATCHED_SIZE_TYPICAL_DELTA_RATIO) &&
        (widthMm !== refWidthMm || heightMm !== refHeightMm);
    const dimensionsText = showTypical
        ? t('scanCleanup.pageSize.dimensionsWithTypical', {
              width: widthMm,
              height: heightMm,
              refWidth: refWidthMm,
              refHeight: refHeightMm,
          })
        : t('scanCleanup.pageSize.dimensions', {
              width: widthMm,
              height: heightMm,
          });
    const widthDriver = review.widthDriver;
    const heightDriver = review.heightDriver;
    const drivers: Array<{ key: 'both' | 'width' | 'height'; prefix: string; pageNumber: number; pageLabel: string }> = [];
    if (widthDriver && heightDriver && widthDriver.pageNumber === heightDriver.pageNumber && widthDriver.half === heightDriver.half) {
        drivers.push({
            key: 'both',
            prefix: t('scanCleanup.pageSize.driverSame'),
            pageNumber: widthDriver.pageNumber,
            pageLabel: formatMatchedSizeDriverPage(widthDriver),
        });
    } else {
        if (widthDriver) {
            drivers.push({
                key: 'width',
                prefix: t('scanCleanup.pageSize.driverWidest'),
                pageNumber: widthDriver.pageNumber,
                pageLabel: formatMatchedSizeDriverPage(widthDriver),
            });
        }
        if (heightDriver) {
            drivers.push({
                key: 'height',
                prefix: t('scanCleanup.pageSize.driverTallest'),
                pageNumber: heightDriver.pageNumber,
                pageLabel: formatMatchedSizeDriverPage(heightDriver),
            });
        }
    }
    return {
        dimensionsText,
        drivers,
    };
});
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
.scan-cleanup-footer-action {
    --app-button-label-align: center;
}

.scan-inspector-select {
    width: 100%;
}

:global(.scan-inspector-select-content .app-select-content__item-label) {
    text-align: start;
    white-space: normal;
    text-overflow: clip;
    overflow-wrap: break-word;
}

/* The panel root owns the container query width outside the scroll region's
   balanced gutters, so short rows stay two-column at the 320px default rail
   and 480px max rail, and stack cleanly below 19rem (304px) at 240px. */
.scan-cleanup-settings-content {
    display: flex;
    height: 100%;
    min-width: 0;
    min-height: 0;
    flex-direction: column;
    container-type: inline-size;
}

/* The tabs sit in a bar as tall as the preview header beside it, so both
   headers share one baseline and one hairline. */
.scan-cleanup-settings-header {
    display: flex;
    box-sizing: border-box;
    height: var(--app-scan-header-height);
    min-height: var(--app-scan-header-height);
    flex: 0 0 var(--app-scan-header-height);
    align-items: stretch;
    border-block-end: var(--app-hairline-height) solid var(--app-sidebar-border);
    padding-inline: var(--app-space-12xl);
}

.scan-cleanup-settings-tabs {
    width: 100%;
}

.scan-cleanup-settings-scroll {
    min-height: 0;
    flex: 1;
    overflow: hidden auto;
    overscroll-behavior: contain;
}

/* One column that never grows past the rail: long options wrap inside their
   select instead of widening the panel. */
.scan-cleanup-settings-body {
    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    align-content: start;
    padding-block: 0 var(--app-space-16xl);
    padding-inline: var(--app-space-12xl);

    /* The phone page already insets its body by the page margin. */
}

html[data-shell-layout='compact'] .scan-cleanup-settings-body {
    padding-inline: 0;
}

.scan-cleanup-primary-field {
    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-9xl);
}

.scan-cleanup-field-stack,
.scan-cleanup-check-field,
.scan-cleanup-bw-threshold {
    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
}

.scan-cleanup-margins-control {
    --scan-cleanup-stepper-inset: calc(var(--app-control-height-xs) + var(--app-space-sm));

    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
}

html[data-shell-layout='compact'] .scan-cleanup-margins-control {
    --scan-cleanup-stepper-inset: calc(var(--app-compact-touch-target) + var(--app-space-sm));
}

/* Short two-column rows (Rotation, linked Margins): reserve room for localized
   labels plus Page-tab override/reset affordances while keeping 4-option
   Rotation and linked Margins on one line at 320px (258px usable) and 480px. */
.scan-cleanup-row {
    grid-template-columns: minmax(0, min(39%, var(--app-crop-dialog-input-width))) minmax(0, 1fr);
    gap: var(--app-space-3xl);
}

@container (inline-size < 19rem) {
    .scan-cleanup-row {
        grid-template-columns: minmax(0, 1fr);
        gap: var(--app-space-md);
    }
}

.scan-cleanup-row.is-stacked {
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-md);
}

/* Unlinked margins keep the link toggle at the end of the label row at every
   width (including 240px and multi-page), never dropping onto an empty row. */
.scan-cleanup-margins-row.is-unlinked {
    grid-template-columns: minmax(0, 1fr) auto;
    gap: var(--app-space-sm);
}

/* Minimal horizontal padding fits 0°/90°/180°/270° on one line without
   clipping or wrapping 270° inside the 258px default usable rail width. */
.scan-cleanup-rotation-control :deep(.app-segmented-option) {
    padding-inline: var(--app-space-3xs);
    white-space: nowrap;
    overflow-wrap: normal;
}

/* Selects, steppers and checkbox labels share the inspector's text size. */
.scan-cleanup-settings-scroll {
    --app-select-font-size: var(--app-text-size-body-sm);
    --app-input-font-size: var(--app-text-size-body-sm);
    --app-input-number-font-size: var(--app-text-size-body-sm);
}

/* A checkbox is optically centred on its label's first line, so a label
   that wraps hangs under its own text rather than under the box. */
.scan-cleanup-check {
    --app-checkbox-container-height: var(--app-line-height-control);
    --app-checkbox-wrapper-margin-start: var(--app-space-3xl);
    --app-checkbox-label-size: var(--app-text-size-body-sm);
    --app-checkbox-label-weight: var(--app-font-weight-medium);
    --app-checkbox-label-line-height: var(--app-line-height-control);
    --app-checkbox-description-margin-top: var(--app-space-2xs);
    --app-checkbox-description-size: var(--app-text-size-kicker);
    --app-checkbox-description-line-height: var(--app-line-height-body);
}

html[data-shell-layout='compact'] .scan-cleanup-check {
    position: relative;
    align-items: center;

    --app-checkbox-label-display: flex;
    --app-checkbox-label-min-width: var(--app-compact-touch-target);
    --app-checkbox-label-min-height: var(--app-compact-touch-target);
    --app-checkbox-label-line-height: var(--app-line-height-text);

    /* Extend the checkbox hit area into the empty leading part of the row. */
    & :deep([role='checkbox']::before) {
        position: absolute;
        inset-block: 0;
        inset-inline-start: 0;
        inline-size: var(--app-compact-touch-target);
        content: '';
    }
}

/* A note under a checkbox starts where the label's text starts. */
.scan-cleanup-check-field > .scan-cleanup-inline-note {
    padding-inline-start: calc(var(--app-icon-size-md) + var(--app-space-3xl));
}

/* The image-only notice: quiet inline note with icon, sentence and Details link. */
.scan-cleanup-footnote {
    display: flex;
    min-width: 0;
    align-items: flex-start;
    gap: var(--app-space-sm);
}

html[data-shell-layout='compact'] .scan-cleanup-footnote {
    align-items: baseline;
}

.scan-cleanup-footnote-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    margin-block-start: var(--app-space-2xs);
    color: var(--app-text-dimmed);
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

html[data-shell-layout='compact'] .scan-cleanup-details-trigger {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    align-content: center;
}

.scan-cleanup-inline-details .scan-cleanup-details-trigger {
    color: var(--app-primary);
    cursor: pointer;
}

.scan-cleanup-inline-details[open] {
    flex-basis: 100%;
}

.scan-cleanup-details-copy {
    display: grid;
    gap: var(--app-space-sm);
    line-height: var(--app-line-height-text);
    overflow-wrap: anywhere;
}

html[data-shell-layout='compact'] .scan-cleanup-settings-body {
    & :deep([role='combobox']) {
        min-block-size: var(--app-compact-touch-target);
    }
}

.scan-cleanup-details-trigger:focus-visible {
    border-radius: var(--app-radius-xs);
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-3xs);
}

.scan-cleanup-details-popover {
    display: grid;
    inline-size: min(var(--app-scan-details-width), var(--reka-popover-content-available-width, var(--app-overlay-viewport-width)));
    grid-template-columns: minmax(0, 1fr);
    overflow-wrap: anywhere;
    gap: var(--app-space-9xl);
    padding: var(--app-space-12xl);
    color: var(--app-text-muted);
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
    color: var(--app-text-toned);
    font-size: var(--app-text-size-secondary);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.scan-cleanup-value-readout {
    flex: none;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-secondary);
    font-variant-numeric: tabular-nums;
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
    text-align: end;
    white-space: nowrap;
}

.scan-cleanup-value-readout.is-changed {
    color: var(--app-text-highlighted);
}

/* The scale under the slider: its ends, and a tick under the default. */
.scan-cleanup-bw-threshold-scale {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
    align-items: start;
    color: var(--app-text-dimmed);
    font-size: var(--app-text-size-caption);
    line-height: var(--app-line-height-snug);
}

.scan-cleanup-bw-threshold-scale > :last-child {
    text-align: end;
}

.scan-cleanup-bw-threshold-zero {
    width: var(--app-hairline-height);
    height: var(--app-space-lg);
    background: var(--app-border);
}

/* Compact linked margins stepper paired with its link toggle; anchoring to the
   row's end keeps the Link button in one horizontal place when toggling. */
.scan-cleanup-margins-value {
    display: flex;
    width: 100%;
    min-width: 0;
    max-width: calc(var(--app-control-height-sm) * 6);
    justify-self: end;
    align-items: center;
    justify-content: flex-end;
    gap: var(--app-space-sm);
}

.scan-cleanup-margins-value.is-unlinked {
    width: auto;
    max-width: none;
}

.scan-cleanup-row.is-stacked > .scan-cleanup-margins-value:not(.is-unlinked) {
    max-width: none;
    justify-self: stretch;
}

@container (inline-size < 19rem) {
    .scan-cleanup-margins-value:not(.is-unlinked) {
        max-width: none;
        justify-self: stretch;
    }
}

/* The stepper's unit follows its number. Compact step buttons leave room for
   number + unit between - and + at the 320px rail, and reserving the unit's
   width at its end keeps the number and unit centred between the steps. */
.scan-cleanup-unit-field {
    --scan-cleanup-unit-space: calc(2.5ch + var(--app-space-sm));

    position: relative;
    display: grid;
    min-width: 0;
    flex: 1 1 auto;
    font-size: var(--app-text-size-body-sm);
}

.scan-cleanup-unit-field {
    --app-input-number-padding-inline: var(--scan-cleanup-stepper-inset)
        calc(var(--scan-cleanup-stepper-inset) + var(--scan-cleanup-unit-space));
}

.scan-cleanup-unit-suffix {
    position: absolute;
    inset-block: 0;
    inset-inline-start: calc(50% - var(--scan-cleanup-unit-space) / 2 + var(--scan-cleanup-value-chars, 1) * 0.5ch + var(--app-space-sm));
    display: flex;
    align-items: center;
    color: var(--app-text-dimmed);
    white-space: nowrap;
    pointer-events: none;
}

/* The link uses the same selected state as the reading tools. */
.scan-cleanup-margins-link {
    flex: none;
    justify-content: center;
}

.scan-cleanup-margins-link.is-linked {
    background: var(--app-control-active-bg);
    color: var(--app-primary);
}

.scan-cleanup-margins-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--app-space-3xl) var(--app-space-5xl);

    --app-form-field-label-color: var(--app-text-muted);
    --app-form-field-label-size: var(--app-text-size-kicker);
    --app-form-field-label-weight: var(--app-font-weight-medium);
    --app-input-number-padding-inline: var(--scan-cleanup-stepper-inset);
}

.scan-cleanup-matched-size-summary {
    display: grid;
    gap: var(--app-space-xs);
    font-variant-numeric: tabular-nums;
}

.scan-cleanup-matched-size-drivers {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--app-space-xs) var(--app-space-sm);
}

.scan-cleanup-matched-size-driver {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--app-space-xs);
}

.scan-cleanup-matched-size-link {
    border: 0;
    background: transparent;
    padding: 0;
    color: var(--app-primary);
    cursor: pointer;
    font: inherit;
    font-weight: var(--app-font-weight-semibold);
    text-align: start;
}

.scan-cleanup-matched-size-link:hover:not(:disabled) {
    text-decoration: underline;
}

.scan-cleanup-matched-size-link:focus-visible {
    border-radius: var(--app-radius-xs);
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-3xs);
}

.scan-cleanup-matched-size-link:disabled {
    cursor: default;
    color: var(--app-text-dimmed);
}

/* Content placement trigger: compact field reading out the active placement
   and opening the Ink + 3x3 anchor chooser on demand. */
.scan-cleanup-placement-trigger {
    display: flex;
    box-sizing: border-box;
    width: 100%;
    min-width: 0;
    min-height: var(--app-control-height-sm);
    align-items: center;
    gap: var(--app-space-sm);
    border: var(--app-hairline-height) solid var(--app-border);
    border-radius: var(--app-radius-md);
    background: var(--app-bg);
    padding-block: var(--app-space-sm);
    padding-inline: var(--app-space-5xl);
    color: var(--app-text);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
    text-align: start;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast);
}

.scan-cleanup-placement-trigger:hover:not(:disabled) {
    border-color: var(--app-choice-selected-border);
    background: var(--app-toolbar-control-hover-bg);
}

.scan-cleanup-placement-trigger:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.scan-cleanup-placement-trigger.is-mixed {
    color: var(--app-text-muted);
}

.scan-cleanup-placement-trigger-icon,
.scan-cleanup-placement-trigger-caret {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    color: var(--app-text-dimmed);
}

.scan-cleanup-placement-trigger-label {
    min-width: 0;
    flex: 1 1 auto;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.scan-cleanup-placement-trigger-caret {
    transition: transform var(--app-transition-standard);
}

.scan-cleanup-placement-trigger-caret.is-open {
    transform: rotate(180deg);
}

/* On-demand placement popover: pinned to one width within the viewport so
   changing captions never resize the popover or shift the 3x3 anchor grid. */
.scan-cleanup-placement-popover {
    display: grid;
    box-sizing: border-box;
    inline-size: min(
        var(--app-context-menu-preferred-width),
        var(--reka-popover-content-available-width, var(--app-overlay-viewport-width))
    );
    grid-template-columns: minmax(0, 1fr);
    gap: var(--app-space-3xl);
    padding: var(--app-space-5xl);
}

.scan-cleanup-placement-ink {
    position: relative;
    display: flex;
    box-sizing: border-box;
    width: 100%;
    min-width: 0;
    min-height: var(--app-control-height-sm);
    align-items: center;
    gap: var(--app-space-3xl);
    border: 0;
    border-radius: var(--app-radius-xs);
    background: transparent;
    padding-block: var(--app-space-sm);
    padding-inline: var(--app-space-3xl);
    color: var(--app-text);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
    text-align: start;
    transition:
        background-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.scan-cleanup-placement-ink-label {
    min-width: 0;
    flex: 1;
    overflow-wrap: break-word;
}

.scan-cleanup-placement-ink-icon,
.scan-cleanup-placement-ink-check {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
    flex: none;
}

.scan-cleanup-placement-ink-icon {
    color: var(--app-text-toned);
}

.scan-cleanup-placement-ink:hover:not(:disabled, .is-selected) {
    background: var(--app-toolbar-control-hover-bg);
}

.scan-cleanup-placement-ink.is-selected {
    background: var(--app-choice-selected-bg);
    color: var(--app-text-highlighted);
}

.scan-cleanup-placement-ink.is-selected .scan-cleanup-placement-ink-icon,
.scan-cleanup-placement-ink-check {
    color: var(--app-primary);
}

.scan-cleanup-placement-anchors {
    display: grid;
    min-width: 0;
    grid-template-columns: minmax(0, 1fr);
    justify-items: center;
    gap: var(--app-space-sm);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
    padding-block-start: var(--app-space-3xl);
}

/* One continuous 3x3 grid: cells sit flush against shared hairlines and the
   outer radius, with no interior gaps, padding, or nested frames. */
.scan-cleanup-placement-page {
    display: grid;
    box-sizing: border-box;
    grid-template-columns: repeat(3, var(--app-control-height-sm));
    grid-auto-rows: var(--app-control-height-sm);
    overflow: hidden;
    border: var(--app-hairline-height) solid var(--app-field-border);
    border-radius: var(--app-control-radius);
    background: var(--app-bg);
}

.scan-cleanup-placement-anchor {
    position: relative;
    display: grid;
    place-items: center;
    margin: 0;
    border: 0;
    border-radius: 0;
    background: transparent;
    padding: 0;
    color: var(--app-text-toned);
    cursor: pointer;
    font-size: var(--app-icon-size-sm);
    transition:
        background-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.scan-cleanup-placement-anchor:not(:nth-child(3n + 1)) {
    border-inline-start: var(--app-hairline-height) solid var(--app-field-border);
}

.scan-cleanup-placement-anchor:nth-child(n + 4) {
    border-block-start: var(--app-hairline-height) solid var(--app-field-border);
}

.scan-cleanup-placement-anchor:first-child {
    border-start-start-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
}

.scan-cleanup-placement-anchor:nth-child(3) {
    border-start-end-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
}

.scan-cleanup-placement-anchor:nth-child(7) {
    border-end-start-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
}

.scan-cleanup-placement-anchor:last-child {
    border-end-end-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
}

.scan-cleanup-placement-anchor:hover:not(:disabled, .is-selected) {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--app-text);
}

.scan-cleanup-placement-anchor.is-selected {
    background: var(--app-choice-selected-bg);
    color: var(--app-primary);
}

.scan-cleanup-placement-ink:focus-visible,
.scan-cleanup-placement-anchor:focus-visible {
    z-index: var(--app-z-local-raised);
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: calc(-1 * var(--app-drop-indicator-height));
}

@media (forced-colors: active) {
    .scan-cleanup-placement-ink.is-selected {
        text-decoration: underline;
        text-decoration-thickness: var(--app-drop-indicator-height);
        text-underline-offset: var(--app-space-xs);
    }

    .scan-cleanup-placement-anchor.is-selected:not(:focus-visible) {
        outline: var(--app-drop-indicator-height) solid Highlight;
        outline-offset: calc(-1 * var(--app-drop-indicator-height));
    }
}

/* Reserve two wrapped lines so swapping between the idle hint and any hovered
   or focused anchor label never shifts the 3x3 grid, including when the
   popover flips above the trigger, while longer captions still expand. */
.scan-cleanup-placement-caption {
    inline-size: 100%;
    min-width: 0;
    min-block-size: 2lh;
    color: var(--app-text-toned);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-body);
    text-align: center;
    overflow-wrap: break-word;
}

.scan-cleanup-placement-caption.is-hint {
    color: var(--app-text-dimmed);
}

/* One track as wide as the rail: a long translated label wraps inside it
   instead of widening the track and pushing the Advanced row past the rail. */
.scan-cleanup-settings-footer {
    gap: var(--app-space-3xl);
    padding-block-end: 0;
}

.scan-cleanup-footer-action {
    width: 100%;
    justify-content: center;
}

.scan-cleanup-reset-confirmation {
    display: grid;
    max-width: var(--app-scan-reset-confirmation-width);
    gap: var(--app-space-5xl);
    padding: var(--app-space-9xl);
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
}

.scan-cleanup-reset-confirmation > span {
    color: var(--app-text-muted);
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

/* The disclosure reuses `.app-disclosure` for color, focus, and typography,
   adding a full-width two-column layout so a badge wraps under the title
   before pushing the trailing chevron out of a narrow rail. */
.scan-cleanup-advanced-toggle {
    display: grid;
    inline-size: 100%;
    min-block-size: var(--app-control-height-sm);
    grid-template-columns: minmax(0, 1fr) auto;
    gap: var(--app-space-3xl);
    padding: 0;
    cursor: pointer;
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
    background: var(--app-bg-elevated);
    padding-inline: var(--app-space-3xl);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-caption);
    font-variant-numeric: tabular-nums;
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-scan-settings-affordance-height);
    overflow-wrap: anywhere;
    text-transform: none;
}

.scan-cleanup-advanced-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    color: var(--app-text-dimmed);
    transition: transform var(--app-transition-standard);
}

.scan-cleanup-advanced-icon.is-open {
    transform: rotate(90deg);
}

@media (prefers-reduced-motion: reduce) {
    .scan-cleanup-placement-trigger,
    .scan-cleanup-placement-trigger-caret,
    .scan-cleanup-placement-ink,
    .scan-cleanup-placement-anchor,
    .scan-cleanup-advanced-icon {
        transition: none;
    }
}

html[data-shell-layout='compact'] .scan-cleanup-settings-scroll {
    --scan-cleanup-stepper-inset: calc(var(--app-compact-touch-target) + var(--app-space-sm));
    --app-button-label-line-height: var(--app-line-height-text);
    --app-input-min-width: var(--app-compact-touch-target);
    --app-input-min-height: var(--app-compact-touch-target);
    --app-input-number-min-width: var(--app-compact-touch-target);
    --app-input-number-min-height: var(--app-compact-touch-target);
    --app-input-number-button-size: var(--app-compact-touch-target);
}

html[data-shell-layout='compact'] .scan-cleanup-settings-scroll :deep(button:not([role='checkbox'])) {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}

html[data-shell-layout='compact'] .scan-cleanup-settings-scroll :deep(.app-segmented) {
    align-items: stretch;
}

html[data-shell-layout='compact'] .scan-cleanup-settings-scroll :deep(.app-segmented-option) {
    height: auto;
    white-space: normal;
    line-height: var(--app-line-height-text);
}

html[data-shell-layout='compact'] .scan-cleanup-margins-grid {
    grid-template-columns: minmax(0, 1fr);
}

html[data-shell-layout='compact'] .scan-cleanup-margins-value:not(.is-unlinked) {
    max-width: none;
    justify-self: stretch;
}

html[data-shell-layout='compact'] .scan-cleanup-placement-page {
    grid-template-columns: repeat(3, var(--app-compact-touch-target));
    grid-auto-rows: var(--app-compact-touch-target);
}

html[data-shell-layout='compact'] .scan-cleanup-placement-ink,
html[data-shell-layout='compact'] .scan-cleanup-placement-anchor {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}
</style>
