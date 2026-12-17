<template>
  <main aria-labelledby="tutorials-title">
    <h1
      id="tutorials-title"
      class="page-title"
      >{{ t('tutorials.title') }}</h1
    >
    <p class="page-subtitle">{{ t('tutorials.overview') }}</p>
    <label class="search">
      <AppIcon
        name="i-ph-magnifying-glass"
        aria-hidden="true"
      />
      <input
        v-model="query"
        type="search"
        :disabled="!mounted"
        :aria-label="t('tutorials.search')"
        :placeholder="t('tutorials.search')"
      />
    </label>

    <nav
      v-if="groups.length > 1"
      :aria-label="t('tutorials.title')"
    >
      <a
        v-for="group in groups"
        :key="group.id"
        :href="`#${group.id}`"
        >{{ group.title }}</a
      >
    </nav>

    <div
      v-if="!groups.length"
      class="empty"
    >
      <p role="status">{{ t('tutorials.empty') }}</p>
      <button
        type="button"
        @click="query = ''"
        >{{ t('tutorials.reset') }}</button
      >
    </div>

    <section
      v-for="group in groups"
      :id="group.id"
      :key="group.id"
      :aria-labelledby="`${group.id}-title`"
    >
      <h2 :id="`${group.id}-title`">{{ group.title }}</h2>
      <div class="lessons">
        <NuxtLink
          v-for="lesson in group.lessons"
          :key="lesson.slug"
          class="lesson"
          :to="localePath(`/tutorials/${lesson.slug}`)"
        >
          <div
            v-if="lesson.layouts[0]?.film"
            class="preview"
          >
            <img
              :src="`${lesson.layouts[0].film.src}.webp`"
              loading="lazy"
              alt=""
              :width="lesson.layouts[0].film.width"
              :height="lesson.layouts[0].film.height"
            />
            <span
              class="play"
              aria-hidden="true"
              ><AppIcon name="i-ph-play-fill"
            /></span>
          </div>
          <div>
            <h3>{{ lesson.title }}</h3>
            <p>{{ lesson.description }}</p>
            <div class="formats">
              <span
                v-for="variant in lesson.layouts"
                :key="variant.view"
              >
                {{ t(`tutorials.${variant.view}`) }} · {{ variant.film ? formatLessonTime(variant.film.duration) : t('tutorials.written') }}
              </span>
            </div>
          </div>
        </NuxtLink>
      </div>
    </section>
  </main>
</template>

<script setup lang="ts">
import { useMounted } from '@vueuse/core';
import { formatLessonTime } from '~/utils/tutorial';
import { tutorialGroups } from '~~/shared/tutorials';

const { t } = useTypedI18n();
const localePath = useLocalePath();
const tutorials = useTutorials();
const mounted = useMounted();
const query = ref('');

function searchable(text: string) {
  return text
    .normalize('NFD')
    .replace(/\p{Mark}/gu, '')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .replace(/(?:^| )(?:пдф|pdf)(?:кой|к[аиуе]|ок)?(?= |$)/gu, ' pdf')
    .trim();
}

const groups = computed(() => {
  const words = searchable(query.value.trim()).split(/\s+/u);
  return tutorialGroups
    .map(({ id, slugs }) => {
      const title = t(`tutorials.${id}`);
      const lessons = tutorials.value.filter((lesson) => {
        if (!slugs.some((slug) => slug === lesson.slug)) {
          return false;
        }
        const haystack = searchable(
          [
            title,
            lesson.title,
            lesson.description,
            lesson.aliases,
            ...lesson.layouts.flatMap((variant) => [
              t(`tutorials.${variant.view}`),
              ...variant.steps.flatMap((step) => [step.title, step.text]),
            ]),
          ].join(' '),
        );
        return words.every((word) => haystack.includes(word));
      });
      return { id, title, lessons };
    })
    .filter((group) => group.lessons.length > 0);
});

useLandingPageSeo({
  title: () => t('tutorials.title'),
  description: () => t('tutorials.overview'),
});
</script>

<style scoped>
main {
  container-type: inline-size;
  overflow-wrap: anywhere;
}

.page-title,
h2,
h3 {
  font-weight: 650;
}

p {
  color: var(--landing-ink-soft);
  line-height: 1.5;
}

.search {
  display: flex;
  align-items: center;
  gap: 0.625rem;
  max-width: 33rem;
  margin-block: 1.5rem 0.875rem;
  padding-inline: 1rem;
  background: var(--landing-surface);
  border: 1px solid var(--landing-border-strong);
  border-radius: 0.75rem;
}

.search:focus-within {
  outline: 2px solid var(--landing-accent);
}

input {
  min-width: 0;
  width: 100%;
  height: 3rem;
  outline: none;
}

nav {
  display: flex;
  gap: 0.25rem 1.25rem;
  flex-wrap: wrap;
}

nav a,
.empty button {
  display: inline-flex;
  align-items: center;
  min-height: 2.5rem;
  color: var(--landing-accent);
  text-decoration: underline;
  text-underline-offset: 0.25em;
  font-weight: 600;
}

section {
  margin-top: 2.5rem;
  scroll-margin-top: var(--sticky-anchor-offset);
}

h2 {
  font-size: clamp(1.35rem, 3vw, 1.875rem);
  line-height: 1.2;
  margin-bottom: 1rem;
}

.lessons {
  display: grid;
  gap: 1rem;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 27rem), 1fr));
}

.lesson {
  display: grid;
  grid-template-columns: minmax(6.5rem, 32%) minmax(0, 1fr);
  align-items: center;
  gap: 1.125rem;
  padding: 1rem;
  border-radius: 1rem;
  background: var(--landing-surface);
  border: 1px solid var(--landing-border-strong);
  overflow-wrap: anywhere;
}

.formats {
  display: flex;
  flex-wrap: wrap;
  gap: 0.25rem 1rem;
  color: var(--landing-accent);
  font-size: 0.875rem;
  font-weight: 600;
  margin-top: 0.65rem;
}

.lesson:not(:has(.preview)) {
  grid-template-columns: minmax(0, 1fr);
}

.lesson:hover,
.lesson:focus-visible {
  border-color: var(--landing-accent);
}

.preview {
  position: relative;
}

img {
  object-fit: contain;
  max-height: 9rem;
  border-radius: 0.5rem;
  width: 100%;
}

.play {
  display: grid;
  position: absolute;
  bottom: 0.45rem;
  left: 0.45rem;
  width: 1.875rem;
  height: 1.875rem;
  place-items: center;
  border-radius: 50%;
  background: var(--landing-ink);
  color: var(--landing-surface);
}

h3 {
  margin-bottom: 0.375rem;
  font-size: 1.17rem;
  line-height: 1.25;
}

.lesson p {
  font-size: 0.925rem;
}

@media (width <= 29rem) {
  .lesson {
    grid-template-columns: 4.75rem minmax(0, 1fr);
    padding: 0.8rem;
    gap: 0.875rem;
    align-items: start;
  }

  .play {
    width: 1.375rem;
    height: 1.375rem;
    font-size: 0.75rem;
  }

  h3 {
    font-size: 1.0625rem;
  }
}

@container (width < 17rem) {
  .lesson {
    grid-template-columns: minmax(0, 1fr);
    gap: 0.5rem;
    padding: 0.5rem;
  }
}
</style>
