<template>
    <div
        class="annotation-style-editor"
        :class="{ 'is-idle': !hasStyleControls && selectedAnnotations.length === 0 }"
    >
        <p
            v-if="readOnlySelection"
            class="style-editor-hint"
            data-annotation-read-only-notice
        >
            {{ t('annotations.readOnlyBorderStyle') }}
        </p>
        <template v-else-if="selectedAnnotations.length > 0">
            <div
                v-if="selectionHasColor"
                class="swatch-row"
            >
                <button
                    v-for="swatch in colorSwatches"
                    :key="swatch"
                    type="button"
                    class="swatch"
                    :class="{ 'is-active': isSameColor(swatch, selectionColor) }"
                    :style="{ backgroundColor: swatch }"
                    :aria-label="swatch"
                    :aria-pressed="isSameColor(swatch, selectionColor)"
                    @click="emit('update-properties', { color: swatch })"
                />
                <button
                    v-if="selectionCustomColor"
                    type="button"
                    class="swatch is-active"
                    data-swatch-custom
                    :style="{ backgroundColor: selectionCustomColor }"
                    :aria-label="selectionCustomColor"
                    aria-pressed="true"
                    @click="emit('update-properties', { color: selectionCustomColor })"
                />
                <span
                    v-else
                    class="swatch-slot"
                    data-swatch-custom-slot
                    aria-hidden="true"
                />
            </div>
            <label
                v-if="selectedWidthControl"
                class="style-row style-row-inline"
            >
                <span class="style-label">{{ selectedWidthControl.label }}</span>
                <input
                    type="number"
                    class="annotation-property-number"
                    :aria-label="selectedWidthControl.label"
                    :min="selectedWidthControl.min"
                    :max="selectedWidthControl.max"
                    step="0.5"
                    :value="selectionWidthDisplay"
                    :placeholder="t('annotations.mixedValues')"
                    @change="updateSelectedWidth($event)"
                />
            </label>
            <p
                v-if="selectedWidthControl?.hint"
                class="style-hint"
            >
                {{ selectedWidthControl.hint }}
            </p>
            <label
                v-if="selectionHasOpacity"
                class="style-row style-row-inline"
            >
                <span class="style-label">{{ t('annotations.opacity') }}</span>
                <input
                    type="number"
                    class="annotation-property-number"
                    :aria-label="t('annotations.opacity')"
                    min="0"
                    max="100"
                    step="5"
                    :value="selectionOpacity"
                    :placeholder="t('annotations.mixedValues')"
                    @change="updateSelectedNumber('opacity', $event, 0, 100, 100)"
                />
            </label>
            <div
                v-if="selectionHasFill"
                class="style-row style-row-inline"
            >
                <span class="style-label">{{ t('annotations.fillColor') }}</span>
                <PdfAnnotationFillControl
                    :color="selectionFill"
                    :mixed="selectionHasMixedFill"
                    update-on="change"
                    @select-color="emit('update-properties', { fill: $event })"
                    @clear="emit('update-properties', { fill: null })"
                />
            </div>
            <div
                v-if="selectionHasRotation && canRotate"
                class="style-row style-row-inline"
            >
                <span class="style-label">{{ t('annotations.rotation') }}</span>
                <div class="style-rotation-control">
                    <AppTooltip :text="t('annotations.rotateCounterclockwise', { degrees: 90 })">
                        <AppButton
                            type="button"
                            class="style-step-button"
                            icon="i-ph-arrow-counter-clockwise"
                            variant="ghost"
                            color="neutral"
                            size="sm"
                            square
                            data-annotation-rotate="ccw"
                            :aria-label="t('annotations.rotateCounterclockwise', { degrees: 90 })"
                            :disabled="!canRotate?.(-90)"
                            @click="emit('update-properties', { rotationDelta: -90 })"
                        />
                    </AppTooltip>
                    <output
                        class="style-rotation-value"
                        data-annotation-rotation-value
                        :aria-label="t('annotations.rotation')"
                        aria-live="polite"
                    >
                        {{ selectionRotationDisplay }}
                    </output>
                    <AppTooltip :text="t('annotations.rotateClockwise', { degrees: 90 })">
                        <AppButton
                            type="button"
                            class="style-step-button"
                            icon="i-ph-arrow-clockwise"
                            variant="ghost"
                            color="neutral"
                            size="sm"
                            square
                            data-annotation-rotate="cw"
                            :aria-label="t('annotations.rotateClockwise', { degrees: 90 })"
                            :disabled="!canRotate?.(90)"
                            @click="emit('update-properties', { rotationDelta: 90 })"
                        />
                    </AppTooltip>
                </div>
            </div>
        </template>
        <template v-else-if="hasStyleControls">
            <div class="swatch-row">
                <AppTooltip
                    v-for="swatch in colorSwatches"
                    :key="swatch"
                    :text="swatch"
                    :delay-duration="600"
                >
                    <button
                        type="button"
                        class="swatch"
                        :class="{ 'is-active': isSameColor(swatch, activeColorSwatch) }"
                        :style="{ backgroundColor: swatch }"
                        :aria-label="swatch"
                        :aria-pressed="isSameColor(swatch, activeColorSwatch)"
                        @click="handleColorInput(swatch)"
                    />
                </AppTooltip>
                <AppTooltip
                    v-if="customColorSwatch"
                    :text="customColorSwatch"
                    :delay-duration="600"
                >
                    <button
                        type="button"
                        class="swatch is-active"
                        data-swatch-custom
                        :style="{ backgroundColor: customColorSwatch }"
                        :aria-label="customColorSwatch"
                        aria-pressed="true"
                        @click="handleColorInput(customColorSwatch)"
                    />
                </AppTooltip>
                <span
                    v-else
                    class="swatch-slot"
                    data-swatch-custom-slot
                    aria-hidden="true"
                />
            </div>

            <div
                v-for="slider in defaultSliderControls"
                :key="slider.id"
                class="style-row style-row-slider"
            >
                <div class="style-label style-row-header">
                    <span>{{ slider.label }}</span>
                    <span
                        class="style-value"
                        :data-annotation-width-value="slider.id === 'width' ? '' : undefined"
                        :data-annotation-opacity-value="slider.id === 'opacity' ? '' : undefined"
                    >
                        {{ slider.valueDisplay }}
                    </span>
                </div>
                <div class="style-slider-control">
                    <AppButton
                        type="button"
                        class="style-step-button"
                        icon="i-ph-minus"
                        variant="ghost"
                        color="neutral"
                        size="sm"
                        square
                        :aria-label="slider.decreaseLabel"
                        :disabled="slider.decreaseDisabled"
                        @click="slider.onDecrease()"
                    />
                    <AppSlider
                        class="style-range"
                        :aria-label="slider.sliderAriaLabel"
                        :min="slider.min"
                        :max="slider.max"
                        :step="slider.step"
                        :model-value="slider.value"
                        @update:model-value="slider.onInput($event)"
                    />
                    <AppButton
                        type="button"
                        class="style-step-button"
                        icon="i-ph-plus"
                        variant="ghost"
                        color="neutral"
                        size="sm"
                        square
                        :aria-label="slider.increaseLabel"
                        :disabled="slider.increaseDisabled"
                        @click="slider.onIncrease()"
                    />
                </div>
            </div>
            <div
                v-if="showShapeFillControl"
                class="style-row style-row-inline"
            >
                <span class="style-label">{{ t('annotations.fillColor') }}</span>
                <PdfAnnotationFillControl
                    :color="defaultFillColor"
                    update-on="input"
                    @select-color="updateSetting('shapeFillColor', $event)"
                    @clear="updateSetting('shapeFillColor', 'transparent')"
                />
            </div>
            <div
                v-if="tool === 'draw'"
                class="draw-style-row"
            >
                <span class="style-label">{{ t('annotations.penType') }}</span>
                <div class="app-segmented draw-style-list">
                    <button
                        v-for="preset in drawStylePresets"
                        :key="preset.id"
                        type="button"
                        class="app-segmented-option draw-style-button"
                        :class="{ 'is-active': activeDrawStyle === preset.id }"
                        :aria-pressed="activeDrawStyle === preset.id"
                        @click="applyDrawStyle(preset.id)"
                    >
                        {{ preset.label }}
                    </button>
                </div>
            </div>
        </template>

        <div
            v-else
            class="annotation-style-editor-idle"
            role="status"
            aria-live="polite"
        >
            <AppIcon
                name="i-ph-sliders-horizontal"
                class="annotation-style-editor-idle-icon"
            />
            <span class="annotation-style-editor-idle-label">{{ idleDescription }}</span>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { IAnnotationSettings, IAnnotationPropertyUpdate, TAnnotationTool } from '@app/types/annotations';
