<template>
  <PopoverRoot
    :open="open"
    @update:open="emit('update:open', $event)"
  >
    <PopoverTrigger as-child>
      <slot />
    </PopoverTrigger>
    <PopoverPortal>
      <PopoverContent
        class="landing-popover"
        data-slot="content"
        side="bottom"
        :side-offset="8"
        :collision-padding="8"
        v-bind="content"
      >
        <slot name="content" />
      </PopoverContent>
    </PopoverPortal>
  </PopoverRoot>
</template>

<script setup lang="ts">
import { PopoverContent, PopoverPortal, PopoverRoot, PopoverTrigger, type PopoverContentProps } from 'reka-ui';

const { open, content = undefined } = defineProps<{
  open: boolean;
  /** Placement forwarded to reka-ui `PopoverContent`. */
  content?: PopoverContentProps | undefined;
}>();

const emit = defineEmits<{ 'update:open': [value: boolean] }>();
</script>

<style scoped>
@layer app-primitives {
  /* Reka wraps popper content in a positioning div that takes this
     component's scope attribute, so rules for the content root are global. */
  :global(.landing-popover) {
    transform-origin: var(--reka-popover-content-transform-origin);
    border-radius: 0.375rem;
    background-color: var(--landing-control-bg);
    box-shadow:
      0 0 0 1px var(--landing-control-border),
      var(--landing-control-shadow);
    pointer-events: auto;
  }

  :global(.landing-popover:focus) {
    outline: none;
  }

  :global(.landing-popover[data-state='open']) {
    animation: app-scale-in 100ms cubic-bezier(0, 0, 0.2, 1);
  }

  :global(.landing-popover[data-state='closed']) {
    animation: app-scale-out 100ms cubic-bezier(0, 0, 0.2, 1);
  }
}
</style>
