<template>
  <NuxtLink
    class="brand-link"
    :to="localePath('/')"
  >
    <img
      src="/favicon.svg?v=6"
      width="36"
      height="36"
      alt=""
    />
    <span class="brand-name">EVB Viewer</span>
  </NuxtLink>
</template>

<script setup lang="ts">
const localePath = useLocalePath();
</script>
