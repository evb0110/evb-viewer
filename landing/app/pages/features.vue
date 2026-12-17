<template>
  <main aria-labelledby="features-title">
    <section class="page-intro">
      <LandingBadge
        :label="t('features.hero.badge')"
        color="primary"
        variant="subtle"
      />
      <h1
        id="features-title"
        class="page-title"
      >
        {{ t('features.hero.title') }}
      </h1>
      <p class="page-subtitle">
        {{ t('features.hero.subtitle') }}
      </p>

      <div class="section-actions">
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
      </div>
    </section>

    <section class="content-section">
      <div class="section-head">
        <h2>{{ t('home.entryPoints.heading') }}</h2>
        <p>{{ t('home.entryPoints.description') }}</p>
      </div>

      <div class="docs-grid">
        <LandingCard
          v-for="entry in entryPointCards"
          :key="entry.id"
          class="doc-card"
        >
          <AppIcon
            :name="entry.icon"
            class="doc-icon"
          />
          <h3>{{ entry.title }}</h3>
          <p>{{ entry.description }}</p>
          <ul class="docs-list entry-point-list">
            <li
              v-for="point in entry.points"
              :key="point.id"
            >
              {{ point.text }}
            </li>
          </ul>
        </LandingCard>
      </div>
    </section>

    <section class="content-section">
      <div class="section-head">
        <h2>{{ t('features.capabilities.heading') }}</h2>
        <p>{{ t('features.capabilities.description') }}</p>
      </div>

      <div class="features-grid">
        <LandingCard
          v-for="feature in featureCards"
          :key="feature.id"
          class="feature-card"
        >
          <AppIcon
            :name="feature.icon"
            class="feature-icon"
          />
          <h3>{{ feature.title }}</h3>
          <p>{{ feature.description }}</p>
        </LandingCard>
      </div>
    </section>

    <section class="content-section">
      <div class="section-head">
        <h2>{{ t('features.workflow.heading') }}</h2>
        <p>{{ t('features.workflow.description') }}</p>
      </div>

      <div class="workflow-grid">
        <LandingCard
          v-for="(step, index) in workflowSteps"
          :key="step.id"
          class="workflow-card"
        >
          <p class="workflow-index">
            {{ String(index + 1).padStart(2, '0') }}
          </p>
          <h3>{{ step.title }}</h3>
          <p>{{ step.body }}</p>
        </LandingCard>
      </div>
    </section>

    <section
      id="system-requirements"
      class="content-section"
    >
      <div class="section-head">
        <h2>{{ t('features.platforms.heading') }}</h2>
        <p>{{ t('features.platforms.description') }}</p>
      </div>

      <LandingCard class="table-card">
        <div class="table-wrap">
          <table class="platform-table">
            <thead>
              <tr>
                <th scope="col">
                  {{ t('features.platforms.colOs') }}
                </th>
                <th scope="col">
                  {{ t('features.platforms.colArch') }}
                </th>
                <th scope="col">
                  {{ t('features.platforms.colInstallers') }}
                </th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="row in platformRows"
                :key="row.id"
              >
                <td>{{ row.os }}</td>
                <td>{{ row.architectures }}</td>
                <td>{{ row.installerTypes }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </LandingCard>
      <p class="table-note">
        {{ t('features.platforms.unsupportedNote') }}
      </p>
    </section>
  </main>
</template>

<script setup lang="ts">
import { CHROME_WEB_STORE_URL } from '~/constants/chromeWebStoreUrl';

const { t } = useTypedI18n();
const hasAndroid = useAndroidAvailability();
const localePath = useLocalePath();
const pageDescription = computed(() => t('features.seo.ogDescription'));

const entryPointCards = computed(() => [
  {
    id: 'web',
    icon: 'i-ph-globe',
    title: t('home.entryPoints.web.title'),
    description: t('home.entryPoints.web.description'),
    points: [
      { id: 'point1', text: t('home.entryPoints.web.point1') },
      { id: 'point2', text: t('home.entryPoints.web.point2') },
      { id: 'point3', text: t('home.entryPoints.web.point3') },
    ],
  },
  {
    id: 'chrome-extension',
    icon: 'i-ph-google-chrome-logo',
    title: t('home.entryPoints.chromeExtension.title'),
    description: t('home.entryPoints.chromeExtension.description'),
    points: [
      { id: 'point1', text: t('home.entryPoints.chromeExtension.point1') },
      { id: 'point2', text: t('home.entryPoints.chromeExtension.point2') },
      { id: 'point3', text: t('home.entryPoints.chromeExtension.point3') },
    ],
  },
  {
    id: 'desktop',
    icon: 'i-ph-download',
    title: t('home.entryPoints.desktop.title'),
    description: t('home.entryPoints.desktop.description'),
    points: [
      { id: 'point1', text: t('home.entryPoints.desktop.point1') },
      { id: 'point2', text: t('home.entryPoints.desktop.point2') },
      { id: 'point3', text: t('home.entryPoints.desktop.point3') },
    ],
  },
]);

const featureCards = computed(() => [
  {
    id: 'pdf-djvu',
    icon: 'i-ph-files',
    title: t('features.cards.pdfDjvu.title'),
    description: t('features.cards.pdfDjvu.description'),
  },
  {
    id: 'ocr',
    icon: 'i-ph-text-aa',
    title: t('features.cards.ocr.title'),
    description: t('features.cards.ocr.description'),
  },
  {
    id: 'annotations',
    icon: 'i-ph-pen-nib',
    title: t('features.cards.annotations.title'),
    description: t('features.cards.annotations.description'),
  },
  {
    id: 'pages',
    icon: 'i-ph-scissors',
    title: t('features.cards.pages.title'),
    description: t('features.cards.pages.description'),
  },
  {
    id: 'workspace',
    icon: 'i-ph-sidebar',
    title: t('features.cards.workspace.title'),
    description: t('features.cards.workspace.description'),
  },
  {
    id: 'exports',
    icon: 'i-ph-folder-open',
    title: t('features.cards.exports.title'),
    description: t('features.cards.exports.description'),
  },
]);

const workflowSteps = computed(() => [
  {
    id: 'load',
    title: t('features.workflow.load.title'),
    body: t('features.workflow.load.body'),
  },
  {
    id: 'review',
    title: t('features.workflow.review.title'),
    body: t('features.workflow.review.body'),
  },
  {
    id: 'edit',
    title: t('features.workflow.edit.title'),
    body: t('features.workflow.edit.body'),
  },
  {
    id: 'export',
    title: t('features.workflow.export.title'),
    body: t('features.workflow.export.body'),
  },
]);

const platformRows = computed(() => [
  {
    id: 'web',
    os: t('features.platforms.web'),
    architectures: t('features.platforms.webArch'),
    installerTypes: t('features.platforms.webInstallers'),
  },
  {
    id: 'chrome-extension',
    os: t('features.platforms.chromeExtension'),
    architectures: t('features.platforms.chromeArch'),
    installerTypes: t('features.platforms.chromeInstallers'),
  },
  {
    id: 'macos',
    os: t('features.platforms.macOs'),
    architectures: t('features.platforms.macArch'),
    installerTypes: t('features.platforms.macInstallers'),
  },
  {
    id: 'windows',
    os: t('features.platforms.windows'),
    architectures: t('features.platforms.winArch'),
    installerTypes: t('features.platforms.winInstallers'),
  },
  {
    id: 'linux',
    os: t('features.platforms.linux'),
    architectures: t('features.platforms.linuxArch'),
    installerTypes: t('features.platforms.linuxInstallers'),
  },
  ...(hasAndroid.value
    ? [
        {
          id: 'android',
          os: t('features.platforms.android'),
          architectures: t('features.platforms.androidArch'),
          installerTypes: t('features.platforms.androidInstallers'),
        },
      ]
    : []),
]);

useLandingPageSeo({
  title: () => t('features.seo.title'),
  description: () => pageDescription.value,
  ogTitle: () => t('features.seo.ogTitle'),
});
</script>
