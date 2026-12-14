<template>
  <main aria-labelledby="lesson-title">
    <h1
      id="lesson-title"
      class="page-title"
      >{{ lesson.title }}</h1
    >
    <p class="page-subtitle">{{ lesson.description }}</p>
    <div class="lesson">
      <div>
        <video
          :key="lesson.captions"
          :aria-label="lesson.title"
          width="1280"
          height="960"
          controls
          playsinline
          preload="none"
          :poster="`${lesson.film}.webp`"
          :src="`${lesson.film}.mp4`"
        >
          <track
            :default="lesson.sharedFilm"
            kind="captions"
            :src="lesson.captions"
            :srclang="locale"
          />
        </video>
        <div class="section-actions">
          <UButton
            v-if="lesson.desktopOnly"
            :label="t('home.hero.browseInstallers')"
            :to="localePath('/') + '#installers'"
            icon="i-ph-download"
          />
          <UButton
            v-else
            :label="t('home.hero.openInBrowser')"
            to="/app"
            target="_blank"
            rel="noreferrer"
            icon="i-ph-globe"
          />
          <UButton
            color="neutral"
            variant="outline"
            icon="i-ph-link"
            aria-live="polite"
            :label="copiedUrl === canonicalUrl ? t('tutorials.copied') : t('tutorials.copy')"
            @click="copyLink"
          />
        </div>
        <div role="status">
          <label
            v-if="manualUrl === canonicalUrl"
            class="manual-copy"
          >
            {{ t('tutorials.manualCopy') }}
            <input
              type="text"
              readonly
              :value="canonicalUrl"
              @focus="selectLink"
            />
          </label>
        </div>
      </div>
      <ol>
        <li
          v-for="(step, index) in lesson.steps"
          :key="index"
        >
          <h2>
            {{ step.title }}
          </h2>
          <p>{{ step.text }}</p>
        </li>
      </ol>
    </div>
  </main>
</template>

<script setup lang="ts">
import { useTimeoutFn } from '@vueuse/core';

const { t, locale } = useTypedI18n();
const route = useRoute();
const localePath = useLocalePath();
const tutorials = useTutorials();
const lesson = computed(() => {
  const match = tutorials.value.find((entry) => entry.slug === route.params.slug);
  if (!match) {
    throw createError({ statusCode: 404 });
  }
  return match;
});
const { canonicalUrl } = useLandingPageSeo({
  title: () => lesson.value.title,
  description: () => lesson.value.description,
});
const copiedUrl = ref('');
const manualUrl = ref('');
const { start: resetCopied } = useTimeoutFn(
  () => {
    copiedUrl.value = '';
  },
  1800,
  { immediate: false },
);

async function copyLink() {
  const url = canonicalUrl.value;
  copiedUrl.value = '';
  try {
    await navigator.clipboard.writeText(url);
    manualUrl.value = '';
    copiedUrl.value = url;
    resetCopied();
  } catch {
    manualUrl.value = url;
  }
}

function selectLink(event: FocusEvent) {
  if (event.target instanceof HTMLInputElement) {
    event.target.select();
  }
}
</script>

<style scoped>
h2 {
  font-weight: 650;
}

.page-title {
  font-size: clamp(1.875rem, 4.25vw, 3.15rem);
  font-weight: 650;
  max-width: none;
}

p {
  overflow-wrap: anywhere;
  color: var(--landing-ink-soft);
  line-height: 1.55;
}

.lesson {
  display: grid;
  align-items: start;
  grid-template-columns: minmax(0, 1.45fr) minmax(19rem, 1fr);
  gap: clamp(1.5rem, 4vw, 3.5rem);
  margin-top: clamp(1.25rem, 3vw, 2rem);
}

.manual-copy {
  display: grid;
  gap: 0.3rem;
  margin-top: 0.75rem;
}

.manual-copy input {
  width: 100%;
  min-width: 0;
  padding: 0.5rem;
  border: 1px solid var(--landing-border-strong);
  border-radius: 0.375rem;
  background: var(--landing-surface);
}

video {
  width: 100%;
  height: auto;
  aspect-ratio: 4 / 3;
  border-radius: 0.75rem;
  box-shadow: var(--landing-shadow);
  border: 1px solid var(--landing-border-strong);
  background: var(--landing-surface);
}

ol {
  padding-left: 1.65rem;
  list-style: decimal;
}

li::marker {
  font-family: var(--font-mono);
  font-weight: 500;
  color: var(--landing-accent);
}

li + li {
  margin-top: 1.25rem;
}

h2 {
  font-size: 1.125rem;
  line-height: 1.35;
  margin-bottom: 0.35rem;
}

@media (width <= 52rem) {
  main {
    max-width: 39rem;
    margin-inline: auto;
  }

  .lesson {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
