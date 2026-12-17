<template>
  <div
    class="landing-card"
    data-slot="root"
  >
    <div
      class="landing-card__body"
      data-slot="body"
    >
      <slot />
    </div>
  </div>
</template>

<style scoped>
@layer app-primitives {
  .landing-card {
    overflow: hidden;
    border-radius: 0.5rem;
    background-color: var(--landing-control-bg);
    box-shadow: 0 0 0 1px var(--landing-control-border);
  }

  .landing-card__body {
    padding: 1rem;
  }

  @media (width >= 40rem) {
    .landing-card__body {
      padding: 1.5rem;
    }
  }
}
</style>