import { ANNOTATION_COLOR_SWATCHES } from '@app/constants/pdfColors';
import { ANNOTATION_PROPERTY_RANGES } from '@app/constants/annotationDefaults';
import { isAuthoringAnnotationTool, isShapeTool } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
import { isReadOnlyAnnotation, type AnnotationEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import PdfAnnotationFillControl from '@app/modules/pdf-viewer/components/PdfAnnotationFillControl.vue';

type TDrawStyle = 'pen' | 'pencil' | 'marker';

interface IWidthControl {
    key: 'inkThickness' | 'shapeStrokeWidth' | 'textSize';
    min: number;
    max: number;
    step: number;
    label: string;
}

interface IDefaultSliderControl {
    id: 'width' | 'opacity';
    label: string;
    sliderAriaLabel: string;
    valueDisplay: string;
    min: number;
    max: number;
    step: number;
    value: number;
    decreaseLabel: string;
    increaseLabel: string;
    decreaseDisabled: boolean;
    increaseDisabled: boolean;
    onInput: (value: number) => void;
    onDecrease: () => void;
    onIncrease: () => void;
}

const DEFAULT_OPACITY_RANGE = {
    min: 0,
    max: 100,
    step: 1,
} as const;

interface IDrawStylePreset {
    id: TDrawStyle;
    label: string;
    thickness: number;
    opacity: number;
}

interface IProps {
    tool: TAnnotationTool;
    settings: IAnnotationSettings;
    selectedAnnotations?: readonly AnnotationEntity[];
    canRotate?: ((delta: -90 | 90) => boolean) | undefined;
    hasAnnotations?: boolean;
}

const { t } = useTypedI18n();

const { settings, tool, selectedAnnotations = [], canRotate = undefined, hasAnnotations = false } = defineProps<IProps>();

const emit = defineEmits<{
    'color-selected': [];
    'update-properties': [updates: IAnnotationPropertyUpdate];
    'update-setting': [
        payload: {
            key: keyof IAnnotationSettings;
            value: IAnnotationSettings[keyof IAnnotationSettings];
        },
    ];
}>();

function inputValue(event: Event) {
    return (event.target as HTMLInputElement).value;
}

function commonSelectionValue<T>(read: (entity: AnnotationEntity) => T): T | null {
    const values = selectedAnnotations.map(read);
    return values.length > 0 && values.every((value) => value === values[0]) ? values[0]! : null;
}
// A selection with a read-only label explains it, and offers no edit that would skip it.
const readOnlySelection = computed(() => selectedAnnotations.some(isReadOnlyAnnotation));
const selectionHasColor = computed(() => selectedAnnotations.every((entity) => entity.kind !== 'placed-image'));
const selectionColor = computed(() =>
    commonSelectionValue((entity) => (entity.kind === 'shape' ? entity.strokeColor : entity.kind === 'placed-image' ? null : entity.color)),
);
// A color outside the presets takes the reserved cell after them, so choosing
// a preset never moves the preset grid.
function customColorFor(color: string | null | undefined) {
    return color && !colorSwatches.some((swatch) => isSameColor(swatch, color)) ? color : null;
}
const selectionCustomColor = computed(() => customColorFor(selectionColor.value));
interface ISelectedWidthControl {
    property: 'fontSize' | 'strokeWidth';
    label: string;
    min: number;
    max: number;
    hint: string | null;
}

const selectedWidthControl = computed<ISelectedWidthControl | null>(() => {
    if (selectedAnnotations.length === 0) {
        return null;
    }
    if (selectedAnnotations.every((entity) => entity.kind === 'text-box')) {
        return {
            property: 'fontSize',
            label: t('annotations.textSize'),
            min: 8,
            max: 72,
            hint: t('annotations.textResizeHint'),
        };
    }
    if (selectedAnnotations.every((entity) => entity.kind === 'shape')) {
        return {
            property: 'strokeWidth',
            label: t('annotations.stroke'),
            min: 0.5,
            max: 24,
            hint: null,
        };
    }
    return null;
});
const selectionWidth = computed(() =>
    commonSelectionValue((entity) => (entity.kind === 'text-box' ? entity.fontSize : entity.kind === 'shape' ? entity.strokeWidth : null)),
);
const selectionWidthDisplay = computed(() => (selectionWidth.value === null ? '' : String(Math.round(selectionWidth.value * 100) / 100)));
const selectionHasOpacity = computed(() => selectedAnnotations.every((entity) => entity.kind === 'shape' || entity.kind === 'text-markup'));
const selectionOpacity = computed(() =>
    commonSelectionValue((entity) =>
        entity.kind === 'shape' || entity.kind === 'text-markup' ? Math.round((entity.opacity ?? 1) * 100) : null,
    ),
);
const selectionHasFill = computed(() => selectedAnnotations.every((entity) => entity.kind === 'shape'));
const selectionFill = computed(() => commonSelectionValue((entity) => (entity.kind === 'shape' ? entity.fill : null)));
const selectionHasNoFill = computed(
    () => selectedAnnotations.length > 0 && selectedAnnotations.every((entity) => entity.kind === 'shape' && !entity.fill),
);
const selectionHasMixedFill = computed(() => selectionFill.value === null && !selectionHasNoFill.value);
const selectionHasRotation = computed(() =>
    selectedAnnotations.every((entity) => entity.kind === 'text-box' || entity.kind === 'placed-image'),
);
const selectionRotation = computed(() =>
    commonSelectionValue((entity) => (entity.kind === 'text-box' || entity.kind === 'placed-image' ? entity.rotation : null)),
);
const selectionRotationDisplay = computed(() =>
    selectionRotation.value === null ? t('annotations.mixedValues') : `${Math.round(selectionRotation.value * 100) / 100}°`,
);

function updateSelectedNumber(key: 'fontSize' | 'strokeWidth' | 'opacity', event: Event, min: number, max: number, divisor = 1) {
    if (inputValue(event).trim() === '') {
        return;
    }
    const value = Number(inputValue(event));
    if (!Number.isFinite(value)) {
        return;
    }
    const bounded = Math.max(min, Math.min(max, value)) / divisor;
    emit('update-properties', { [key]: bounded });
}
async function updateSelectedWidth(event: Event) {
    const control = selectedWidthControl.value;
    if (control) {
        updateSelectedNumber(control.property, event, control.min, control.max);
    }
    await nextTick();
    const input = event.target;
    if (input instanceof HTMLInputElement) {
        input.value = selectionWidthDisplay.value;
    }
}
const opacitySettingKey = computed(() => {
    switch (tool) {
        case 'draw':
            return 'inkOpacity';
        case 'highlight':
            return 'highlightOpacity';
        case 'underline':
            return 'underlineOpacity';
        case 'strikethrough':
            return 'strikethroughOpacity';
        case 'squiggly':
            return 'squigglyOpacity';
        case 'rectangle':
        case 'circle':
        case 'line':
        case 'arrow':
            return 'shapeOpacity';
        case 'text':
        case 'stamp':
        case 'select':
        case 'none':
        case 'note':
            return null;
    }
});
const defaultOpacityPercent = computed(() => (opacitySettingKey.value ? Math.round(Number(settings[opacitySettingKey.value]) * 100) : 0));
const defaultOpacityDisplay = computed(() => `${defaultOpacityPercent.value}%`);
const showShapeFillControl = computed(() => isShapeTool(tool) && tool !== 'draw');
const defaultFillColor = computed(() => (settings.shapeFillColor === 'transparent' ? null : settings.shapeFillColor));
const idleDescription = computed(() => t(hasAnnotations ? 'annotations.styleDescription' : 'annotations.styleDescriptionNoAnnotations'));
function handleDefaultOpacityInput(opacity: number) {
    const key = opacitySettingKey.value;
    if (!key) {
        return;
    }

    const next = Math.max(DEFAULT_OPACITY_RANGE.min, Math.min(DEFAULT_OPACITY_RANGE.max, opacity));
    updateSetting(key, next / 100);
}

function nudgeDefaultOpacity(delta: number) {
    handleDefaultOpacityInput(defaultOpacityPercent.value + delta);
}

const colorSwatches = ANNOTATION_COLOR_SWATCHES;

function isSameColor(left: string | null | undefined, right: string | null | undefined) {
    return Boolean(left && right) && left?.trim().toLowerCase() === right?.trim().toLowerCase();
}
const hasStyleControls = computed(() => isAuthoringAnnotationTool(tool));

const drawStylePresets = computed<IDrawStylePreset[]>(() => [
    {
        id: 'pen',
        label: t('annotations.pen'),
        thickness: 2,
        opacity: 0.95,
    },
    {
        id: 'pencil',
        label: t('annotations.pencil'),
        thickness: 1,
        opacity: 0.55,
    },
    {
        id: 'marker',
        label: t('annotations.marker'),
        thickness: 6,
        opacity: 0.42,
    },
]);

function updateSetting<K extends keyof IAnnotationSettings>(key: K, value: IAnnotationSettings[K]) {
    emit('update-setting', {
        key,
        value,
    });
}

const activeWidthControl = computed<IWidthControl | null>(() => {
    if (tool === 'draw') {
        return {
            key: 'inkThickness',
            ...ANNOTATION_PROPERTY_RANGES.inkThickness,
            label: t('annotations.drawThickness'),
        };
    }

    if (isShapeTool(tool)) {
        return {
            key: 'shapeStrokeWidth',
            ...ANNOTATION_PROPERTY_RANGES.shapeStrokeWidth,
            label: t('annotations.stroke'),
        };
    }

    if (tool === 'text') {
        return {
            key: 'textSize',
            ...ANNOTATION_PROPERTY_RANGES.textSize,
            label: t('annotations.textSize'),
        };
    }

    return null;
});

const activeWidthValue = computed(() => {
    if (!activeWidthControl.value) {
        return 0;
    }
    return settings[activeWidthControl.value.key];
});

const defaultSliderControls = computed<IDefaultSliderControl[]>(() => {
    const controls: IDefaultSliderControl[] = [];
    const widthControl = activeWidthControl.value;
    if (widthControl) {
        controls.push({
            id: 'width',
            label: widthControl.label,
            sliderAriaLabel: widthControl.label,
            valueDisplay: String(activeWidthValue.value),
            min: widthControl.min,
            max: widthControl.max,
            step: widthControl.step,
            value: activeWidthValue.value,
            decreaseLabel: t('annotations.decreaseWidth'),
            increaseLabel: t('annotations.increaseWidth'),
            decreaseDisabled: activeWidthValue.value <= widthControl.min,
            increaseDisabled: activeWidthValue.value >= widthControl.max,
            onInput: handleWidthInput,
            onDecrease: () => nudgeWidth(-widthControl.step),
            onIncrease: () => nudgeWidth(widthControl.step),
        });
    }
    if (opacitySettingKey.value) {
        controls.push({
            id: 'opacity',
            label: t('annotationProperties.opacity'),
            sliderAriaLabel: t('annotations.opacity'),
            valueDisplay: defaultOpacityDisplay.value,
            min: DEFAULT_OPACITY_RANGE.min,
            max: DEFAULT_OPACITY_RANGE.max,
            step: DEFAULT_OPACITY_RANGE.step,
            value: defaultOpacityPercent.value,
            decreaseLabel: t('annotations.decreaseOpacity'),
            increaseLabel: t('annotations.increaseOpacity'),
            decreaseDisabled: defaultOpacityPercent.value <= DEFAULT_OPACITY_RANGE.min,
            increaseDisabled: defaultOpacityPercent.value >= DEFAULT_OPACITY_RANGE.max,
            onInput: handleDefaultOpacityInput,
            onDecrease: () => nudgeDefaultOpacity(-DEFAULT_OPACITY_RANGE.step),
            onIncrease: () => nudgeDefaultOpacity(DEFAULT_OPACITY_RANGE.step),
        });
    }
    return controls;
});

const activeColorSwatch = computed(() => {
    if (tool === 'draw') {
        return settings.inkColor;
    }

    if (tool === 'underline') {
        return settings.underlineColor;
    }

    if (tool === 'text') {
        return settings.textColor;
    }

    if (tool === 'note') {
        return settings.noteColor ?? '#f59e0b';
    }

    if (tool === 'strikethrough') {
        return settings.strikethroughColor;
    }

    if (tool === 'squiggly') {
        return settings.squigglyColor;
    }

    if (isShapeTool(tool)) {
        return settings.shapeColor;
    }

    return settings.highlightColor;
});

const customColorSwatch = computed(() => customColorFor(activeColorSwatch.value));

const activeDrawStyle = computed(() => {
    const thickness = settings.inkThickness;
    const opacity = settings.inkOpacity;

    if (thickness >= 5 || opacity <= 0.45) {
        return 'marker';
    }

    if (thickness <= 1.5 || opacity < 0.75) {
        return 'pencil';
    }

    return 'pen';
});

function handleColorInput(color: string) {
    if (tool === 'draw') {
        updateSetting('inkColor', color);
        emit('color-selected');
        return;
    }

    if (tool === 'underline') {
        updateSetting('underlineColor', color);
        emit('color-selected');
        return;
    }

    if (tool === 'text') {
        updateSetting('textColor', color);
        emit('color-selected');
        return;
    }

    if (tool === 'note') {
        updateSetting('noteColor', color);
        emit('color-selected');
        return;
    }

    if (tool === 'strikethrough') {
        updateSetting('strikethroughColor', color);
        emit('color-selected');
        return;
    }

    if (tool === 'squiggly') {
        updateSetting('squigglyColor', color);
        emit('color-selected');
        return;
    }

    if (isShapeTool(tool)) {
        updateSetting('shapeColor', color);
        emit('color-selected');
        return;
    }

    updateSetting('highlightColor', color);
    emit('color-selected');
}

function handleWidthInput(width: number) {
    const control = activeWidthControl.value;
    if (!control) {
        return;
    }

    const next = Math.max(control.min, Math.min(control.max, width));
    updateSetting(control.key, next);
}

function nudgeWidth(delta: number) {
    const control = activeWidthControl.value;
    if (!control) {
        return;
    }

    handleWidthInput(activeWidthValue.value + delta);
}

function applyDrawStyle(style: TDrawStyle) {
    const preset = drawStylePresets.value.find((item) => item.id === style);
    if (!preset) {
        return;
    }

    updateSetting('inkThickness', preset.thickness);
    updateSetting('inkOpacity', preset.opacity);
}
</script>

<style scoped>
.style-editor-hint {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-xs);
    line-height: var(--app-line-height-xs);
}

