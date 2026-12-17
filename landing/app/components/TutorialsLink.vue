<template>
  <NuxtLink
    :to="indexPath"
    class="tutorials-link"
  >
    <AppIcon
      :name="onLesson ? 'i-ph-arrow-left' : 'i-ph-play-fill'"
      aria-hidden="true"
    />
    {{ t('tutorials.title') }}
  </NuxtLink>
</template>

<script setup lang="ts">
const { t } = useTypedI18n();
const route = useRoute();
const localePath = useLocalePath();
const indexPath = computed(() => localePath('/tutorials'));
const onLesson = computed(() => route.path.startsWith(indexPath.value + '/'));
</script>

<style scoped>
.tutorials-link {
  display: inline-flex;
  align-items: center;
  gap: 0.45rem;
  min-height: 2.5rem;
  padding-inline: 0.5rem;
  border-radius: 0.375rem;
  font-size: 0.9rem;
  font-weight: 600;
  text-underline-offset: 0.3em;
}

.tutorials-link:hover,
.tutorials-link[aria-current='page'] {
  text-decoration: underline;
}

.tutorials-link:focus-visible {
  outline: 2px solid currentcolor;
}
</style>
