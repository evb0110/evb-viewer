<template>
  <TutorialPlayer
    v-if="variant.film && !failed"
    :key="variant.film.src"
    ref="player"
    :film="variant.film"
    :title="title"
    :steps="variant.steps"
    :index="index"
    :phone="isPortraitTutorialLayout(variant.view)"
    @error="failed = true"
    @seek="select"
    @progress="activate"
  />
  <p
    v-if="failed"
    role="status"
    >{{ t('tutorials.failed') }}</p
  >
  <span
    class="landing-visually-hidden"
    role="status"
    >{{ announcement }}</span
  >
  <div class="transcript">
    <h2>{{ t('tutorials.steps') }}</h2>
    <ol>
      <li
        v-for="(entry, i) in variant.steps"
        :id="mounted && (!variant.film || failed) ? entry.id : variant.view + '-' + entry.id"
        :key="entry.id"
        :aria-current="mounted && index === i ? 'step' : undefined"
      >
        <h3>
          <button
            v-if="mounted && variant.film && !failed"
            type="button"
            @click="select(i, true)"
          >
            <span>{{ entry.title }}</span>
            <span class="time">{{ formatLessonTime(entry.start) }}</span>
          </button>
          <a
            v-else
            :href="mounted ? '#' + entry.id : '#' + variant.view + '-' + entry.id"
            @click="chooseText($event, i)"
            >{{ entry.title }}</a
          >
        </h3>
        <p>{{ entry.text }}</p>
        <figure v-if="wideToolbar && i === 0">
          <img
            :src="'/films/clean-scans/v2-wide' + (locale === 'ru' ? '-ru' : '') + '.webp'"
            width="628"
            height="206"
            alt=""
            loading="lazy"
          />
          <figcaption>{{ t('tutorials.wide') }}</figcaption>
        </figure>
      </li>
    </ol>
  </div>
</template>

<script setup lang="ts">
import { useMounted } from '@vueuse/core';
import { isPortraitTutorialLayout } from '~~/shared/tutorials';
import { formatLessonTime } from '~/utils/tutorial';
import type { ITutorialVariant } from '~/utils/tutorialCatalog';

const props = defineProps<{
  readonly variant: ITutorialVariant;
  readonly title: string;
  readonly wideToolbar: boolean;
  readonly step: string;
}>();
const emit = defineEmits<{ step: [id: string]; current: [id: string] }>();
const mounted = useMounted();
const { t, locale } = useTypedI18n();
const player = useTemplateRef('player');
const failed = ref(false);
const index = ref(0);
const announcement = ref('');

function activate(i: number) {
  const chapter = props.variant.steps[i];
  if (!chapter) {
    return;
  }
  index.value = i;
  emit('current', chapter.id);
}
function select(i: number, fromTranscript = false) {
  const chapter = props.variant.steps[i];
  if (!chapter) {
    return;
  }
  activate(i);
  announcement.value = t('tutorials.progress', { current: i + 1, count: props.variant.steps.length }) + ': ' + chapter.title;
  player.value?.seek(chapter.start, fromTranscript);
  emit('step', chapter.id);
}
function chooseText(event: MouseEvent, i: number) {
  if (!mounted.value) {
    return;
  }
  event.preventDefault();
  select(i);
}
watch(
  [mounted, () => props.step],
  ([ready, step]) => {
    if (!ready) {
      return;
    }
    const i = Math.max(
      0,
      props.variant.steps.findIndex((s) => s.id === step),
    );
    activate(i);
    if ((step && props.variant.steps[i]?.id === step) || player.value?.hasStarted()) {
      player.value?.seek(props.variant.steps[i]?.start ?? 0);
    }
  },
  { flush: 'post' },
);
</script>

<style scoped>
.transcript {
  max-width: 50rem;
  margin-top: 2rem;
}

h2,
h3 {
  font-weight: 650;
  line-height: 1.25;
}

h2 {
  font-size: 1.45rem;
  margin-bottom: 1rem;
}

ol {
  counter-reset: counter;
}

li {
  display: grid;
  grid-template-columns: 2rem 1fr;
  column-gap: 0.625rem;
  align-items: baseline;
  counter-increment: counter;
  padding: 0.6rem 0 1.2rem;
  border-top: 1px solid var(--landing-border-strong);
  scroll-margin-top: 2rem;
}

li::before {
  content: counter(counter, decimal-leading-zero);
  font: 500 0.85rem var(--font-mono);
  color: var(--landing-ink-soft);
}

li[aria-current='step']::before,
li[aria-current='step'] h3 {
  color: var(--landing-accent);
  text-decoration: underline;
  text-underline-offset: 0.28em;
}

h3 {
  font-size: 1.12rem;
}

button,
a {
  display: flex;
  align-items: center;
  justify-content: space-between;
  min-height: 2.75rem;
  width: 100%;
  gap: 0.75rem;
  text-align: start;
  cursor: pointer;
}

button:hover,
a:hover {
  text-decoration: underline;
  text-underline-offset: 0.2em;
}

button:focus-visible,
a:focus-visible {
  outline: 3px solid var(--landing-accent);
  outline-offset: 3px;
}

.time {
  font: 500 0.85rem var(--font-mono);
  white-space: nowrap;
}

p {
  grid-column: 2;
  color: var(--landing-ink-soft);
  line-height: 1.6;
}

figure {
  grid-column: 2;
  margin-top: 0.75rem;
}

img {
  display: block;
  width: min(100%, 24rem);
  height: auto;
  border-radius: 0.4rem;
  border: 1px solid var(--landing-border-strong);
}

figcaption {
  font-size: 0.95rem;
  color: var(--landing-ink-soft);
  margin-top: 0.35rem;
}

@container (width < 15rem) {
  button {
    flex-direction: column;
    align-items: start;
    gap: 0.25rem;
  }
}
</style>
