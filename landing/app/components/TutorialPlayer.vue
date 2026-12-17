<template>
  <dialog
    ref="stage"
    open
    class="stage"
    :class="{ portrait: phone, native: !mounted, expanded }"
    :aria-label="title"
    @cancel.prevent="expand"
  >
    <span
      v-for="entry in mounted ? steps : []"
      :id="entry.id"
      :key="entry.id"
      aria-hidden="true"
      class="step-target"
    />
    <div class="picture">
      <video
        ref="video"
        :src="film.src + '.mp4'"
        :poster="film.src + '.webp'"
        :width="film.width"
        :height="film.height"
        :aria-label="title"
        :aria-describedby="mounted ? descriptionId : undefined"
        preload="none"
        playsinline
        :controls="!mounted"
        @loadedmetadata="onMetadata"
        @timeupdate="sync"
        @seeked="sync"
        @play="onPlay"
        @pause="playing = false"
        @ended="playing = false"
        @error="emit('error')"
        @click="toggle"
      />
    </div>
    <div
      v-if="mounted"
      :id="descriptionId"
      class="cue"
    >
      <p class="counter">{{ t('tutorials.progress', { current: index + 1, count: steps.length }) }}</p>
      <div class="stack">
        <div
          v-for="(entry, i) in steps"
          :key="entry.id"
          :class="{ reserve: i !== index }"
          :aria-hidden="i !== index"
        >
          <h2>{{ entry.title }}</h2>
          <p class="aside-text">{{ entry.text }}</p>
          <p
            v-if="entry.original"
            class="original"
            >{{ t('tutorials.original') }}: <span lang="en">{{ entry.original }}</span></p
          >
        </div>
      </div>
    </div>
    <div
      v-if="mounted && film.details.length"
      ref="slotBox"
      class="lens"
      :style="{ '--detail-ratio': lensRatio }"
    >
      <p
        ref="hint"
        aria-hidden="true"
        class="hint"
        :class="{ reserve: showDetail || hintHeight > slotHeight }"
        >{{ current?.text }}</p
      >
      <figure
        :class="{ reserve: !showDetail }"
        :aria-hidden="!showDetail"
      >
        <figcaption>{{ t('tutorials.enlarged') }}</figcaption>
        <img
          v-if="requested"
          ref="strip"
          :src="film.src + '.details.webp'"
          alt=""
          hidden
          @load="sync"
        />
        <div class="detail-frame">
          <canvas
            ref="detail"
            aria-hidden="true"
            :style="{ maxWidth: nativeWidth / pixelRatio + 'px' }"
          />
        </div>
      </figure>
    </div>
    <div
      v-if="mounted"
      class="controls"
    >
      <button
        type="button"
        :aria-label="playing ? t('home.film.pause') : t('home.film.play')"
        @click="toggle"
      >
        <AppIcon
          :name="playing ? 'i-ph-pause-fill' : 'i-ph-play-fill'"
          aria-hidden="true"
        />
      </button>
      <span class="clock">{{ formatLessonTime(elapsed) }} / {{ formatLessonTime(film.duration) }}</span>
      <input
        type="range"
        :aria-label="t('home.film.position')"
        :aria-valuetext="formatLessonTime(elapsed)"
        min="0"
        :max="film.duration"
        step="0.1"
        :value="elapsed"
        @input="scrub"
      />
      <select
        :aria-label="t('tutorials.speed')"
        :value="speed"
        @change="changeSpeed"
      >
        <option
          v-for="rate in rates"
          :key="rate"
          :value="rate"
          >{{ rate }}×</option
        >
      </select>
      <button
        type="button"
        :aria-label="expanded ? t('tutorials.collapse') : t('tutorials.expand')"
        @click="expand"
      >
        <AppIcon
          :name="expanded ? 'i-ph-arrows-in' : 'i-ph-arrows-out'"
          aria-hidden="true"
        />
      </button>
    </div>
    <div
      v-if="mounted"
      class="navigation"
    >
      <button
        type="button"
        :disabled="!index"
        :aria-label="t('tutorials.previous')"
        :title="t('tutorials.previous')"
        @click="emit('seek', index - 1)"
      >
        <AppIcon
          name="i-ph-arrow-left"
          aria-hidden="true"
        />
      </button>
      <button
        type="button"
        @click="replay"
      >
        <AppIcon
          name="i-ph-arrow-counter-clockwise"
          aria-hidden="true"
        />
        {{ t('tutorials.replay') }}
      </button>
      <button
        type="button"
        :disabled="index === steps.length - 1"
        :aria-label="t('tutorials.next')"
        :title="t('tutorials.next')"
        @click="emit('seek', index + 1)"
      >
        <AppIcon
          name="i-ph-arrow-right"
          aria-hidden="true"
        />
      </button>
    </div>
  </dialog>
