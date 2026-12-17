<template>
  <main aria-labelledby="lesson-title">
    <h1
      id="lesson-title"
      class="page-title"
      >{{ lesson.title }}</h1
    >
    <p class="page-subtitle">{{ lesson.description }}</p>

    <p
      v-if="mounted && !selected"
      role="status"
      class="warning"
      >{{ t('tutorials.unavailable') }}</p
    >
    <div class="options">
      <nav
        v-if="lesson.layouts.length > 1 || !selected"
        :aria-label="t('tutorials.layout')"
      >
        <a
          v-for="variant in lesson.layouts"
          :key="variant.view"
          :href="mounted ? '?view=' + variant.view : '#guide-' + variant.view"
          :aria-current="mounted && variant === selected ? 'true' : undefined"
          @click="choose($event, variant)"
          >{{ t(`tutorials.${variant.view}`) }}</a
        >
      </nav>
      <strong v-else>{{ t(`tutorials.${selected.view}`) }}</strong>
      <span v-if="selected && mounted">
        {{ selected.view === 'computer' ? t('tutorials.browser') + ' · ' : ''
        }}{{ selected.film ? t('tutorials.silent') : t('tutorials.written') }}
      </span>
      <button
        v-if="mounted && selected"
        type="button"
        class="share"
        @click="copyLink"
      >
        <AppIcon
          name="i-ph-link"
          aria-hidden="true"
        />
        {{ copied ? t('tutorials.copied') : t('tutorials.copy') }}
      </button>
    </div>
    <div role="status">
      <label
        v-if="manualUrl"
        class="manual-copy"
        >{{ t('tutorials.manualCopy') }}
        <input
          type="text"
          readonly
          :value="manualUrl"
          @focus="selectLink"
        />
      </label>
    </div>

    <div
      v-if="!mounted"
      aria-hidden="true"
    >
      <span
        v-for="anchor in initialAnchors"
        :id="anchor"
        :key="anchor"
      />
    </div>
    <section
      v-for="variant in visible"
      :id="'guide-' + variant.view"
      :key="lesson.slug + locale + variant.view"
      :aria-label="t(`tutorials.${variant.view}`)"
    >
      <h2 v-if="!mounted">{{ t(`tutorials.${variant.view}`) }}</h2>
      <p
        v-if="variant.film?.english"
        class="notice"
        >{{ t('tutorials.english') }}</p
      >
      <TutorialGuide
        :title="lesson.title"
        :wide-toolbar="lesson.slug === 'clean-scans' && variant.view === 'computer'"
        :variant="variant"
        :step="selectedStep"
        @step="goToStep"
        @current="current = $event"
      />
      <div class="section-actions">
        <LandingButton
          v-if="!isBrowserTutorialLayout(variant.view)"
          :label="t('home.hero.browseInstallers')"
          :to="localePath('/') + '#installers'"
          icon="i-ph-download"
        />
        <LandingButton
          v-else
          :label="t('home.hero.openInBrowser')"
          to="/app"
          external
          target="_blank"
          rel="noreferrer"
          icon="i-ph-globe"
        />
      </div>
    </section>

    <aside v-if="related">
      {{ t('tutorials.related') }}:
      <NuxtLink :to="localePath('/tutorials/' + related.slug)">{{ related.title }}</NuxtLink>
    </aside>
  </main>
</template>

<script setup lang="ts">
import { useMounted, useTimeoutFn } from '@vueuse/core';
import { isBrowserTutorialLayout } from '~~/shared/tutorials';
import type { ITutorialVariant } from '~/utils/tutorialCatalog';

const { t, locale } = useTypedI18n();
const route = useRoute();
const router = useRouter();
const localePath = useLocalePath();
const { data: page, error } = await useAsyncData(
  () => `tutorial:${locale.value}:${String(route.params.slug)}`,
  async () => (await import('~/utils/tutorialCatalog')).loadTutorialLesson(route.params.slug, locale.value),
);
if (error.value) {
  throw error.value;
}
const lesson = computed(() => {
  if (!page.value) {
    throw createError({ statusCode: 404 });
  }
  return page.value.lesson;
});
const related = computed(() => page.value?.related);
const { canonicalUrl } = useLandingPageSeo({ title: () => lesson.value.title, description: () => lesson.value.description });

const mounted = useMounted();
const preferenceKey = 'tutorial-view';
const initialPreference = ref('');
onMounted(() => {
  try {
    initialPreference.value = localStorage.getItem(preferenceKey) ?? '';
  } catch {
    /* Storage is optional. Explicit links always work. */
  }
});

const selected = computed(() => {
  const variants = lesson.value.layouts;
  const requested = mounted.value ? route.query.view : undefined;
  if (requested !== undefined) {
    return variants.find((v) => v.view === requested);
  }
  return variants.find((v) => v.view === initialPreference.value) ?? variants[0];
});
const visible = computed(() => (!mounted.value ? lesson.value.layouts : selected.value ? [selected.value] : []));
const initialAnchors = computed(() => new Set(lesson.value.layouts.flatMap((variant) => variant.steps.map((step) => step.id))));
const selectedStep = computed(() => (mounted.value ? route.hash.slice(1) : ''));
const current = ref('');
const copied = ref(false);
const manualUrl = ref('');
const { start: resetCopied } = useTimeoutFn(
  () => {
    copied.value = false;
  },
  2000,
  { immediate: false },
);

