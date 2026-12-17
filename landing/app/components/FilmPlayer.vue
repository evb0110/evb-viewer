<template>
  <figure
    v-if="hasPosterVariant"
    class="film"
    :data-theme="theme"
  >
    <div class="film-window">
      <div
        class="film-titlebar"
        aria-hidden="true"
      >
        <span class="film-light film-light-close" />
        <span class="film-light film-light-min" />
        <span class="film-light film-light-max" />
        <span class="film-title">{{ title }}</span>
      </div>
      <div
        class="film-screen"
        :style="{ aspectRatio: `${film.width} / ${film.height}` }"
      >
        <video
          v-if="mounted && variant"
          :key="variant"
          ref="video"
          class="film-video"
          :src="asset(variant, '.mp4')"
          :aria-label="label"
          muted
          playsinline
          loop
          :preload="still ? 'none' : 'metadata'"
          disablepictureinpicture
          @loadedmetadata="onMetadata"
          @playing="showPoster = false"
          @seeked="showPoster = false"
          @play="playing = true"
          @pause="playing = false"
        />
        <!-- The first frame, or the reduced-motion still, until the video starts painting frames. -->
        <picture
          v-if="showPoster && posterUrl"
          class="film-poster-picture"
        >
          <source
            v-if="theme === 'system' && darkPosterUrl"
            media="(prefers-color-scheme: dark)"
            :srcset="darkPosterUrl"
          />
          <img
            class="film-poster"
            :src="posterUrl"
            :width="film.width"
            :height="film.height"
            alt=""
            aria-hidden="true"
            fetchpriority="high"
            decoding="sync"
          />
        </picture>
      </div>
    </div>
    <figcaption class="film-controls">
      <button
        class="film-toggle"
        type="button"
        :aria-label="playing ? pauseLabel : playLabel"
        @click="toggle"
      >
        <AppIcon :name="playing ? 'i-ph-pause-fill' : 'i-ph-play-fill'" />
      </button>
      <div
        class="film-track"
        role="slider"
        tabindex="0"
        :aria-label="positionLabel"
        :aria-valuemin="0"
        :aria-valuemax="Math.round(duration)"
        :aria-valuenow="Math.round(time)"
        @pointerdown="startScrub"
        @pointermove="moveScrub"
        @lostpointercapture="endScrub"
        @keydown.left.prevent="seekTo(time - 1)"
        @keydown.right.prevent="seekTo(time + 1)"
      >
        <div
          class="film-fill"
          :style="{ width: `${(time / Math.max(duration, 0.001)) * 100}%` }"
        />
      </div>
      <span class="film-time">{{ time.toFixed(1) }}s</span>
    </figcaption>
  </figure>
</template>

<script setup lang="ts">
import { useIntersectionObserver, usePreferredReducedMotion, useRafFn } from '@vueuse/core';
import viewerFilm from '~/films/viewer.json';

type TFilmTheme = 'light' | 'dark' | 'system';
type TResolvedFilmTheme = 'light' | 'dark';

interface IFilmIndex {
  fps: number;
  width: number;
  height: number;
  variants: Record<
    string,
    {
      frames: number;
      still: number;
    }
  >;
}

const { locale, theme } = defineProps<{
  locale: string;
  theme: TFilmTheme;
  label: string;
  playLabel: string;
  pauseLabel: string;
  positionLabel: string;
  title: string;
}>();

// Version the images and videos together: /films/ is cached for a day.
function asset(name: string, suffix: string) {
  return `/films/viewer/${name}${suffix}?v=folio2`;
}

const film: IFilmIndex = viewerFilm;
const video = useTemplateRef<HTMLVideoElement>('video');
const reducedMotion = usePreferredReducedMotion();
const mounted = ref(false);
const playing = ref(false);
const showPoster = ref(true);
const time = ref(0);
let manuallyPaused = false;
let waitingToSeek = false;

/** The recording for this locale and theme, else English in the same theme, else any English one. */
function resolveVariant(variantTheme: TResolvedFilmTheme) {
  return [`${locale}-${variantTheme}`, `en-${variantTheme}`, 'en-dark', 'en-light'].find((candidate) => candidate in film.variants) ?? null;
}

