<template>
  <LandingButton
    color="neutral"
    variant="ghost"
    class="landing-color-mode-button"
    :aria-label="isDark ? t('colorMode.switchToLight') : t('colorMode.switchToDark')"
    @click="setPreference(isDark ? 'light' : 'dark')"
  >
    <template #leading>
      <!-- Both glyphs render; the theme class shows one, so the server and the
           first client render agree before the system theme is known. -->
      <AppIcon
        name="i-ph-moon"
        class="landing-color-mode-button__icon landing-color-mode-button__icon--dark"
        data-slot="leadingIcon"
      />
      <AppIcon
        name="i-ph-sun"
        class="landing-color-mode-button__icon landing-color-mode-button__icon--light"
        data-slot="leadingIcon"
      />
    </template>
  </LandingButton>
</template>

<script setup lang="ts">
const { t } = useTypedI18n();
const { value, setPreference } = useLandingColorMode();

const isDark = computed(() => value.value === 'dark');
</script>

<style scoped>
.landing-color-mode-button__icon {
  flex-shrink: 0;
  width: 1.25rem;
  height: 1.25rem;
}

/* The whole selector sits inside :global(); Vue drops whatever follows a
   leading :global(.dark). */
.landing-color-mode-button__icon--dark,
:global(.dark .landing-color-mode-button__icon--light) {
  display: none;
}

:global(.dark .landing-color-mode-button__icon--dark) {
  display: inline-block;
}
</style>
