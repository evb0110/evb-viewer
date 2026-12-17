<template>
    <div class="settings-field-row app-inspector-row">
        <div class="settings-field-label-col">
            <label
                v-if="label !== undefined"
                :for="fieldId"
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

// The control inside takes this id, so the visible label and the help text
// name and describe it.
const fieldId = useId();
const helpId = `${fieldId}-help`;

provideAppFormField({
    id: computed(() => fieldId),
    describedBy: computed(() => (help === undefined ? undefined : helpId)),
    invalid: computed(() => false),
});
</script>
