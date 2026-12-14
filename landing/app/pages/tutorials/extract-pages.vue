<template>
  <main aria-labelledby="lesson-title">
    <NuxtLink
      :to="localePath('/tutorials')"
      class="back"
    >
      <UIcon
        name="i-ph-arrow-left"
        aria-hidden="true"
      />
      {{ t('tutorials.title') }}
    </NuxtLink>
    <h1
      id="lesson-title"
      class="page-title"
      >{{ t('tutorials.extractPages.title') }}</h1
    >
    <p class="page-subtitle">{{ t('tutorials.extractPages.description') }}</p>
    <div class="lesson">
      <div>
        <video
          :key="locale"
          :aria-label="t('tutorials.extractPages.title')"
          width="1280"
          height="960"
          controls
          playsinline
          preload="none"
          :poster="`${film}.webp`"
          :src="`${film}.mp4`"
        >
          <track
            kind="captions"
            :src="`${film}.vtt`"
            :srclang="locale"
          />
        </video>
        <div class="section-actions">
          <UButton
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
          v-for="step in steps"
          :key="step.id"
        >
          <h2>
            <UIcon
              :name="step.icon"
              aria-hidden="true"
            />
            {{ t(`tutorials.extractPages.${step.id}`) }}
          </h2>
          <p>{{ t(`tutorials.extractPages.${step.id}Text`) }}</p>
        </li>
      </ol>
    </div>
  </main>
</template>

<script setup lang="ts">
import { useTimeoutFn } from '@vueuse/core';

const { t, locale } = useTypedI18n();
const localePath = useLocalePath();
const film = computed(() => `/films/extract-pages/${locale.value}`);
const { canonicalUrl } = useLandingPageSeo({
  title: () => t('tutorials.extractPages.title'),
  description: () => t('tutorials.extractPages.description'),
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

const steps = [
  { id: 'open', icon: 'i-ph-sidebar-simple' },
  { id: 'select', icon: 'i-ph-check-square' },
  { id: 'extract', icon: 'i-ph-file-arrow-down' },
] as const satisfies readonly { readonly id: string; readonly icon: string }[];
</script>

<style scoped>
.back,
h2 {
  display: inline-flex;
  align-items: center;
  gap: 0.55rem;
  font-weight: 650;
}

.back:hover {
  text-decoration: underline;
}

.page-title {
  font-size: clamp(1.875rem, 4.25vw, 3.15rem);
  font-weight: 650;
  max-width: none;
}

p {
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
}

li + li {
  margin-top: 1.25rem;
}

h2 {
  font-size: 1.125rem;
  line-height: 1.35;
  margin-bottom: 0.35rem;
}

h2 > span {
  flex: none;
  color: var(--landing-accent);
  font-size: 1.375rem;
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
