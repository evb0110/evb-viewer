<template>
  <LandingTranslation
    keypath="footer.copyright"
    tag="span"
  >
    <template #author>
      <a
        href="https://evb-stack.com/"
        target="_blank"
        rel="noopener noreferrer"
        class="copyright-author"
        >{{ t('footer.author') }}</a
      >
    </template>
  </LandingTranslation>
</template>

<script setup lang="ts">
const { t } = useTypedI18n();
</script>

<style scoped>
.copyright-author {
  text-decoration: underline;
  text-underline-offset: 0.15em;
}
</style>