</template>
<script setup lang="ts">
import { useMounted, useElementSize, useDevicePixelRatio } from '@vueuse/core';
import { drawDetail } from '~/utils/tutorialDetail';
import { tutorialFps } from '~~/shared/tutorialGesture';
import { formatLessonTime } from '~/utils/tutorial';
import type { ITutorialStep, TTutorialFilm } from '~/utils/tutorialCatalog';

const props = defineProps<{
  readonly film: TTutorialFilm;
  readonly steps: readonly ITutorialStep[];
  readonly index: number;
  readonly title: string;
  readonly phone: boolean;
}>();
const emit = defineEmits<{ error: []; progress: [i: number]; seek: [i: number] }>();
const { t } = useTypedI18n();
const mounted = useMounted();
const video = useTemplateRef('video');
const detail = useTemplateRef('detail');
const strip = useTemplateRef('strip');
const requested = ref(false);
const nativeWidth = ref(0);
const { pixelRatio } = useDevicePixelRatio();
// Reuse the magnifier space between highlights, but never crop a long translation
// or push the controls around when a new chapter begins.
const { height: hintHeight } = useElementSize(useTemplateRef('hint'));
const { height: slotHeight } = useElementSize(useTemplateRef('slotBox'));
// Reserve the tallest detail once, so changing the highlight doesn't move Play.
const lensRatio = computed(() => Math.min(...props.film.details.map(({ w, h }) => w / h)));
const stage = useTemplateRef('stage');
const descriptionId = useId();
const rates = [0.5, 0.75, 1, 1.25, 1.5, 2];
const speed = ref(1);
const playing = ref(false);
const expanded = ref(false);
const elapsed = ref(0);
const showDetail = ref(false);
const current = computed(() => props.steps[props.index]);
let pending: number | undefined;
let stopAt: number | undefined;
let frame: number | undefined;

function changeSpeed(event: Event) {
  if (event.target instanceof HTMLSelectElement && video.value) {
    speed.value = Number(event.target.value);
    video.value.playbackRate = speed.value;
  }
}
function expand() {
  const el = stage.value;
  if (!el) {
    return;
  }
  el.close();
  expanded.value = !expanded.value;
  if (expanded.value) {
    el.showModal();
  } else {
    el.show();
  }
}

function update(t: number) {
  elapsed.value = t;
  const i = props.steps.findLastIndex((step) => step.start <= t);
  if (i >= 0 && i !== props.index) {
    emit('progress', i);
  }
}
function seek(t: number, bringIntoView = false) {
  const el = video.value;
  if (!el) {
    return;
  }
  requested.value = true;
  el.pause();
  stopAt = undefined;
  showDetail.value = false;
  update(t);
  if (el.readyState === 0) {
    const loading = pending !== undefined;
    pending = t;
    if (!loading) {
      el.preload = 'auto';
      el.load();
    }
  } else {
    el.currentTime = t;
  }
  if (bringIntoView) {
    stage.value?.scrollIntoView({ block: 'nearest', behavior: 'instant' });
  }
}
defineExpose({ seek, hasStarted: () => Boolean(video.value?.readyState) });

function scrub(event: Event) {
  if (event.target instanceof HTMLInputElement) {
    seek(event.target.valueAsNumber);
  }
}
function onMetadata() {
  const el = video.value;
  if (!el) {
    return;
  }
  el.playbackRate = speed.value;
  if (pending !== undefined) {
    el.currentTime = pending;
    pending = undefined;
  }
}

