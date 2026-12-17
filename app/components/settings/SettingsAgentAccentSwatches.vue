<template>
    <div
        class="swatch-row"
        role="group"
        :aria-label="t('assistant.accentColor')"
    >
        <button
            v-for="swatch in swatches"
            :key="swatch"
            type="button"
            class="accent-swatch"
            :style="{ backgroundColor: swatch }"
            :aria-label="swatch"
            :aria-pressed="selectedColor === swatch"
            @click="emit('select', swatch)"
        />
    </div>
</template>

<script setup lang="ts">
import { useTypedI18n } from '@app/composables/useTypedI18n';

const { selectedColor, swatches = ['#2563eb', '#0891b2', '#059669', '#d97706', '#dc2626', '#7c3aed', '#db2777', '#475569'] } = defineProps<{
    selectedColor: string | undefined;
    swatches?: readonly string[];
}>();

const emit = defineEmits<{ select: [color: string] }>();
const { t } = useTypedI18n();
</script>

<style scoped>
.swatch-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.accent-swatch {
    width: var(--app-space-15xl);
    height: var(--app-space-15xl);
    border: 2px solid transparent;
    border-radius: var(--app-radius-full);
    background-clip: padding-box;
    cursor: pointer;
}

.accent-swatch[aria-pressed='true'] {
    border-color: var(--accent-swatch-ring, var(--app-text));
}

.accent-swatch:focus-visible {
    outline: 2px solid var(--app-text);
    outline-offset: 2px;
}

@media (forced-colors: active) {
    .accent-swatch {
        /* The background is the color being offered. */
        --accent-swatch-ring: ButtonText;

        forced-color-adjust: none;
    }

    .accent-swatch:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: 2px;
    }
}
</style>
