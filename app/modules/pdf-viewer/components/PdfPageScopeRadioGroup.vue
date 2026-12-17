<template>
    <div class="page-scope">
        <AppRadioGroup
            v-model="scope"
            :legend="legend"
            :aria-label="legend"
            :items="items"
            class="page-scope-radio"
            :class="{ 'is-compact': isCompactViewport }"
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

.page-scope-radio :deep([data-slot='fieldset']) {
    row-gap: var(--app-space-3xl);
}

.page-scope-radio :deep([data-slot='legend']) {
    margin-bottom: var(--app-space-3xs);
    color: var(--app-text-muted);
    font-size: var(--app-font-size-xs);
    font-weight: 400;
    line-height: var(--app-line-height-xs);
}

.page-scope-radio :deep([data-slot='item']) {
    align-items: center;
}

:where(.page-scope-radio) :deep([data-slot='label']) {
    font-weight: 400;
}

.page-scope-radio.is-compact :deep([data-slot='item']) {
    min-height: var(--app-compact-touch-target);
}

.page-scope-radio.is-compact :deep([data-slot='wrapper']) {
    display: flex;
    flex: 1;
}

.page-scope-radio.is-compact :deep([data-slot='label']) {
    display: flex;
    flex: 1;
    align-items: center;
    min-height: var(--app-compact-touch-target);
    white-space: normal;
}

/* Indented to the option labels, under the last option where callers put the range. */
.page-scope-range {
    align-self: flex-start;
    width: min(var(--app-page-range-input-max-width), calc(100% - var(--app-page-range-input-indent)));
    margin-inline-start: var(--app-page-range-input-indent);
}

.page-scope-range.is-compact :deep([data-slot='base']) {
    min-height: var(--app-compact-touch-target);
}
</style>
