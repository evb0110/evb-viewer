<template>
    <div class="flex flex-col gap-2">
        <URadioGroup
            v-model="scope"
            :legend="legend"
            :aria-label="legend"
            :items="items"
            :ui="radioGroupUi"
        />

        <!--
            The range field is always present so choosing "Page range" does not
            push the rest of the dialog down. It sits under the last option, where
            callers put the range, indented to the option labels. Focusing it
            chooses the range, as typing a range in a system print dialog does.
            Callers report an invalid range in their summary line rather than in
            a line of its own that would appear under the field.
        -->
        <UInput
            v-model="rangeInput"
            class="ms-6 w-[min(18rem,calc(100%-1.5rem))] self-start"
            :ui="isCompactViewport ? { base: 'min-h-[var(--app-compact-touch-target)]' } : {}"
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

const radioGroupUi = computed(() => ({
    fieldset: 'gap-y-2',
    legend: 'mb-0.5 text-xs text-muted font-normal',
    item: isCompactViewport.value ? 'min-h-[var(--app-compact-touch-target)] items-center' : 'items-center',
    label: isCompactViewport.value
        ? 'flex min-h-[var(--app-compact-touch-target)] flex-1 items-center whitespace-normal font-normal'
        : 'font-normal',
}));
</script>
