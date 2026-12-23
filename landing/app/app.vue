<template>
  <div class="landing-root">
    <div
      class="landing-page-container landing-container"
      :class="{ 'landing-container-wide': isHomeRoute }"
    >
      <SiteHeader v-if="showSiteHeader" />
      <NuxtPage />
      <SiteFooter v-if="showSiteFooter" />
    </div>
  </div>
</template>

<script setup lang="ts">
import { normalizeSiteUrl, SEO_IMAGE_HEIGHT, SEO_IMAGE_PATH, SEO_IMAGE_WIDTH } from '~~/shared/seo';
import SiteFooter from '~/components/SiteFooter.vue';
import SiteHeader from '~/components/SiteHeader.vue';
import { parseLocalizedRouteName } from '~~/shared/localeRoutes';

const { t, locale } = useTypedI18n();
const route = useRoute();
const runtimeConfig = useRuntimeConfig();

const siteUrl = computed(() => normalizeSiteUrl(runtimeConfig.public.siteUrl));
const ogImage = computed(() => `${siteUrl.value}${SEO_IMAGE_PATH}`);
const isHomeRoute = computed(() => route.path === '/' || parseLocalizedRouteName(route.name)?.baseName === 'index');
const showSiteHeader = computed(() => !isHomeRoute.value);
const showSiteFooter = computed(() => !isHomeRoute.value);

const websiteSchema = computed(() =>
  JSON.stringify({
    '@context': 'https://schema.org',
    '@type': 'WebSite',
    name: t('app.title'),
    description: t('app.description'),
    url: siteUrl.value,
    inLanguage: locale.value,
  }),
);

const localeHead = useLocaleHead();
const fontPreloadLinks = computed(() => {
  const fonts = ['/fonts/space-grotesk-latin.woff2', '/fonts/ibm-plex-mono-400-latin.woff2', '/fonts/ibm-plex-mono-500-latin.woff2'];

  if (locale.value === 'ru') {
    fonts.push('/fonts/ibm-plex-mono-400-cyrillic.woff2', '/fonts/ibm-plex-mono-500-cyrillic.woff2');
  } else if (locale.value !== 'en') {
    fonts.push('/fonts/space-grotesk-latin-ext.woff2');
  }

  return fonts.map((href) => ({
    rel: 'preload' as const,
    href,
    as: 'font' as const,
    type: 'font/woff2',
    crossorigin: 'anonymous' as const,
    fetchpriority: 'high' as const,
  }));
});

useLandingColorMode();

useHead(() => ({
  htmlAttrs: { ...localeHead.value.htmlAttrs },
  meta: [
    {
      name: 'viewport',
      content: 'width=device-width, initial-scale=1',
    },
    {
      name: 'theme-color',
      content: '#ffffff',
      media: '(prefers-color-scheme: light)',
    },
    {
      name: 'theme-color',
      content: '#1a1a1a',
      media: '(prefers-color-scheme: dark)',
    },
    ...localeHead.value.meta,
  ],
  link: [
    {
      rel: 'icon',
      type: 'image/x-icon',
      sizes: '48x48',
      href: '/favicon.ico?v=6',
    },
    {
      rel: 'icon',
      type: 'image/png',
      sizes: '16x16',
      href: '/favicon-16x16.png?v=6',
    },
    {
      rel: 'icon',
      type: 'image/png',
      sizes: '32x32',
      href: '/favicon-32x32.png?v=6',
    },
    {
      rel: 'icon',
      type: 'image/svg+xml',
      href: '/favicon.svg?v=6',
    },
    {
      rel: 'apple-touch-icon',
      sizes: '180x180',
      href: '/apple-touch-icon.png?v=6',
    },
    { rel: 'manifest', href: '/site.webmanifest' },
    ...fontPreloadLinks.value,
    ...localeHead.value.link,
  ],
  script: [
    // Sets the theme class before first paint (see useLandingColorMode).
    { key: 'landing-theme', innerHTML: LANDING_THEME_BOOT_SCRIPT, tagPriority: 'critical' },
    {
      key: 'website-schema',
      type: 'application/ld+json',
      textContent: websiteSchema.value,
    },
  ],
}));

useSeoMeta({
  titleTemplate: (chunk) => {
    const brand = t('app.title');
    if (!chunk) {
      return brand;
    }
    return chunk.includes(brand) ? chunk : `${chunk} · ${brand}`;
  },
  description: () => t('app.description'),
  robots: 'index, follow, max-image-preview:large, max-snippet:-1, max-video-preview:-1',
  ogTitle: () => t('app.title'),
  ogDescription: () => t('app.description'),
  ogImage: () => ogImage.value,
  ogImageType: 'image/png',
  ogImageWidth: SEO_IMAGE_WIDTH,
  ogImageHeight: SEO_IMAGE_HEIGHT,
  ogImageAlt: () => t('app.title'),
  ogSiteName: () => t('app.title'),
  ogType: 'website',
  twitterTitle: () => t('app.title'),
  twitterDescription: () => t('app.description'),
  twitterImage: () => ogImage.value,
  twitterImageAlt: () => t('app.title'),
  twitterCard: 'summary_large_image',
});
</script>