.annotation-property-number {
    width: var(--app-annotation-property-input-width);
    height: var(--app-annotation-action-size);
    padding-inline: var(--app-space-lg);
    border: 1px solid var(--app-border);
    border-radius: var(--app-control-radius);
    background: var(--app-bg);
    color: var(--app-text);
    font-size: var(--app-text-size-meta);
    font-variant-numeric: tabular-nums;
    text-align: end;
}

.annotation-property-number:hover {
    border-color: var(--app-primary);
}

.annotation-property-number:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.annotation-style-editor {
    container-type: inline-size;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    min-height: 0;
}

.annotation-style-editor.is-idle {
    justify-content: center;
}

.annotation-style-editor-idle {
    display: flex;
    align-items: flex-start;
    gap: var(--app-space-xl);
    color: var(--app-text-muted);
}

.annotation-style-editor-idle-icon {
    flex: none;
    font-size: var(--app-text-size-ui);
}

.annotation-style-editor-idle-label {
    font-size: var(--app-sidebar-row-font-size);
    line-height: 1.45;
    overflow-wrap: anywhere;
}

.style-row {
    display: flex;
    align-items: center;
    gap: var(--app-space-md);
    min-width: 0;
}

.style-row-inline {
    justify-content: space-between;
    flex-wrap: wrap;
}

