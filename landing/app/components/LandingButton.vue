<template>
  <NuxtLink
    v-if="to !== undefined"
    :to="to"
    v-bind="linkAttributes"
    class="landing-button"
    :class="buttonClasses"
    data-slot="base"
  >
    <slot name="leading">
      <AppIcon
        v-if="icon"
        :name="icon"
        class="landing-button__icon"
        data-slot="leadingIcon"
      />
    </slot>
    <span
      v-if="label"
      class="landing-button__label"
      data-slot="label"
      >{{ label }}</span
    >
    <AppIcon
      v-if="trailingIcon"
      :name="trailingIcon"
      class="landing-button__icon"
      data-slot="trailingIcon"
    />
  </NuxtLink>
  <button
    v-else
    type="button"
    class="landing-button"
    :class="buttonClasses"
    data-slot="base"
  >
    <slot name="leading">
      <AppIcon
        v-if="icon"
        :name="icon"
        class="landing-button__icon"
        data-slot="leadingIcon"
      />
    </slot>
    <span
      v-if="label"
      class="landing-button__label"
      data-slot="label"
      >{{ label }}</span
    >
    <AppIcon
      v-if="trailingIcon"
      :name="trailingIcon"
      class="landing-button__icon"
      data-slot="trailingIcon"
    />
  </button>
</template>

<script setup lang="ts">
const {
  label = undefined,
  icon = undefined,
  trailingIcon = undefined,
  color = 'primary',
  variant = 'solid',
  size = 'md',
  square = false,
  to = undefined,
  target = undefined,
  rel = undefined,
  external = undefined,
} = defineProps<{
  label?: string | undefined;
  icon?: string | undefined;
  trailingIcon?: string | undefined;
  color?: 'primary' | 'neutral';
  variant?: 'solid' | 'outline' | 'soft' | 'ghost' | 'link';
  size?: 'xs' | 'sm' | 'md' | 'lg';
  /** Equal padding on every side; implied for an icon-only button. */
  square?: boolean;
  /** Renders a link instead of a button. */
  to?: string | undefined;
  target?: string | undefined;
  rel?: string | undefined;
  external?: boolean | undefined;
}>();

const linkAttributes = computed(() => ({
  ...(target === undefined ? {} : { target }),
  ...(rel === undefined ? {} : { rel }),
  ...(external === undefined ? {} : { external }),
}));

const buttonClasses = computed(() => [
  `landing-button--${color}`,
  `landing-button--${variant}`,
  `landing-button--${size}`,
  { 'landing-button--square': square || !label },
]);
</script>

<style scoped>
@layer app-primitives {
  .landing-button {
    --landing-button-tone: var(--landing-control-primary);

    display: inline-flex;
    align-items: center;
    border-radius: 0.375rem;
    font-weight: 500;
    outline-color: color-mix(in oklab, var(--landing-button-tone) 25%, transparent);
    transition-property: color, background-color, border-color, box-shadow;
    transition-duration: 150ms;
    transition-timing-function: cubic-bezier(0.4, 0, 0.2, 1);
  }

  .landing-button:focus-visible {
    outline-style: solid;
    outline-width: 3px;
  }

  .landing-button__label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .landing-button__icon {
    flex-shrink: 0;
    width: 1.25rem;
    height: 1.25rem;
  }

  .landing-button--xs {
    gap: 0.25rem;
    padding: 0.25rem 0.5rem;
    font-size: 0.75rem;
    line-height: 1rem;
  }

  .landing-button--sm {
    gap: 0.375rem;
    padding: 0.375rem 0.625rem;
    font-size: 0.75rem;
    line-height: 1rem;
  }

  .landing-button--md {
    gap: 0.375rem;
    padding: 0.375rem 0.625rem;
    font-size: 0.875rem;
    line-height: 1.25rem;
  }

  .landing-button--lg {
    gap: 0.5rem;
    padding: 0.5rem 0.75rem;
    font-size: 0.875rem;
    line-height: 1.25rem;
  }

  .landing-button--xs .landing-button__icon,
  .landing-button--sm .landing-button__icon {
    width: 1rem;
    height: 1rem;
  }

  .landing-button--square.landing-button--xs {
    padding: 0.25rem;
  }

  .landing-button--square.landing-button--sm,
  .landing-button--square.landing-button--md {
    padding: 0.375rem;
  }

  .landing-button--square.landing-button--lg {
    padding: 0.5rem;
  }

  .landing-button--primary.landing-button--solid {
    background-color: var(--landing-button-tone);
    color: var(--landing-control-text-inverted);
  }

  .landing-button--primary.landing-button--solid:hover {
    background-color: color-mix(in oklab, var(--landing-button-tone) 75%, transparent);
  }

  .landing-button--primary.landing-button--outline {
    box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--landing-button-tone) 50%, transparent);
    color: var(--landing-button-tone);
  }

  .landing-button--primary:is(.landing-button--soft, .landing-button--ghost, .landing-button--link) {
    color: var(--landing-button-tone);
  }

  .landing-button--primary.landing-button--soft {
    background-color: color-mix(in oklab, var(--landing-button-tone) 10%, transparent);
  }

  .landing-button--primary:is(.landing-button--outline, .landing-button--ghost):hover {
    background-color: color-mix(in oklab, var(--landing-button-tone) 10%, transparent);
  }

  .landing-button--primary.landing-button--soft:hover {
    background-color: color-mix(in oklab, var(--landing-button-tone) 15%, transparent);
  }

  .landing-button--neutral {
    --landing-button-tone: var(--landing-control-border-inverted);
  }

  .landing-button--neutral.landing-button--solid {
    background-color: var(--landing-control-bg-inverted);
    color: var(--landing-control-text-inverted);
  }

  .landing-button--neutral.landing-button--outline {
    background-color: var(--landing-control-bg);
    box-shadow: inset 0 0 0 1px var(--landing-control-border-accented);
    color: var(--landing-control-text);
  }

  .landing-button--neutral.landing-button--soft {
    background-color: var(--landing-control-bg-elevated);
    color: var(--landing-control-text);
  }

  .landing-button--neutral.landing-button--ghost {
    color: var(--landing-control-text);
  }

  .landing-button--neutral:is(.landing-button--outline, .landing-button--ghost):hover {
    background-color: var(--landing-control-bg-elevated);
  }

  .landing-button--neutral.landing-button--soft:hover {
    background-color: color-mix(in oklab, var(--landing-control-bg-accented) 75%, transparent);
  }

  .landing-button--neutral.landing-button--link {
    color: var(--landing-control-text-muted);
  }

  .landing-button--neutral.landing-button--link:hover {
    color: var(--landing-control-text);
  }
}
</style>
