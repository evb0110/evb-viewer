<template>
  <main aria-labelledby="tutorials-title">
    <h1
      id="tutorials-title"
      class="page-title"
      >{{ t('tutorials.title') }}</h1
    >
    <p class="page-subtitle">{{ t('tutorials.overview') }}</p>

    <NuxtLink
      class="lesson"
      :to="localePath('/tutorials/extract-pages')"
    >
      <div class="preview">
        <img
          :src="`/films/extract-pages/${locale}.webp`"
          alt=""
          width="1280"
          height="960"
        />
        <span
          class="play"
          aria-hidden="true"
          ><UIcon name="i-ph-play-fill"
        /></span>
      </div>
      <div>
        <h2>{{ t('tutorials.extractPages.title') }}</h2>
        <p>{{ t('tutorials.extractPages.description') }}</p>
      </div>
      <UIcon
        class="arrow"
        name="i-ph-arrow-right"
        aria-hidden="true"
      />
    </NuxtLink>
  </main>
</template>

<script setup lang="ts">
const { t, locale } = useTypedI18n();
const localePath = useLocalePath();
useLandingPageSeo({
  title: () => t('tutorials.title'),
  description: () => t('tutorials.overview'),
});
</script>

<style scoped>
main {
  max-width: 60rem;
  margin-inline: auto;
}

.page-title {
  font-weight: 650;
}

p {
  color: var(--landing-ink-soft);
  line-height: 1.6;
}

.lesson {
  display: grid;
  grid-template-columns: minmax(12rem, 36%) 1fr auto;
  align-items: center;
  gap: clamp(1.25rem, 3vw, 2rem);
  margin-top: 2rem;
  padding: clamp(1rem, 2vw, 1.5rem);
  border-radius: 1rem;
  background: var(--landing-surface);
  border: 1px solid var(--landing-border-strong);
}

.lesson:hover,
.lesson:focus-visible {
  border-color: var(--landing-accent);
}

.preview {
  position: relative;
}

img {
  border-radius: 0.6rem;
  width: 100%;
}

.play {
  display: grid;
  position: absolute;
  bottom: 0.75rem;
  left: 0.75rem;
  width: 2.5rem;
  height: 2.5rem;
  place-items: center;
  border-radius: 50%;
  background: var(--landing-ink);
  color: var(--landing-surface);
}

h2 {
  margin-bottom: 0.625rem;
  font-size: clamp(1.35rem, 3vw, 1.75rem);
  font-weight: 650;
  line-height: 1.2;
}

.arrow {
  font-size: 1.5rem;
}

@media (width <= 42rem) {
  .lesson {
    grid-template-columns: 1fr;
  }

  .arrow {
    display: none;
  }
}
</style>
