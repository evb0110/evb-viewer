<template>
    <span
        class="scan-cleanup-stable-width-text"
        :class="{ 'is-align-start': align === 'start', 'is-align-end': align === 'end' }"
    >
        <span
            class="scan-cleanup-stable-width-sizer"
            aria-hidden="true"
            >{{ widest }}</span
        >
        <span
            class="scan-cleanup-stable-width-value"
            :class="valueClass"
            >{{ text }}</span
        >
    </span>
</template>

<script setup lang="ts">
const { align = 'center', valueClass } = defineProps<{
    text: string;
    widest: string;
    align?: 'start' | 'center' | 'end';
    valueClass?: string;
}>();
</script>

<style scoped>
.scan-cleanup-stable-width-text {
    display: inline-grid;
    min-width: 0;
    grid-template-columns: minmax(0, max-content);
    justify-items: center;
    font-variant-numeric: tabular-nums;
}

.scan-cleanup-stable-width-text.is-align-start {
    justify-items: start;
}

.scan-cleanup-stable-width-text.is-align-end {
    justify-items: end;
}

.scan-cleanup-stable-width-sizer,
.scan-cleanup-stable-width-value {
    grid-area: 1 / 1;
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.scan-cleanup-stable-width-sizer {
    visibility: hidden;
}
</style>
