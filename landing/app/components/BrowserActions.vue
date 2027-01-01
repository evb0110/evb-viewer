<template>
  <LandingButton
    :label="t('home.hero.openInBrowser')"
    to="/app"
    target="_blank"
    rel="noreferrer"
    icon="i-ph-globe"
  />
  <LandingButton
    :label="t('home.hero.chromeExtension')"
    :to="CHROME_WEB_STORE_URL"
    target="_blank"
    rel="noreferrer"
    color="neutral"
    variant="outline"
    icon="i-ph-google-chrome-logo"
  />
  <LandingButton
    :label="t('home.hero.browseInstallers')"
    :to="`${localePath('/')}#installers`"
    color="neutral"
    variant="outline"
    trailing-icon="i-ph-arrow-right"
  />
</template>

<script setup lang="ts">
import { CHROME_WEB_STORE_URL } from '~~/shared/seo';

const { t } = useTypedI18n();
const localePath = useLocalePath();
</script>