const lightVariant = computed(() => resolveVariant('light'));
const darkVariant = computed(() => resolveVariant('dark'));
const hasPosterVariant = computed(() => Boolean(lightVariant.value || darkVariant.value));
const variant = computed(() => resolveVariant(theme === 'dark' ? 'dark' : 'light'));
const duration = computed(() => (variant.value ? (film.variants[variant.value]?.frames ?? 0) / film.fps : 0));
const still = computed(() => mounted.value && reducedMotion.value === 'reduce');
const posterSuffix = computed(() => (still.value ? 'still' : 'poster'));
const lightPosterUrl = computed(() => (lightVariant.value ? asset(lightVariant.value, `-${posterSuffix.value}.jpg`) : ''));
const darkPosterUrl = computed(() => (darkVariant.value ? asset(darkVariant.value, `-${posterSuffix.value}.jpg`) : ''));
const posterUrl = computed(() => (theme === 'dark' ? darkPosterUrl.value : lightPosterUrl.value));

useHead(() => {
  if (theme === 'system') {
    const links: Array<{
      key: string;
      rel: 'preload';
      as: 'image';
      href: string;
      media: string;
      fetchpriority: 'high';
    }> = [];
    if (lightPosterUrl.value) {
      links.push({
        key: 'film-poster-preload-light',
        rel: 'preload',
        as: 'image',
        href: lightPosterUrl.value,
        media: '(prefers-color-scheme: light)',
        fetchpriority: 'high',
      });
    }
    if (darkPosterUrl.value) {
      links.push({
        key: 'film-poster-preload-dark',
        rel: 'preload',
        as: 'image',
        href: darkPosterUrl.value,
        media: '(prefers-color-scheme: dark)',
        fetchpriority: 'high',
      });
    }
    return { link: links };
  }

  return {
    link: posterUrl.value
      ? [
          {
            key: 'film-poster-preload',
            rel: 'preload',
            as: 'image',
            href: posterUrl.value,
            fetchpriority: 'high' as const,
          },
        ]
      : [],
  };
});

function play() {
  void video.value?.play().catch(() => {});
}

function onMetadata() {
  const element = video.value;
  if (element && waitingToSeek) {
    waitingToSeek = false;
    element.currentTime = time.value;
  }
}

function toggle() {
  manuallyPaused = !video.value?.paused;
  if (manuallyPaused) {
    video.value?.pause();
  } else {
    play();
  }
}

function seekTo(seconds: number) {
  const element = video.value;
  if (!element || !duration.value) {
    return;
  }
  time.value = Math.min(duration.value, Math.max(0, seconds));
  // Reduced-motion visitors see the cleaned preview without downloading the film.
  // A first interaction may be a scrub rather than Play.
  if (element.readyState === 0) {
    if (!waitingToSeek) {
      waitingToSeek = true;
      element.preload = 'metadata';
      element.load();
    }
  } else {
    element.currentTime = time.value;
  }
}

// A scrub belongs to the pointer that started it. Capture keeps its moves on the track, and the
// track's own listeners go away with it, so a cancelled or lost pointer leaves nothing behind.
let scrubPointerId: number | null = null;

function seekFromPointer(event: PointerEvent) {
  if (!(event.currentTarget instanceof HTMLElement)) {
    return;
  }
  const rect = event.currentTarget.getBoundingClientRect();
  seekTo(Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width)) * duration.value);
}

function startScrub(event: PointerEvent) {
  if (!(event.currentTarget instanceof HTMLElement)) {
    return;
  }
  scrubPointerId = event.pointerId;
  event.currentTarget.setPointerCapture(event.pointerId);
  seekFromPointer(event);
}

function moveScrub(event: PointerEvent) {
  if (event.pointerId === scrubPointerId) {
    seekFromPointer(event);
  }
}

function endScrub() {
  scrubPointerId = null;
}

// timeupdate fires only a few times a second; follow the playhead every frame instead.
const { pause: pausePlayhead, resume: resumePlayhead } = useRafFn(
  () => {
    if (video.value && playing.value) {
      time.value = video.value.currentTime;
    }
  },
  { immediate: false },
);

