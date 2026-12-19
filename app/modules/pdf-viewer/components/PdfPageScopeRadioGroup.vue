<template>
    <div class="page-scope">
        <AppRadioGroup
            v-model="scope"
            :legend="legend"
            :aria-label="legend"
            :items="items"
            :compact="isCompactViewport"
            class="page-scope-radio"
        />

        <!--
            The range field is always present so choosing "Page range" does not
            push the rest of the dialog down. It sits under the last option, where
            callers put the range, indented to the option labels. Focusing it
            chooses the range, as typing a range in a system print dialog does.
            Callers report an invalid range in their summary line rather than in
            a line of its own that would appear under the field.
        -->
        <AppInput
            v-model="rangeInput"
            class="page-scope-range"
            :class="{ 'is-compact': isCompactViewport }"
            :placeholder="placeholder"
            :aria-label="rangeLabel"
            :aria-invalid="invalid || undefined"
            :aria-describedby="describedBy"
            :color="invalid ? 'error' : 'primary'"
            :highlight="invalid"
            @focus="scope = 'range'"
            @blur="emit('rangeBlur')"
        />
    </div>
</template>

<script setup lang="ts">
import type { TPdfPageScope } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfPageScopeSelection';

const scope = defineModel<TPdfPageScope>('scope', { required: true });
const rangeInput = defineModel<string>('rangeInput', { required: true });

const { describedBy = undefined, invalid = false } = defineProps<{
    legend: string;
    items: Array<{
        value: TPdfPageScope;
        label: string;
    }>;
    rangeLabel: string;
    placeholder: string;
    invalid?: boolean;
    describedBy?: string | undefined;
}>();

const emit = defineEmits<{ rangeBlur: [] }>();

const { isCompactViewport } = useCompactViewport();
</script>

<style scoped>
.page-scope {
    --app-page-range-input-max-width: 18rem;
    --app-page-range-input-indent: 1.5rem;
}

.page-scope {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.page-scope-radio {
    --app-radio-fieldset-gap: var(--app-space-3xl);
    --app-radio-legend-margin: 0 0 var(--app-space-3xl);
    --app-radio-legend-color: var(--app-text-highlighted);
    --app-radio-legend-size: var(--app-text-size-body);
    --app-radio-legend-weight: var(--app-font-weight-semibold);
    --app-radio-legend-line-height: var(--app-line-height-xs);
    --app-radio-item-align: center;
    --app-radio-label-weight: 400;
}

/* Indented to the option labels, under the last option where callers put the range. */
.page-scope-range {
    align-self: flex-start;
    width: min(var(--app-page-range-input-max-width), calc(100% - var(--app-page-range-input-indent)));
    margin-inline-start: var(--app-page-range-input-indent);
}

.page-scope-range.is-compact {
    --app-input-min-height: var(--app-compact-touch-target);
}
</style>