function onPlay() {
  requested.value = true;
  playing.value = true;
}

function play() {
  void video.value?.play().catch((error: unknown) => {
    if (error instanceof DOMException && error.name === 'NotSupportedError') {
      emit('error');
    }
  });
}
function toggle() {
  if (!mounted.value || !video.value) {
    return;
  }
  stopAt = undefined;
  if (video.value.paused) {
    play();
  } else {
    video.value.pause();
  }
}
function replay() {
  seek(current.value?.start ?? 0);
  stopAt = props.steps[props.index + 1]?.start;
  play();
}

// Choose the exact source shot for this video frame. On a slow connection the
// written hint stays in place; never enlarge a compressed video thumbnail.
function paint(t: number) {
  const el = video.value;
  const canvas = detail.value;
  const sheet = strip.value;
  const frameNumber = Math.floor(t * tutorialFps + 0.0001);
  const crop = props.film.details.find(
    (c) => Math.round(c.start * tutorialFps) <= frameNumber && frameNumber < Math.round(c.end * tutorialFps),
  );
  if (!crop || !el || el.readyState < 2 || !canvas || el.seeking || !sheet?.complete || !sheet.naturalWidth) {
    showDetail.value = false;
    return;
  }
  nativeWidth.value = crop.w;
  showDetail.value = drawDetail(canvas, sheet, props.film, crop, frameNumber, props.phone);
}

function sync() {
  const el = video.value;
  if (!el || pending !== undefined || el.seeking) {
    return;
  }
  if (stopAt !== undefined && el.currentTime >= stopAt) {
    seek(Math.max(0, stopAt - 0.05));
    return;
  }
  update(el.currentTime);
  if (!el.requestVideoFrameCallback || el.paused) {
    paint(el.currentTime);
  }
}
function watchFrames() {
  const el = video.value;
  if (!el?.requestVideoFrameCallback) {
    return;
  }
  frame = el.requestVideoFrameCallback((_, data) => {
    if (!el.seeking) {
      paint(data.mediaTime);
      const next = props.steps[props.index + 1];
      if (next && data.mediaTime >= next.start && stopAt === undefined) {
        update(data.mediaTime);
      }
    }
    if (stopAt !== undefined && data.mediaTime >= stopAt) {
      sync();
    }
    watchFrames();
  });
}
onMounted(() => {
  if (video.value?.error) {
    emit('error');
  } else {
    watchFrames();
  }
});
onBeforeUnmount(() => {
  if (frame !== undefined) {
    video.value?.cancelVideoFrameCallback(frame);
  }
  video.value?.pause();
});
</script>
<style scoped>
.stage {
  position: relative;
  inset: auto;
  width: 100%;
  max-width: 100%;
  height: auto;
  max-height: none;
  overflow: visible;
  margin: 0;
  padding: 0;
  color: var(--landing-ink);
  background: none;
  border: 0;
  text-align: start;
}

.stage[open] {
  display: grid;
  align-items: start;
  grid-template-columns: minmax(0, 2fr) minmax(20rem, 1fr);
  grid-template-areas: 'picture cue' 'picture lens' 'picture nav' 'picture .' 'controls .';
  column-gap: clamp(1rem, 3vw, 2rem);
}

.stage:modal {
  position: fixed;
  inset: 0;
  width: 100%;
  height: 100%;
  align-content: safe center;
  background: var(--landing-background);
  padding: clamp(0.5rem, 2vw, 2rem);
  overflow: auto;
}

.picture {
  grid-area: picture;
  min-width: 0;
}

video {
  display: block;
  object-fit: contain;
  width: 100%;
  height: auto;
  max-height: calc(100svh - 6rem);
  background: var(--landing-surface);
  border-radius: 0.7rem 0.7rem 0 0;
}

.cue {
  grid-area: cue;
  padding: 0.75rem 0;
}

.counter,
figcaption {
  font-size: 0.91rem;
  color: var(--landing-accent);
  font-weight: 620;
}

.stack {
  display: grid;
  margin-top: 0.55rem;
}

.stack > div {
  grid-area: 1/1;
}