watch(playing, (isPlaying) => {
  if (isPlaying) {
    resumePlayhead();
  } else {
    pausePlayhead();
  }
});

// Another locale or theme loads another recording; its poster shows until it plays.
watch(variant, () => {
  playing.value = false;
  showPoster.value = true;
  time.value = 0;
  waitingToSeek = false;
});

watch(still, (reduce) => {
  if (reduce) {
    video.value?.pause();
  }
});

// Plays only while on screen.
useIntersectionObserver(video, ([entry]) => {
  const visible = Boolean(entry?.isIntersecting);
  const element = video.value;
  if (!element) {
    return;
  }
  if (!visible) {
    element.pause();
  } else if (!still.value && !manuallyPaused) {
    play();
  }
});

onMounted(() => {
  // The color mode and the reduced-motion preference are known only in the browser.
  mounted.value = true;
});
</script>

<style scoped>
.film {
  margin: 0;
}

/* The window frame follows the recording's theme, keyed on the color-mode class like the poster. */
.film-window {
  overflow: hidden;
  border: 1px solid var(--landing-border-strong);
  border-radius: 0.75rem;
  background: #fff;
  box-shadow:
    0 1px 2px rgb(28 26 22 / 8%),
    0 24px 60px -18px rgb(28 26 22 / 38%);
}

.film-titlebar {
  position: relative;
  display: flex;
  align-items: center;
  gap: 0.5rem;
  height: 2.1rem;
  padding: 0 0.875rem;
  border-bottom: 1px solid rgb(24 24 27 / 10%);
  background: #eceef0;
}

.film-light {
  width: 0.75rem;
  height: 0.75rem;
  border-radius: 50%;
}

.film-light-close {
  background: #ff5f57;
}

.film-light-min {
  background: #febc2e;
}

.film-light-max {
  background: #28c840;
}

.film-title {
  position: absolute;
  left: 50%;
  color: #52525b;
  font-size: 0.75rem;
  font-weight: 600;
  transform: translateX(-50%);
}

.film-screen {
  position: relative;
  width: 100%;
  background: #fff;
}

:global(html.dark) .film-window,
:global(html.dark) .film-screen,
.film[data-theme='dark'] .film-window,
.film[data-theme='dark'] .film-screen {
  background: #18181b;
}

:global(html.dark) .film-titlebar,
.film[data-theme='dark'] .film-titlebar {
  border-bottom-color: rgb(255 255 255 / 6%);
  background: #232326;
}

:global(html.dark) .film-title,
.film[data-theme='dark'] .film-title {
  color: #a1a1aa;
}

@media (prefers-color-scheme: dark) {
  .film[data-theme='system'] .film-window,
  .film[data-theme='system'] .film-screen {
    background: #18181b;
  }

  .film[data-theme='system'] .film-titlebar {
    border-bottom-color: rgb(255 255 255 / 6%);
    background: #232326;
  }

  .film[data-theme='system'] .film-title {
    color: #a1a1aa;
  }
}

.film-video,
.film-poster-picture {
  position: absolute;
  inset: 0;
  display: block;
  width: 100%;
  height: 100%;
}

.film-poster {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.film-controls {
  display: flex;
  align-items: center;
  gap: 0.875rem;
  margin-top: 0.875rem;
  padding: 0 0.25rem;
}

.film-toggle {
  display: grid;
  flex: none;
  place-items: center;
  width: 1.875rem;
  height: 1.875rem;
  border-radius: 0.5rem;
  color: var(--landing-ink);
  cursor: pointer;
}

.film-toggle:hover,
.film-toggle:focus-visible {
  background: var(--landing-surface-strong);
}

.film-track {
  position: relative;
  flex: 1;
  height: 0.25rem;
  overflow: hidden;
  border-radius: 0.125rem;
  background: var(--landing-border);
  cursor: pointer;

  /* Horizontal drags scrub; a vertical drag pans the page and ends the scrub through pointercancel. */
  touch-action: pan-y;
}

.film-fill {
  height: 100%;
  background: var(--landing-accent);
}

.film-time {
  min-width: 2.75rem;
  color: var(--landing-muted);
  font-family: var(--font-mono);
  font-size: 0.75rem;
  text-align: right;
}
</style>
