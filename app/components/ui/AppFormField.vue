<template>
    <div
        class="app-form-field"
        :class="`app-form-field--${orientation}`"
        data-slot="root"
    >
        <div
            class="app-form-field__wrapper"
            data-slot="wrapper"
        >
            <div
                v-if="label || slots.label || hint"
                class="app-form-field__label-wrapper"
                data-slot="labelWrapper"
            >
                <label
                    :id="`${fieldId}-label`"
                    :for="controlId"
                    class="app-form-field__label"
                    data-slot="label"
                >
                    <slot name="label">{{ label }}</slot>
                </label>
                <span
                    v-if="hint"
                    :id="`${fieldId}-hint`"
                    class="app-form-field__hint"
                    data-slot="hint"
                    >{{ hint }}</span
                >
            </div>
        </div>
        <div
            class="app-form-field__container"
            data-slot="container"
        >
            <slot :error="error" />
            <div
                v-if="error || slots.error"
                :id="`${fieldId}-error`"
                class="app-form-field__error"
                data-slot="error"
            >
                <slot
                    name="error"
                    :error="error"
                    >{{ error }}</slot
                >
            </div>
            <div
                v-else-if="help"
                :id="`${fieldId}-help`"
                class="app-form-field__help"
                data-slot="help"
            >
                {{ help }}
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import { provideAppFormField } from '@app/composables/useAppFormField';

const {
    label = undefined,
    hint = undefined,
    help = undefined,
    error = undefined,
    orientation = 'vertical',
} = defineProps<{
    label?: string | undefined;
    hint?: string | undefined;
    help?: string | undefined;
    error?: string | false | undefined;
    orientation?: 'vertical' | 'horizontal';
}>();

const slots = useSlots();
const fieldId = useId();
const controlId = ref(fieldId);
const hasLabelSlot = ref(Boolean(slots.label));
onBeforeUpdate(() => {
    hasLabelSlot.value = Boolean(slots.label);
});

provideAppFormField({
    id: controlId,
    labelledBy: computed(() => (label || hasLabelSlot.value ? `${fieldId}-label` : undefined)),
    describedBy: computed(() => {
        const ids = [hint ? `${fieldId}-hint` : null, error ? `${fieldId}-error` : help ? `${fieldId}-help` : null].filter(Boolean);
        return ids.length > 0 ? ids.join(' ') : undefined;
    }),
    invalid: computed(() => Boolean(error)),
});
</script>

<style scoped>
@layer app-primitives {
    .app-form-field {
        font-size: var(--app-font-size-sm);
        line-height: var(--app-line-height-sm);
    }

    .app-form-field--horizontal {
        display: flex;
        place-items: baseline;
        justify-content: space-between;
        gap: var(--app-space-3xl);
    }

    .app-form-field__wrapper {
        width: var(--app-form-field-wrapper-width, auto);
        min-inline-size: 0;
    }

    .app-form-field__label-wrapper {
        display: flex;
        place-content: center space-between;
        align-items: center;
        gap: var(--app-space-sm);
    }

    .app-form-field__label {
        display: block;
        color: var(--app-form-field-label-color, var(--app-text));
        font-size: var(--app-form-field-label-size, inherit);
        font-weight: var(--app-form-field-label-weight, var(--app-font-weight-medium));
        line-height: var(--app-form-field-label-line-height, inherit);
        text-transform: var(--app-form-field-label-transform, none);
        letter-spacing: var(--app-form-field-label-letter-spacing, normal);
        overflow-wrap: var(--app-form-field-label-overflow-wrap, normal);
    }

    .app-form-field__hint {
        color: var(--app-text-muted);
    }

    .app-form-field__container {
        position: relative;
        width: var(--app-form-field-container-width, auto);
        min-inline-size: 0;
    }

    .app-form-field--vertical .app-form-field__container {
        margin-top: var(--app-space-sm);
    }

    .app-form-field__error {
        margin-top: var(--app-space-3xl);
        color: var(--app-error);
    }

    .app-form-field__help {
        margin-top: var(--app-space-3xl);
        color: var(--app-text-muted);
    }
}
</style>