.step-target {
  position: absolute;
  top: 0;
  left: 0;
  scroll-margin-top: 0.5rem;
}

.aside-text {
  font-size: 1.125rem;
  line-height: 1.45;
  color: var(--landing-ink-soft);
  margin-top: 0.625rem;
}

.reserve {
  visibility: hidden;
}

h2 {
  font-weight: 650;
  line-height: 1.2;
  font-size: clamp(1.45rem, 2.2vw, 1.85rem);
  text-wrap: pretty;
}

.original {
  font-size: 1rem;
  line-height: 1.4;
  margin-top: 0.5rem;
  color: var(--landing-ink-soft);
}

.lens {
  grid-area: lens;
  position: relative;
}

.hint {
  display: none;
}

figure {
  margin: 0;
}

.detail-frame {
  position: relative;
  aspect-ratio: var(--detail-ratio);
  max-height: 12rem;
}

canvas {
  position: absolute;
  inset: 0 auto 0 0;
  width: 100%;
  height: 100%;
  object-fit: contain;
  object-position: left center;
}

.controls,
.navigation {
  display: flex;
  align-items: center;
  color: var(--landing-ink);
  min-width: 0;
}

.controls {
  grid-area: controls;
  flex-wrap: wrap;
  gap: 0.55rem;
  min-height: 3.2rem;
  padding: 0.2rem 0.4rem;
  background: var(--landing-surface);
  box-shadow: 0 1px 0 var(--landing-border-strong);
  border-radius: 0 0 0.7rem 0.7rem;
}

button,
select,
input {
  cursor: pointer;
  min-height: 2.75rem;
  min-width: 2.75rem;
  accent-color: var(--landing-accent);
  color: inherit;
}

button {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.45rem;
  font-weight: 580;
  border-radius: 0.4rem;
}

button :deep(.iconify) {
  font-size: 1.2rem;
  flex-shrink: 0;
}

button:hover:not(:disabled) {
  background: var(--landing-accent-tint);
}

button:disabled {
  opacity: 0.4;
  cursor: default;
}

button:focus-visible,
select:focus-visible,
input:focus-visible {
  outline: 3px solid var(--landing-accent);
  outline-offset: -2px;
}

input {
  flex: 1;
  width: 0;
}

select {
  font-size: 0.9rem;
  text-align: center;
  appearance: none;
  width: 3.5rem;
  font-weight: 650;
}

.clock {
  font: 500 0.875rem var(--font-mono);
  white-space: nowrap;
}

.navigation {
  grid-area: nav;
  margin-block: 0.75rem;
  justify-content: space-between;
  gap: 0.4rem;
  color: var(--landing-accent);
}

.navigation button {
  border: 1px solid var(--landing-border-strong);
  background: var(--landing-surface);
}

.navigation button:nth-child(2) {
  padding: 0.35rem 0.7rem;
  flex: 1;
}

.stage.portrait[open] {
  grid-template-columns: minmax(0, 26rem) minmax(18rem, 27rem);
  justify-content: center;
}

.portrait video {
  max-height: clamp(20rem, 100svh - 9rem, 44rem);
}

@media (width<56rem) {
  .hint {
    display: block;
    position: absolute;
    inset-inline: 0.8rem;
    top: 50%;
    transform: translateY(-50%);
    font-size: 1rem;
    line-height: 1.4;
    color: var(--landing-ink-soft);
  }

  .aside-text {
    display: none;
  }

  .stage[open] {
    grid-template-columns: minmax(0, 1fr);
    grid-template-areas: 'cue' 'picture' 'lens' 'controls' 'nav';
    background: var(--landing-surface);
    border-radius: 0.8rem;
    box-shadow: 0 0 0 1px var(--landing-border);
  }

  .stage.portrait[open] {
    grid-template-areas: 'picture cue' 'lens lens' 'controls controls' 'nav nav';
    grid-template-columns: minmax(0, 44%) minmax(0, 1fr);
    column-gap: 0;
  }

  .portrait video {
    max-height: clamp(11rem, 100svh - 16rem, 24rem);
    border-radius: 0.7rem 0 0;
  }

  video {
    border-radius: 0;
    max-height: clamp(10rem, 100svh - 18rem, 27rem);
  }

  .cue {
    padding: 0.7rem 0.8rem;
  }

  h2 {
    font-size: 1.125rem;
    line-height: 1.4;
  }

  .portrait h2 {
    font-size: 1.05rem;
  }

  .stack {
    margin-top: 0.25rem;
  }

  .controls {
    gap: 0.2rem;
    padding: 0;
    min-height: 2.75rem;
  }

  .navigation {
    margin: 0.4rem 0.55rem 0.55rem;
  }

  figcaption {
    padding: 0.25rem 0.75rem;
    border-top: 1px solid var(--landing-border);
  }

  .detail-frame {
    max-height: clamp(7rem, 21svh, 11rem);
    background: white;
  }

  canvas {
    inset-inline: 0;
    margin-inline: auto;
    object-position: center;
  }
}

