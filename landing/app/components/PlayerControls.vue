<template>
  <div class="player-controls">
    <button
      type="button"
      class="player-control"
      :aria-label="playing ? t('home.film.pause') : t('home.film.play')"
      @click="emit('toggle')"
    >
      <AppIcon
        :name="playing ? 'i-ph-pause-fill' : 'i-ph-play-fill'"
        aria-hidden="true"
      />
    </button>
    <span class="clock">{{ formatLessonTime(time) }} / {{ formatLessonTime(duration) }}</span>
    <input
      type="range"
      class="player-control"
      :aria-label="t('home.film.position')"
      :aria-valuetext="formatLessonTime(time)"
      min="0"
      :max="duration"
      step="any"
      :value="time"
      @input="scrub"
    />
    <slot />
  </div>
</template>

<script setup lang="ts">
import { formatLessonTime } from '~/utils/tutorial';

const { playing, time, duration } = defineProps<{
  playing: boolean;
  time: number;
  duration: number;
}>();
const emit = defineEmits<{ toggle: []; seek: [seconds: number] }>();
const { t } = useTypedI18n();

function scrub(event: Event) {
  if (event.target instanceof HTMLInputElement) {
    emit('seek', event.target.valueAsNumber);
  }
}
</script>

<style scoped>
.player-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.55rem;
  min-width: 0;
  min-height: 3.2rem;
  padding: 0.2rem 0.4rem;
  color: var(--landing-ink);
  background: var(--landing-surface);
  box-shadow: 0 1px 0 var(--landing-border-strong);
  border-radius: 0 0 0.7rem 0.7rem;
}

input {
  flex: 1;
  width: 0;
}

.clock {
  font: 500 0.875rem var(--font-mono);
  white-space: nowrap;
}

@media (width<56rem) {
  .player-controls {
    gap: 0.2rem;
    padding: 0;
    min-height: 2.75rem;
  }
}

@media (width<27rem) {
  .player-controls {
    gap: 0;
  }

  .clock {
    font-size: 0.72rem;
  }
}

@media (orientation: landscape) and (width >= 34rem) and (height <= 32rem) {
  .player-controls {
    gap: 0.1rem;
  }

  .clock {
    font-size: 0.72rem;
  }
}

@container (width < 15rem) {
  .player-controls {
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

/* Shared with the lesson player's own buttons and speed list. */
:global(.player-control) {
  cursor: pointer;
  min-height: 2.75rem;
  min-width: 2.75rem;
  accent-color: var(--landing-accent);
  color: inherit;
}

/* Neighbours touch on a phone, so the ring stays inside. */
:global(.player-control:focus-visible) {
  outline-offset: -2px;
}

:global(button.player-control) {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.45rem;
  font-weight: 580;
  border-radius: 0.4rem;
}

:global(button.player-control .iconify) {
  font-size: 1.2rem;
  flex-shrink: 0;
}

:global(button.player-control:hover:not(:disabled)) {
  background: var(--landing-accent-tint);
}

:global(button.player-control:disabled) {
  opacity: 0.4;
  cursor: default;
}

@media (forced-colors: active) {
  :global(button.player-control .iconify) {
    background-color: ButtonText;
    forced-color-adjust: none;
  }

  :global(button.player-control:disabled .iconify) {
    background-color: GrayText;
  }

  :global(button.player-control),
  :global(select.player-control) {
    border: 1px solid ButtonText;
  }
}
</style>