.style-row-slider {
    flex-direction: column;
    align-items: stretch;
    gap: var(--app-space-sm);
}

.style-row-header {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--app-space-md);
    width: 100%;
}

.style-value {
    color: var(--app-text);
    font-variant-numeric: tabular-nums;
    font-size: var(--app-text-size-meta);
}

.style-hint {
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-caption);
    line-height: 1.3;
}

.style-rotation-control {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.style-rotation-value {
    min-width: var(--app-pdf-annotation-properties-value-min-width);
    text-align: center;
    font-variant-numeric: tabular-nums;
    font-size: var(--app-text-size-secondary);
}

.style-label {
    font-size: var(--app-text-size-secondary);
    color: var(--app-text-muted);
}

/* Fixed cells: the presets, then one cell reserved for a custom color. */
.swatch-row {
    display: grid;
    grid-template-columns: repeat(10, minmax(0, var(--app-annotation-color-control-size)));
    gap: var(--app-space-xs);
}

.swatch-slot {
    display: block;
    width: 100%;
    aspect-ratio: 1;
}

.swatch {
    border: 1px solid color-mix(in oklab, var(--app-pdf-color-swatch-border) 45%, transparent);
    border-radius: var(--app-control-radius);
    display: block;
    width: 100%;
    aspect-ratio: 1;
    padding: 0;
    cursor: pointer;
    forced-color-adjust: none;
}

.swatch.is-active {
    border-color: var(--app-sidebar-bg);
    box-shadow:
        0 0 0 1px var(--app-sidebar-bg),
        0 0 0 3px var(--app-text);
}

.swatch:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 2px;
}

