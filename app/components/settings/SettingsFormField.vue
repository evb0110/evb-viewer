<template>
    <div class="settings-field-row app-inspector-row">
        <div class="settings-field-label-col">
            <label
                v-if="label !== undefined"
                :id="labelId"
                :for="controlId"
                class="settings-field-label"
                >{{ label }}</label
            >
        </div>
        <div class="settings-field-control-col">
            <slot />
            <div
                v-if="help !== undefined"
                :id="helpId"
                class="settings-field-hint app-inspector-note"
                data-slot="help"
            >
                {{ help }}
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import { provideAppFormField } from '@app/composables/useAppFormField';

const { label = undefined, help = undefined } = defineProps<{
    label?: string | undefined;
    help?: string | undefined;
}>();

// The label names the control inside (by this id, or by the control's own id),
// and the help text describes it.
const fieldId = useId();
const labelId = `${fieldId}-label`;
const helpId = `${fieldId}-help`;
const controlId = ref(fieldId);

provideAppFormField({
    id: controlId,
    labelledBy: computed(() => (label === undefined ? undefined : labelId)),
    describedBy: computed(() => (help === undefined ? undefined : helpId)),
    invalid: computed(() => false),
});
</script>
