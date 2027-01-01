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
        <BrowserActions />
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

      <TableCard
        :columns="[t('features.platforms.colOs'), t('features.platforms.colArch'), t('features.platforms.colInstallers')]"
        :rows="platformRows"
      />
      <p class="table-note">
        {{ t('features.platforms.unsupportedNote') }}
      </p>
    </section>
  </main>
</template>

<script setup lang="ts">
const { t } = useTypedI18n();
const hasAndroid = useAndroidAvailability();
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
    icon: 'i-ph-export',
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
    cells: [t('features.platforms.web'), t('features.platforms.webArch'), t('features.platforms.webInstallers')],
  },
  {
    id: 'chrome-extension',
    cells: [t('features.platforms.chromeExtension'), t('features.platforms.chromeArch'), t('features.platforms.chromeInstallers')],
  },
  {
    id: 'macos',
    cells: [t('features.platforms.macOs'), t('features.platforms.macArch'), t('features.platforms.macInstallers')],
  },
  {
    id: 'windows',
    cells: [t('features.platforms.windows'), t('features.platforms.winArch'), t('features.platforms.winInstallers')],
  },
  {
    id: 'linux',
    cells: [t('features.platforms.linux'), t('features.platforms.linuxArch'), t('features.platforms.linuxInstallers')],
  },
  ...(hasAndroid.value
    ? [
        {
          id: 'android',
          cells: [t('features.platforms.android'), t('features.platforms.androidArch'), t('features.platforms.androidInstallers')],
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