.style-range {
    flex: 1;
    min-width: 0;
}

.style-slider-control {
    display: flex;
    width: 100%;
    min-width: 0;
    min-height: var(--app-annotation-action-size);
    align-items: center;
    gap: var(--app-space-xl);
}

.style-step-button {
    flex: 0 0 var(--app-annotation-action-size);
    border: var(--app-hairline-height) solid transparent;
    border-radius: var(--app-control-radius);
    background: var(--app-bg-muted);
    color: var(--app-text);
    width: var(--app-annotation-action-size);
    height: var(--app-annotation-action-size);
    padding: 0;
    justify-content: center;
    cursor: pointer;
}

.style-step-button:hover:not(:disabled) {
    background: var(--app-control-active-hover-bg);
    color: var(--app-primary);
}

.style-step-button:disabled {
    cursor: not-allowed;
}

.style-step-button:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.draw-style-row {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
}

.draw-style-list {
    min-block-size: var(--app-annotation-action-size);
}

.draw-style-button {
    padding-inline: var(--app-space-md);
    font-size: var(--app-text-size-meta);
}

@container (max-width: 14.5rem) {
    .swatch-row {
        grid-template-columns: repeat(auto-fill, var(--app-annotation-color-control-size));
        gap: var(--app-space-sm);
    }
}

@media (pointer: coarse) {
    .swatch-row {
        grid-template-columns: repeat(auto-fit, minmax(var(--app-compact-touch-target), 1fr));
        gap: var(--app-space-sm);
    }

    .swatch {
        aspect-ratio: auto;
        height: var(--app-compact-touch-target);
        border: var(--app-space-lg) solid var(--app-sidebar-bg);
    }
}

@media (forced-colors: active) {
    .swatch.is-active {
        outline: 2px solid Highlight;
        outline-offset: 1px;
        box-shadow: none;
    }
}
</style>
