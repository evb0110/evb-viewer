<template>
    <div class="style-fill-control">
        <span
            class="style-fill-well"
            :class="{
                'is-empty': fillState === 'empty',
                'is-mixed': fillState === 'mixed',
            }"
            :data-fill-state="fillState"
        >
            <span
                class="style-fill-swatch"
                :class="{
                    'is-empty': fillState === 'empty',
                    'is-mixed': fillState === 'mixed',
                }"
                :style="swatchStyle"
                aria-hidden="true"
            />
            <input
                type="color"
                class="style-fill-input"
                :aria-label="t('annotations.fillColor')"
                :aria-describedby="fillState === 'mixed' ? mixedLabelId : undefined"
                :aria-description="fillState === 'empty' ? t('annotations.noFill') : undefined"
                :title="fillStateTitle"
                :value="inputColorValue"
                @input="handleColorEvent('input', $event)"
                @change="handleColorEvent('change', $event)"
            />
        </span>
        <span
            v-if="fillState === 'mixed'"
            :id="mixedLabelId"
            class="style-fill-mixed"
        >
            {{ t('annotations.mixedValues') }}
        </span>
        <button
            type="button"
            class="style-action-button"
            :class="{ 'is-active': fillState === 'empty' }"
            :aria-pressed="fillState === 'empty'"
            @click="emit('clear')"
        >
            {{ t('annotations.noFill') }}
        </button>
    </div>
</template>

<script setup lang="ts">
type TFillState = 'color' | 'empty' | 'mixed';

interface IProps {
    color: string | null;
    mixed?: boolean;
    updateOn: 'input' | 'change';
}

const { t } = useTypedI18n();
const { color, mixed = false, updateOn } = defineProps<IProps>();

const emit = defineEmits<{
    'select-color': [color: string];
    clear: [];
}>();

const mixedLabelId = useId();

const fillState = computed<TFillState>(() => {
    if (mixed) {
        return 'mixed';
    }
    return color ? 'color' : 'empty';
});

const inputColorValue = computed(() => (fillState.value === 'color' && color ? color : '#ffffff'));

const swatchStyle = computed(() => (fillState.value === 'color' && color ? { backgroundColor: color } : undefined));

const fillStateTitle = computed(() => {
    if (fillState.value === 'mixed') {
        return t('annotations.mixedValues');
    }
    if (fillState.value === 'empty') {
        return t('annotations.noFill');
    }
    return undefined;
});

function handleColorEvent(eventKind: 'input' | 'change', event: Event) {
    if (eventKind !== updateOn) {
        return;
    }
    emit('select-color', (event.target as HTMLInputElement).value);
}
</script>

<style scoped>
.style-fill-control {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.style-fill-well {
    position: relative;
    display: inline-flex;
    flex: 0 0 var(--app-annotation-action-size);
    width: var(--app-annotation-action-size);
    height: var(--app-annotation-action-size);
    padding: var(--app-space-3xs);
    border: 1px solid var(--app-border);
    border-radius: var(--app-control-radius);
    background: var(--app-bg);
    overflow: hidden;
    cursor: pointer;
}

.style-fill-well:hover {
    border-color: var(--app-control-active-hover-border);
}

.style-fill-well:has(.style-fill-input:focus-visible) {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.style-fill-swatch {
    display: block;
    width: 100%;
    height: 100%;
    border-radius: var(--app-radius-xs);
    background: var(--app-bg-muted);
    forced-color-adjust: none;
}

.style-fill-swatch.is-empty {
    background-image: linear-gradient(
        to top right,
        transparent calc(50% - 1px),
        var(--app-text-muted) calc(50% - 1px),
        var(--app-text-muted) calc(50% + 1px),
        transparent calc(50% + 1px)
    );
}

.style-fill-swatch.is-mixed {
    background-image: linear-gradient(135deg, var(--app-bg-accented) 50%, var(--app-text-muted) 50%);
}

.style-fill-input {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    opacity: 0;
    cursor: pointer;
}

.style-fill-mixed {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-meta);
    line-height: 1;
    white-space: nowrap;
}

.style-action-button {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: var(--app-annotation-action-size);
    padding-inline: var(--app-space-3xl);
    border: 1px solid var(--app-border);
    border-radius: var(--app-control-radius);
    background: var(--app-bg);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-meta);
    line-height: 1;
    white-space: nowrap;
    cursor: pointer;
}

.style-action-button:hover {
    background: var(--app-sidebar-control-hover-bg);
    border-color: var(--app-control-active-hover-border);
    color: var(--app-text);
}

.style-action-button.is-active {
    border-color: var(--app-choice-selected-border);
    background: var(--app-choice-selected-bg);
    color: var(--app-text);
}

.style-action-button:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

@media (forced-colors: active) {
    .style-fill-swatch.is-empty {
        background-image: linear-gradient(
            to top right,
            transparent calc(50% - 1px),
            CanvasText calc(50% - 1px),
            CanvasText calc(50% + 1px),
            transparent calc(50% + 1px)
        );
    }

    .style-fill-swatch.is-mixed {
        background-image: linear-gradient(135deg, Canvas 50%, CanvasText 50%);
    }
}
</style>
