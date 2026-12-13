<template>
    <UFormField
        v-bind="formFieldProps"
        :ui="SETTINGS_FORM_FIELD_UI"
    >
        <slot />
    </UFormField>
</template>

<script setup lang="ts">
const { label, help } = defineProps<{
    label?: string;
    help?: string;
}>();

const formFieldProps = computed(() => {
    const props: {
        label?: string;
        help?: string;
    } = {};
    if (label !== undefined) {
        props.label = label;
    }
    if (help !== undefined) {
        props.help = help;
    }
    return props;
});

const SETTINGS_FORM_FIELD_UI = {
    root: 'settings-field-row app-inspector-row',
    wrapper: 'settings-field-label-col',
    label: 'settings-field-label',
    container: 'settings-field-control-col mt-0',
    help: 'settings-field-hint app-inspector-note mt-0',
} as const;
</script>
