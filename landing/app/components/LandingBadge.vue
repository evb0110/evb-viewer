<template>
  <span
    class="landing-badge"
    data-slot="base"
    ><span
      class="landing-badge__label"
      data-slot="label"
      ><slot>{{ label }}</slot></span
    ></span
  >
</template>

<script setup lang="ts">
const { label = undefined } = defineProps<{ label?: string | undefined }>();
</script>

<style scoped>
@layer app-primitives {
  /* A small accent tag above a page title. */
  .landing-badge {
    display: inline-flex;
    align-items: center;
    gap: 0.25rem;
    padding: 0.25rem 0.5rem;
    border-radius: 0.375rem;
    background-color: color-mix(in oklab, var(--landing-control-primary) 10%, transparent);
    box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--landing-control-primary) 25%, transparent);
    color: var(--landing-control-primary);
    font-size: 0.75rem;
    font-weight: 500;
    line-height: 1rem;
  }

  .landing-badge__label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
}
</style>