@media (width<27rem) {
  .clock {
    font-size: 0.72rem;
  }

  .controls {
    gap: 0;
  }

  h2,
  .portrait h2 {
    font-size: 1rem;
    line-height: 1.375;
  }

  select {
    width: 2.95rem;
    font-size: 0.8rem;
  }

  .navigation button:nth-child(2) {
    padding: 0.25rem 0.35rem;
  }
}

@media (orientation: landscape) and (width >= 34rem) and (height <= 32rem) {
  .stage[open],
  .stage.portrait[open] {
    grid-template-columns: minmax(17rem, 52%) minmax(0, 1fr);
    grid-template-areas: 'picture cue' 'picture lens' 'controls nav';
    column-gap: 0.45rem;
  }

  .cue {
    padding: 0.25rem 0.4rem;
  }

  .counter,
  figcaption {
    font-size: 0.85rem;
  }

  h2,
  .portrait h2 {
    font-size: 1rem;
    line-height: 1.375;
  }

  .stack {
    margin-top: 0.15rem;
  }

  .original {
    margin-top: 0.15rem;
    line-height: 1.35;
  }

  .picture {
    align-self: center;
  }

  figcaption {
    padding: 0.15rem 0.4rem;
  }

  .detail-frame {
    max-height: clamp(5.75rem, 30svh, 8rem);
  }

  video,
  .portrait video {
    max-height: calc(100svh - 4.5rem);
  }

  .controls {
    gap: 0.1rem;
  }

  .clock {
    font-size: 0.72rem;
  }

  .navigation {
    margin: 0 0.35rem 0 0;
    gap: 0.2rem;
    align-self: center;
  }

  .navigation button:nth-child(2) {
    padding: 0.2rem;
    font-size: 0.93rem;
  }
}

@media (width < 34rem) and (height < 32rem) {
  .stage:not(.portrait) .cue {
    padding: 0.3rem 0.6rem;
  }

  .stage:not(.portrait) .original {
    margin-top: 0.15rem;
  }

  .stage:not(.portrait) .picture video {
    max-height: clamp(7.25rem, 100svh - 20.5rem, 13rem);
  }
}

@container (width < 15rem) {
  .stage[open],
  .stage.portrait[open] {
    grid-template-columns: minmax(0, 1fr);
    grid-template-areas: 'cue' 'picture' 'lens' 'controls' 'nav';
  }

  .navigation {
    flex-wrap: wrap;
    margin-inline: 0;
  }

  .navigation button:nth-child(2) {
    flex-basis: 100%;
    flex-wrap: wrap;
  }

  .controls {
    justify-content: space-around;
  }

  .clock {
    white-space: normal;
    text-align: center;
  }

  input {
    flex-basis: 100%;
  }
}

/* The unenhanced native controls need the whole column, too. */
.stage.native[open] {
  display: block;
}

.stage.native[open] .picture video {
  max-height: max(12rem, 100svh - 4rem);
}

@media (forced-colors: active) {
  button :deep(.iconify) {
    background-color: ButtonText;
    forced-color-adjust: none;
  }

  button:disabled :deep(.iconify) {
    background-color: GrayText;
  }

  button,
  select {
    border: 1px solid ButtonText;
  }
}
</style>