watch(
  [selected, selectedStep],
  () => {
    current.value = selected.value?.steps.find((s) => s.id === selectedStep.value)?.id ?? '';
    copied.value = false;
    manualUrl.value = '';
  },
  { immediate: true },
);

function choose(event: MouseEvent, variant: ITutorialVariant) {
  if (!mounted.value || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
    return;
  }
  event.preventDefault();
  if (selected.value === variant) {
    return;
  }
  try {
    localStorage.setItem(preferenceKey, variant.view);
  } catch {
    /* Private mode can block storage. */
  }
  const retainStep = selectedStep.value || current.value !== selected.value?.steps[0]?.id;
  const equivalent = retainStep && variant.steps.find((s) => s.id === current.value);
  void router.push({ path: route.path, query: { view: variant.view }, hash: equivalent ? '#' + equivalent.id : '' });
}

function goToStep(id: string) {
  if (selected.value) {
    void router.push({ path: route.path, query: { view: selected.value.view }, hash: '#' + id });
  }
}

async function copyLink() {
  const url = new URL(canonicalUrl.value);
  if (selected.value) {
    url.searchParams.set('view', selected.value.view);
  }
  if (selectedStep.value || current.value !== selected.value?.steps[0]?.id) {
    url.hash = current.value;
  }
  try {
    await navigator.clipboard.writeText(url.href);
    manualUrl.value = '';
    copied.value = true;
    resetCopied();
  } catch {
    manualUrl.value = url.href;
  }
}
function selectLink(event: Event) {
  if (event.target instanceof HTMLInputElement) {
    event.target.select();
  }
}
</script>

<style scoped>
main {
  overflow-wrap: anywhere;
}

.page-title {
  font-size: clamp(1.875rem, 4vw, 2.75rem);
  font-weight: 660;
  max-width: none;
  line-height: 1.12;
}

.page-subtitle {
  color: var(--landing-ink-soft);
  max-width: 74ch;
  font-size: 1.125rem;
}

.options,
nav,
nav a,
.share {
  display: flex;
  align-items: center;
}

.options {
  margin-block: 1.25rem;
  flex-wrap: wrap;
  gap: 0.5rem 1rem;
  color: var(--landing-ink-soft);
}

.options strong {
  color: var(--landing-ink);
}

nav {
  flex-wrap: wrap;
  max-width: 100%;
  border: 1px solid var(--landing-border-strong);
  background: var(--landing-surface);
  padding: 0.2rem;
  border-radius: 0.75rem;
}

nav a,
.share {
  gap: 0.45rem;
  min-height: 2.75rem;
  padding: 0.5rem 0.9rem;
  border-radius: 0.5rem;
  font-weight: 620;
  color: var(--landing-accent);
  cursor: pointer;
}

nav a[aria-current='true'] {
  background: var(--landing-accent);
  color: var(--landing-on-accent);
}

nav a[aria-current='true']::before {
  content: '✓';
}

.share {
  margin-inline-start: auto;
  padding-inline: 0.25rem;
}

a:focus-visible,
button:focus-visible,
input:focus-visible {
  outline: 3px solid var(--landing-accent);
  outline-offset: 3px;
}

section {
  container-type: inline-size;
  scroll-margin-top: 1rem;
}

.section-actions :deep(a) {
  max-width: 100%;
  white-space: normal;
}

.section-actions :deep(a span) {
  white-space: normal;
}

h2 {
  font-size: 1.4rem;
  font-weight: 650;
  margin-bottom: 1rem;
}

.notice,
.warning {
  color: var(--landing-ink-soft);
  margin-block: 1rem;
}

.manual-copy {
  display: grid;
  gap: 0.25rem;
  font-weight: 550;
  margin-bottom: 1rem;
}

.manual-copy input {
  width: 100%;
  min-width: 0;
  padding: 0.65rem;
  border-radius: 0.5rem;
  background: var(--landing-surface);
  border: 1px solid var(--landing-border-strong);
}

aside {
  margin-top: 2rem;
  padding-top: 1.5rem;
  border-top: 1px solid var(--landing-border-strong);
}

aside a {
  color: var(--landing-accent);
  font-weight: 620;
  text-underline-offset: 0.2em;
  text-decoration: underline;
}

@media (width<=30rem) {
  .options {
    gap: 0.25rem 0.75rem;
  }

  nav {
    width: 100%;
  }

  nav a {
    flex: 1 1 7rem;
    justify-content: center;
    padding-inline: 0.45rem;
  }

  .options span,
  .share {
    font-size: 0.93rem;
  }

  .page-subtitle {
    font-size: 1rem;
  }
}
</style>
