<template>
  <div class="home-page">
    <header class="home-topbar">
      <div class="home-brand">
        <SiteBrand />

        <span
          class="home-version"
          :class="{ 'home-version-pending': loadingInstallers }"
          >{{ releaseData?.release.tag }}</span
        >
      </div>

      <TutorialsLink />

      <div class="home-actions">
        <LandingButton
          :label="t('home.hero.openInBrowser')"
          :aria-label="t('home.hero.openInBrowser')"
          to="/app"
          target="_blank"
          rel="noreferrer"
          color="neutral"
          variant="ghost"
          size="md"
          icon="i-ph-globe"
          class="home-action-browser"
        />

        <LandingButton
          :label="t('home.hero.chromeExtension')"
          :aria-label="t('home.hero.chromeExtension')"
          :to="CHROME_WEB_STORE_URL"
          target="_blank"
          rel="noreferrer"
          color="neutral"
          variant="ghost"
          size="md"
          icon="i-ph-google-chrome-logo"
          class="home-action-chrome"
        />

        <LandingColorModeButton />

        <LanguageSwitcher />

        <LandingButton
          :to="GITHUB_REPOSITORY_URL"
          target="_blank"
          rel="noreferrer"
          color="neutral"
          variant="ghost"
          size="md"
          icon="i-ph-github-logo"
          square
          :aria-label="t('footer.viewSource')"
        />
      </div>
    </header>

    <main
      class="home-body"
      aria-labelledby="home-title"
    >
      <section class="home-hero">
        <div class="home-hero-intro">
          <h1
            id="home-title"
            class="home-title"
          >
            {{ t('home.hero.title') }}
          </h1>

          <p class="home-lede">
            {{ t('home.hero.lede') }}
          </p>
        </div>

        <div class="home-hero-film">
          <FilmPlayer
            :locale="locale"
            :theme="filmTheme"
            title="EVB Viewer"
            :label="t('home.film.ariaLabel')"
            :play-label="t('home.film.play')"
            :pause-label="t('home.film.pause')"
            :position-label="t('home.film.position')"
          />
          <p class="home-film-caption">
            {{ t('home.film.caption') }}
          </p>
        </div>

        <div
          id="installers"
          class="home-hero-get installer-card installer-card-compact"
        >
          <p
            v-if="browserOnlyWebAppHint"
            class="installer-web-app-hint"
          >
            <a
              href="/app"
              target="_blank"
              rel="noreferrer"
              >{{ browserOnlyWebAppHint }}</a
            >
          </p>
          <div
            v-if="error && !loadingInstallers"
            class="installer-state"
          >
            <p>{{ t('home.installers.error') }}</p>
            <LandingButton
              :label="t('home.installers.retry')"
              color="neutral"
              variant="outline"
              @click="refreshReleaseData"
            />
          </div>

          <div
            v-else-if="loadingInstallers || selectedInstallerTab === 'chrome' || installersForSelectedPlatform.length"
            class="installer-content"
          >
            <span
              v-if="loadingInstallers"
              role="status"
              class="landing-visually-hidden"
              >{{ t('home.installers.loading') }}</span
            >
            <div
              class="installer-platforms"
              :inert="loadingInstallers"
            >
              <LandingButton
                v-for="tab in installerTabs"
                :key="tab"
                :label="installerPlatformLabel(tab)"
                :aria-pressed="selectedInstallerTab === tab"
                size="sm"
                color="neutral"
                :variant="selectedInstallerTab === tab ? 'solid' : 'ghost'"
                class="installer-platform-button"
                @click="selectInstallerTab(tab)"
              />
            </div>

            <div
              class="installer-list"
              :class="{
                'installer-list-mirrored': hasMirrorForSelectedPlatform || (loadingInstallers && selectedInstallerTab !== 'chrome'),
              }"
              :aria-busy="loadingInstallers"
            >
              <template v-if="loadingInstallers && selectedInstallerTab !== 'chrome'">
                <div
                  v-for="row in pendingRowCount"
                  :key="row"
                  aria-hidden="true"
                  class="installer-row installer-placeholder"
                >
                  <span class="installer-item-info"><span /><span /><span /></span>
                </div>
              </template>
              <div
                v-for="installer in installersForSelectedPlatform"
                :key="installer.id"
                class="installer-row"
                :class="{ 'installer-row-recommended': isRecommendedInstaller(installer) }"
              >
                <a
                  class="installer-item"
                  :class="{
                    'installer-item-recommended': isRecommendedInstaller(installer),
                    'installer-item-android': installer.platform === 'android',
                  }"
                  :href="installerDownloadHref(installer)"
                  :download="installer.name"
                  :aria-label="downloadAriaLabel(installer)"
                  @click="trackInstallerDownload(installer, 'github')"
                >
                  <div class="installer-item-info">
                    <div class="installer-item-header">
                      <span class="installer-item-variant">{{ installerLabel(installer) }}</span>
                      <span
                        v-if="isRecommendedInstaller(installer)"
                        class="installer-badge"
                      >
                        {{ t('home.installers.recommended') }}
                      </span>
                    </div>
                    <span class="installer-item-detail">
                      {{ installerDetail(installer) }}
                    </span>
                    <span class="installer-item-meta">
                      {{ installerMeta(installer) }}
                    </span>
                  </div>
                  <span class="installer-item-chip">
                    <AppIcon
                      name="i-ph-download"
                      class="installer-item-icon"
                    />
                  </span>
                </a>
                <template v-if="hasMirrorForSelectedPlatform">
                  <a
                    v-if="installer.mirrorDownloadUrl"
                    class="installer-mirror-cell installer-mirror-link"
                    :href="installer.mirrorDownloadUrl"
                    :aria-label="mirrorDownloadAriaLabel(installer)"
                    @click="trackInstallerDownload(installer, 'mirror')"
                  >
                    {{ t('home.installers.mirror') }}
                  </a>
                  <span
                    v-else
                    class="installer-mirror-cell"
                    aria-hidden="true"
                  />
                </template>
              </div>

              <div
                v-if="selectedInstallerTab === 'chrome'"
                class="installer-row"
              >
                <a
                  class="installer-item installer-item-store"
                  :href="CHROME_WEB_STORE_URL"
                  target="_blank"
                  rel="noreferrer"
                  :aria-label="t('home.installers.chromeStore.ariaLabel')"
                >
                  <div class="installer-item-info">
                    <div class="installer-item-header">
                      <span class="installer-item-variant">{{ t('home.installers.chromeStore.title') }}</span>
                    </div>
                    <span class="installer-item-detail">
                      {{ t('home.installers.chromeStore.detail') }}
                    </span>
                    <span class="installer-item-meta">
                      {{ t('home.installers.chromeStore.meta') }}
                    </span>
                  </div>
                  <span class="installer-item-chip">
                    <AppIcon
                      name="i-ph-google-chrome-logo"
                      class="installer-item-icon"
                    />
                  </span>
                </a>
              </div>

              <div
                v-if="selectedInstallerTab === 'windows'"
                class="installer-row"
              >
                <a
                  class="installer-item installer-item-store"
                  :href="MICROSOFT_STORE_URL"
                  target="_blank"
                  rel="noreferrer"
                  :aria-label="t('home.installers.store.ariaLabel')"
                >
                  <div class="installer-item-info">
                    <div class="installer-item-header">
                      <span class="installer-item-variant">{{ t('home.installers.store.title') }}</span>
                    </div>
                    <span class="installer-item-detail">
                      {{ t('home.installers.store.detail') }}
                    </span>
                    <span class="installer-item-meta">
                      {{ t('home.installers.store.meta') }}
                    </span>
                  </div>
                  <span class="installer-item-chip">
                    <AppIcon
                      name="i-simple-icons-microsoft"
                      class="installer-item-icon"
                    />
                  </span>
                </a>
                <span
                  v-if="hasMirrorForSelectedPlatform"
                  class="installer-mirror-cell"
                  aria-hidden="true"
                />
              </div>
            </div>

            <p class="installer-hint">
              <template v-if="!isMounted">
                <span
                  v-for="platform in installerTabs"
                  :key="platform"
                  :style="{ display: `var(--initial-hint-${platform}, none)` }"
                  >{{ installerPlatformHint(platform) }}</span
                >
              </template>
              <template v-else>{{ installerPlatformHint(selectedInstallerTab) }}</template>
            </p>
            <template v-if="selectedInstallerTab === 'android'">
              <AndroidInstallDetails
                v-for="installer in installersForSelectedPlatform"
                :key="installer.id"
                :installer="installer"
              />
            </template>
          </div>

          <div
            v-else
            class="installer-state"
          >
            <p>{{ t('home.installers.noArtifacts') }}</p>
          </div>

          <details
            class="nightly-downloads"
            @toggle="onNightlyToggle"
          >
            <summary>{{ t('home.installers.nightly.title') }}</summary>
            <p>{{ t('home.installers.nightly.hint') }}</p>
            <p v-if="selectedInstallerTab === 'android'">{{ t('home.installers.nightly.androidHint') }}</p>
            <div aria-live="polite">
              <p v-if="nightlyStatus === 'pending'">{{ t('home.installers.loading') }}</p>
              <template v-else-if="nightlyStatus === 'error'">
                <p>{{ t('home.installers.error') }}</p>
                <button
                  type="button"
                  @click="refreshNightly()"
                  >{{ t('home.installers.retry') }}</button
                >
              </template>
              <template v-else-if="nightlyStatus === 'success' && nightly">
                <ul v-if="nightlyInstallers.length">
                  <li
                    v-for="installer in nightlyInstallers"
                    :key="installer.id"
                  >
                    <a
                      :href="installerDownloadHref(installer)"
                      :download="installer.name"
                      :aria-label="`Nightly: ${downloadAriaLabel(installer)}`"
                    >
                      {{ downloadAriaLabel(installer) }} · {{ formatFileSize(installer.size) }}
                    </a>
                  </li>
                </ul>
                <a
                  :href="nightly.release.htmlUrl"
                  target="_blank"
                  rel="noreferrer"
                >
                  {{ t('home.installers.nightly.all') }} ({{ nightly.release.tag }})
                </a>
              </template>
            </div>
          </details>

          <details
            class="next-downloads"
            @toggle="onNextToggle"
          >
            <summary>{{ t('home.installers.next.title') }}</summary>
            <p>{{ t('home.installers.next.hint') }}</p>
            <div aria-live="polite">
              <p v-if="nextStatus === 'pending'">{{ t('home.installers.loading') }}</p>
              <p v-else-if="nextStatus === 'error' && isNextUnavailable">{{ t('home.installers.next.empty') }}</p>
              <template v-else-if="nextStatus === 'error'">
                <p>{{ t('home.installers.error') }}</p>
                <button
                  type="button"
                  @click="refreshNext()"
                  >{{ t('home.installers.retry') }}</button
                >
              </template>
              <template v-else-if="nextStatus === 'success' && next">
                <ul>
                  <li
                    v-for="installer in nextInstallers"
                    :key="installer.name"
                  >
                    <a
                      :href="toLandingReleaseDownloadHref(installer.browser_download_url, GITHUB_REPOSITORY_URL)"
                      :download="installer.name"
                    >
                      {{ installerPlatformLabel(installer.platform) }} · {{ installerLabel(installer) }} {{ packageLabel(installer) }} ·
                      {{ formatFileSize(installer.size) }}
                    </a>
                  </li>
                </ul>
                <a
                  :href="next.release.htmlUrl"
                  target="_blank"
                  rel="noreferrer"
                >
                  {{ t('home.installers.next.release') }} ({{ next.release.tag }})
                </a>
              </template>
            </div>
          </details>

          <NuxtLink
            class="installer-browse"
            :to="releaseData?.release.htmlUrl ?? `${GITHUB_REPOSITORY_URL}/releases/latest`"
            target="_blank"
            rel="noreferrer"
          >
            {{ t('home.installers.stableRelease') }}
            <AppIcon
              name="i-ph-arrow-right"
              class="installer-browse-icon"
            />
          </NuxtLink>
        </div>
      </section>

      <section
        class="home-section"
        aria-labelledby="features-title"
      >
        <h2
          id="features-title"
          class="home-kicker"
        >
          {{ t('home.features.title') }}
        </h2>
        <div class="home-grid">
          <article
            v-for="feature in features"
            :key="feature.key"
            class="home-card"
          >
            <AppIcon
              class="home-card-icon"
              :name="feature.icon"
            />
            <h3>{{ feature.title }}</h3>
            <p>{{ feature.text }}</p>
          </article>
        </div>
      </section>

      <section
        class="home-section"
        aria-labelledby="audience-title"
      >
        <h2
          id="audience-title"
          class="home-kicker"
        >
          {{ t('home.audience.title') }}
        </h2>
        <div class="home-grid home-grid-four">
          <article
            v-for="audience in audiences"
            :key="audience.key"
            class="home-card"
          >
            <AppIcon
              class="home-card-icon"
              :name="audience.icon"
            />
            <h3>{{ audience.title }}</h3>
            <p>{{ audience.text }}</p>
          </article>
        </div>
      </section>

      <section
        class="home-section"
        aria-labelledby="faq-title"
      >
        <h2
          id="faq-title"
          class="home-kicker"
        >
          {{ t('home.faq.title') }}
        </h2>
        <div class="home-faq">
          <NuxtLink
            class="home-tutorial"
            :to="localePath('/tutorials/extract-pages')"
          >
            <AppIcon
              name="i-ph-play-fill"
              aria-hidden="true"
            />
            {{ t('tutorials.extractPages.title') }}
          </NuxtLink>
          <article
            v-for="item in faq"
            :key="item.key"
            class="home-faq-item"
          >
            <h3>{{ item.question }}</h3>
            <p>{{ item.answer }}</p>
          </article>
        </div>
      </section>
    </main>

    <footer class="home-bottom">
      <span class="home-copyright"><SiteCopyright /> · {{ t('footer.license') }}</span>
      <nav
        class="home-links"
        :aria-label="t('footer.linksLabel')"
      >
        <NuxtLink :to="localePath('/features')">{{ t('footer.features') }}</NuxtLink>
        <NuxtLink :to="localePath('/docs')">{{ t('footer.docs') }}</NuxtLink>
        <NuxtLink :to="localePath('/tutorials')">{{ t('tutorials.title') }}</NuxtLink>
        <NuxtLink :to="localePath('/privacy')">{{ t('footer.privacy') }}</NuxtLink>
        <a
          :href="GITHUB_REPOSITORY_URL"
          target="_blank"
          rel="noreferrer"
          >{{ t('footer.viewSource') }}</a
        >
      </nav>
      <SentryAcknowledgement class="home-footer-acknowledgement" />
    </footer>
  </div>
</template>

<script setup lang="ts">
import { RELEASE_TAG_PATTERN } from '@contracts/releaseChannels.mjs';
import { buildUmamiPayload, parseUsageAnalyticsConfig, sendUsageEvent } from '@usageAnalytics';
import { CHROME_WEB_STORE_URL } from '~/constants/chromeWebStoreUrl';
import { GITHUB_REPOSITORY_URL } from '~/constants/githubRepositoryUrl';
import {
  CLIENT_PROFILE_COOKIE_KEY,
  CLIENT_PROFILE_COOKIE_MAX_AGE_SECONDS,
  resolveInitialClientProfile,
  serializeClientProfileCookie,
} from '~~/shared/clientProfileCookie';
import type { INextReleaseResponse } from '~~/shared/nextRelease';
import { toLandingReleaseDownloadHref } from '~~/shared/releaseDownloadRoute';
import { selectInstallersForPlatform } from '~~/shared/selectInstallersForPlatform';
import SentryAcknowledgement from '~/components/SentryAcknowledgement.vue';
import SiteCopyright from '~/components/SiteCopyright.vue';
import {
  buildClientProfile,
  formatFileSize,
  formatPlatform,
  INSTALLER_PLATFORM_ORDER,
  parseArchitectureHint,
  parsePlatformHint,
  recommendInstaller,
  detectBrowserOnlyPlatform,
  type ILatestReleaseResponse,
  type IReleaseInstaller,
  type TReleaseArch,
  type IUserAgentProfile,
  type TReleasePlatform,
} from '@releaseSelection';

interface INavigatorUADataLike {
  platform?: string;
  getHighEntropyValues?: (hints: string[]) => Promise<{ architecture?: string }>;
}

type TInstallerTab = TReleasePlatform | 'chrome';

const { t, locale } = useTypedI18n();
const localePath = useLocalePath();
const nuxtApp = useNuxtApp();
const runtimeConfig = useRuntimeConfig();
const colorMode = useLandingColorMode();
const requestUrl = useRequestURL();
const browserEntryUrl = new URL('/app', runtimeConfig.public.siteUrl).href;
const isMounted = ref(import.meta.client && !nuxtApp.isHydrating);
const filmTheme = computed(() => {
  const theme = colorMode.value.value;
  return isMounted.value && theme !== 'unknown' ? theme : 'system';
});

const FEATURE_ICONS = [
  {
    key: 'cleanup',
    icon: 'i-ph-broom',
  },
  {
    key: 'ocr',
    icon: 'i-ph-text-t',
  },
  {
    key: 'search',
    icon: 'i-ph-magnifying-glass',
  },
  {
    key: 'annotate',
    icon: 'i-ph-highlighter',
  },
  {
    key: 'pages',
    icon: 'i-ph-files',
  },
  {
    key: 'export',
    icon: 'i-ph-export',
  },
] as const;
const AUDIENCE_ICONS = [
  {
    key: 'archives',
    icon: 'i-ph-archive',
  },
  {
    key: 'scholars',
    icon: 'i-ph-scroll',
  },
  {
    key: 'students',
    icon: 'i-ph-student',
  },
  {
    key: 'personal',
    icon: 'i-ph-books',
  },
] as const;
const FAQ_KEYS = ['free', 'files', 'languages', 'formats', 'browser', 'chromeExtension', 'assistant'] as const;

const features = computed(() =>
  FEATURE_ICONS.map(({ key, icon }) => ({
    key,
    icon,
    title: t(`home.features.items.${key}.title`),
    text: t(`home.features.items.${key}.text`),
  })),
);
const audiences = computed(() =>
  AUDIENCE_ICONS.map(({ key, icon }) => ({
    key,
    icon,
    title: t(`home.audience.items.${key}.title`),
    text: t(`home.audience.items.${key}.text`),
  })),
);
const faq = computed(() =>
  FAQ_KEYS.map((key) => ({
    key,
    question: t(`home.faq.items.${key}.question`),
    answer: t(`home.faq.items.${key}.answer`, { webAppUrl: browserEntryUrl.replace(/^https?:\/\//u, '') }),
  })),
);

const MICROSOFT_STORE_URL = 'https://apps.microsoft.com/detail/9N3MB1WJGX1L';

const clientProfileCookie = useCookie<string | null>(CLIENT_PROFILE_COOKIE_KEY, {
  default: () => null,
  maxAge: CLIENT_PROFILE_COOKIE_MAX_AGE_SECONDS,
  path: '/',
  sameSite: 'lax',
  secure: requestUrl.protocol === 'https:',
});

const clientProfile = useState<IUserAgentProfile>('landing-client-profile', () => ({ platform: 'unknown', arch: 'unknown' }));
const browserOnlyPlatform = computed(() => (isMounted.value ? detectBrowserOnlyPlatform(navigator.userAgent) : null));

const browserOnlyWebAppHint = computed(() => {
  if (browserOnlyPlatform.value === 'ios') {
    return t('home.hero.iosWebApp');
  }
  if (browserOnlyPlatform.value === 'legacy-windows') {
    return t('home.hero.legacyWindowsWebApp');
  }
  return null;
});

const { data: releaseData, error, refresh, status } = await useLandingRelease();

// Nightly is an explicit opt-in: never use its response for Stable downloads or prefetch it on page load.
const {
  data: nightly,
  status: nightlyStatus,
  refresh: refreshNightly,
} = useAsyncData(
  'landing-nightly-downloads',
  () => $fetch<ILatestReleaseResponse>('/api/releases/latest', { query: { channel: 'nightly' }, retry: 0 }),
  { server: false, immediate: false },
);
function onNightlyToggle(event: Event) {
  if (event.currentTarget instanceof HTMLDetailsElement && event.currentTarget.open && nightlyStatus.value === 'idle') {
    void refreshNightly();
  }
}

// EVB Viewer Next is a separate product, also opt-in. Its route never returns Electron releases.
const {
  data: next,
  error: nextError,
  status: nextStatus,
  refresh: refreshNext,
} = useAsyncData('landing-next-downloads', () => $fetch<INextReleaseResponse>('/api/releases/next', { retry: 0 }), {
  server: false,
  immediate: false,
});
const isNextUnavailable = computed(() => nextError.value?.statusCode === 503);
const nextInstallers = computed(() => next.value?.assets.filter((asset) => asset.kind === 'installer') ?? []);
function onNextToggle(event: Event) {
  if (event.currentTarget instanceof HTMLDetailsElement && event.currentTarget.open && nextStatus.value === 'idle') {
    void refreshNext();
  }
}

// Paint only labels before hydration. The live response alone supplies download targets.
const versionKey = 'evb-landing-version';
useHead({
  script: [
    {
      key: 'landing-reload-labels',
      tagPriority: 'critical',
      innerHTML: `(()=>{
      const style=document.documentElement.style;
      const profile=document.cookie.match(/(?:^|;\\s*)${CLIENT_PROFILE_COOKIE_KEY}=(macos|windows|linux|android)-/);
      if(profile) style.setProperty('--initial-hint-'+profile[1],'block');
      try {
        const tag=sessionStorage.getItem('${versionKey}');
        if(tag && ${RELEASE_TAG_PATTERN}.test(tag)) style.setProperty('--initial-version',JSON.stringify(tag));
      } catch {}
    })()`,
    },
  ],
});

if (import.meta.client) {
  watch(
    status,
    (state) => {
      if (state !== 'success' && state !== 'error') {
        return;
      }
      const tag = releaseData.value?.release.tag;
      try {
        if (state === 'success' && tag) {
          sessionStorage.setItem(versionKey, tag);
        } else {
          sessionStorage.removeItem(versionKey);
        }
      } catch {
        // Storage may be disabled. The current response still renders normally.
      }
    },
    { immediate: true },
  );
}

const installers = computed(() => releaseData.value?.assets ?? []);

const selectablePlatforms = computed<TReleasePlatform[]>(() =>
  INSTALLER_PLATFORM_ORDER.filter((platform) => installers.value.some((asset) => asset.platform === platform)),
);

const hasAndroid = computed(() => selectablePlatforms.value.includes('android'));

const pageDescription = computed(() => (hasAndroid.value ? t('home.seo.androidDescription') : t('home.seo.ogDescription')));

const { canonicalUrl, ogImage } = useLandingPageSeo({
  title: () => t('home.seo.title'),
  description: () => pageDescription.value,
  ogTitle: () => t('home.seo.ogTitle'),
});

const loadingInstallers = computed(() => !releaseData.value && (status.value === 'pending' || status.value === 'idle'));
const installerTabs = computed<TInstallerTab[]>(() => {
  const platforms = loadingInstallers.value
    ? INSTALLER_PLATFORM_ORDER.filter((platform) => platform !== 'unknown')
    : selectablePlatforms.value;
  return [...platforms, 'chrome'];
});

const recommendedInstaller = computed<IReleaseInstaller | null>(() => {
  if (!installers.value.length || clientProfile.value.platform === 'unknown') {
    return null;
  }

  return recommendInstaller(installers.value, clientProfile.value);
});

const selectedInstallerTabOverride = ref<TInstallerTab | null>(null);

const selectedInstallerTab = computed<TInstallerTab>(() => {
  if (selectedInstallerTabOverride.value && installerTabs.value.includes(selectedInstallerTabOverride.value)) {
    return selectedInstallerTabOverride.value;
  }

  if (browserOnlyPlatform.value === 'chromeos') {
    return 'chrome';
  }

  if (loadingInstallers.value) {
    return clientProfile.value.platform === 'unknown' ? 'macos' : clientProfile.value.platform;
  }

  const recPlatform = recommendedInstaller.value?.platform ?? 'unknown';
  if (selectablePlatforms.value.includes(recPlatform)) {
    return recPlatform;
  }

  return selectablePlatforms.value[0] ?? 'chrome';
});

// Reserve x64 and ARM64 rows where usual. The Windows Store link is rendered separately.
const pendingRowCount = computed(() => (selectedInstallerTab.value === 'windows' || selectedInstallerTab.value === 'linux' ? 2 : 1));

const installersForSelectedPlatform = computed(() =>
  selectedInstallerTab.value === 'chrome' ? [] : selectInstallersForPlatform(installers.value, selectedInstallerTab.value),
);

const nightlyInstallers = computed(() =>
  selectedInstallerTab.value === 'chrome' ? [] : selectInstallersForPlatform(nightly.value?.assets ?? [], selectedInstallerTab.value),
);

// The mirror column is reserved for the whole list so every download chip lands
// in the same place. Platforms whose assets are all absent from the mirror drop
// the column instead of showing an empty strip.
const hasMirrorForSelectedPlatform = computed(() =>
  installersForSelectedPlatform.value.some((installer) => Boolean(installer.mirrorDownloadUrl)),
);

function installerPlatformHint(platform: TInstallerTab) {
  if (platform === 'macos') {
    return t('home.installers.platformHint.macos');
  }

  if (platform === 'windows') {
    return t('home.installers.platformHint.windows');
  }

  if (platform === 'linux') {
    return t('home.installers.platformHint.linux');
  }

  if (platform === 'android') {
    return t('home.installers.platformHint.android');
  }

  if (platform === 'chrome') {
    return t('home.installers.platformHint.chrome');
  }

  return t('home.installers.platformHint.default');
}

const fallbackReleaseUrl = computed(() => releaseData.value?.release.htmlUrl ?? `${GITHUB_REPOSITORY_URL}/releases`);
const softwareApplicationSchema = computed(() => {
  const latestRelease = releaseData.value?.release;

  return {
    '@context': 'https://schema.org',
    '@type': 'SoftwareApplication',
    name: t('app.title'),
    applicationCategory: 'UtilitiesApplication',
    operatingSystem: hasAndroid.value ? 'Web, Chrome, macOS, Windows, Linux, Android' : 'Web, Chrome, macOS, Windows, Linux',
    description: pageDescription.value,
    url: canonicalUrl.value,
    image: ogImage.value,
    downloadUrl: fallbackReleaseUrl.value,
    author: {
      '@type': 'Person',
      name: 'Eugene Barsky',
    },
    offers: {
      '@type': 'Offer',
      price: '0',
      priceCurrency: 'USD',
    },
    softwareVersion: latestRelease?.tag,
    datePublished: latestRelease?.publishedAt,
  };
});

useHead(() => ({
  script: [
    {
      key: 'software-application-schema',
      type: 'application/ld+json',
      textContent: JSON.stringify(softwareApplicationSchema.value),
    },
  ],
}));

onMounted(async () => {
  isMounted.value = true;
  clientProfile.value = resolveInitialClientProfile({ 'user-agent': navigator.userAgent }, clientProfileCookie.value);
  const detected = await detectClientProfile();
  if (detected.platform !== clientProfile.value.platform || detected.arch !== clientProfile.value.arch) {
    clientProfile.value = detected;
  }
  const serialized = serializeClientProfileCookie(detected);
  if (serialized !== clientProfileCookie.value) {
    clientProfileCookie.value = serialized;
  }
});

async function detectClientProfile(): Promise<IUserAgentProfile> {
  const uaData = (navigator as Navigator & { userAgentData?: INavigatorUADataLike }).userAgentData;

  if (!uaData) {
    return buildClientProfile(navigator.userAgent);
  }

  const hintedPlatform = parsePlatformHint(uaData.platform);
  let hintedArch: TReleaseArch = 'unknown';

  if (typeof uaData.getHighEntropyValues === 'function') {
    try {
      const entropyValues = await uaData.getHighEntropyValues(['architecture']);
      hintedArch = parseArchitectureHint(entropyValues.architecture);
    } catch {
      hintedArch = 'unknown';
    }
  }

  return buildClientProfile(navigator.userAgent, hintedPlatform, hintedArch);
}

function trackInstallerDownload(installer: IReleaseInstaller, source: 'github' | 'mirror') {
  if (typeof window === 'undefined') {
    return;
  }
  const pub = runtimeConfig.public;
  const config = parseUsageAnalyticsConfig({
    enabled: pub.analyticsEnabled,
    endpoint: pub.analyticsEndpoint,
    websiteId: pub.analyticsWebsiteId,
  });
  if (!config) {
    return;
  }

  const payload = buildUmamiPayload({
    websiteId: config.websiteId,
    hostname: window.location.hostname,
    path: window.location.pathname,
    language: navigator.language,
    screen: `${window.screen.width}x${window.screen.height}`,
    name: 'download',
    data: {
      platform: installer.platform,
      arch: installer.arch,
      version: releaseData.value?.release.tag ?? 'unknown',
      source,
    },
  });
  void sendUsageEvent(config.endpoint, payload);
}

function isRecommendedInstaller(installer: IReleaseInstaller) {
  return recommendedInstaller.value?.id === installer.id;
}

function selectInstallerTab(tab: TInstallerTab) {
  selectedInstallerTabOverride.value = tab;
}

function installerPlatformLabel(platform: TInstallerTab): string {
  if (platform === 'macos') {
    return t('features.platforms.macOs');
  }

  if (platform === 'windows') {
    return t('features.platforms.windows');
  }

  if (platform === 'linux') {
    return t('features.platforms.linux');
  }

  if (platform === 'android') {
    return t('features.platforms.android');
  }

  if (platform === 'chrome') {
    return t('features.platforms.chrome');
  }

  return formatPlatform(platform);
}

function installerLabel(installer: Pick<IReleaseInstaller, 'platform' | 'arch' | 'extension'>): string {
  const arch = installer.arch;

  if (installer.platform === 'android') {
    return t('home.hero.downloadFor', { platform: installerPlatformLabel('android') });
  }

  if (installer.platform === 'macos' && arch === 'arm64') {
    return t('home.installers.arch.appleSilicon');
  }

  if (arch === 'x64') {
    return t('home.installers.arch.x64');
  }

  if (arch === 'arm64') {
    return t('home.installers.arch.arm64');
  }

  if (arch === 'universal') {
    return t('home.installers.arch.universal');
  }

  return packageLabel(installer);
}

function packageLabel(installer: Pick<IReleaseInstaller, 'extension'>): string {
  if (installer.extension === 'deb') {
    return t('home.installers.package.deb');
  }

  if (installer.extension === 'dmg') {
    return t('home.installers.package.dmg');
  }

  if (installer.extension === 'exe') {
    return t('home.installers.package.exe');
  }

  return installer.extension.toUpperCase();
}

function installerDetail(installer: IReleaseInstaller): string {
  if (installer.platform === 'android' && installer.arch === 'arm64') {
    return t('home.installers.detail.androidArm64');
  }

  if (installer.platform === 'linux' && installer.extension === 'deb') {
    return t('home.installers.detail.linuxDeb');
  }

  if (installer.platform === 'macos' && installer.arch === 'arm64') {
    return t('home.installers.detail.macosArm64');
  }

  if (installer.platform === 'windows' && installer.arch === 'arm64') {
    return t('home.installers.detail.windowsArm64');
  }

  if (installer.platform === 'windows' && installer.arch === 'x64') {
    return t('home.installers.detail.windowsX64');
  }

  return packageLabel(installer);
}

function installerMeta(installer: IReleaseInstaller): string {
  return t('home.installers.packageSize', {
    package: packageLabel(installer),
    size: formatFileSize(installer.size),
  });
}

function downloadAriaLabel(installer: IReleaseInstaller): string {
  if (installer.platform === 'android') {
    return installerLabel(installer);
  }
  return t('home.hero.downloadInstaller', { installerLabel: `${installerLabel(installer)} ${packageLabel(installer)}` });
}

function installerDownloadHref(installer: IReleaseInstaller): string {
  return toLandingReleaseDownloadHref(installer.downloadUrl, GITHUB_REPOSITORY_URL);
}

function mirrorDownloadAriaLabel(installer: IReleaseInstaller): string {
  return `${t('home.installers.mirror')}: ${downloadAriaLabel(installer)}`;
}

async function refreshReleaseData() {
  await refresh();
}
</script>

<style scoped>
.nightly-downloads,
.next-downloads {
  border-top: 1px solid var(--landing-border);
  margin-top: 1rem;
  padding-top: 0.5rem;
  overflow-wrap: anywhere;
}

.nightly-downloads summary,
.next-downloads summary {
  width: fit-content;
  padding: 0.75rem 0;
  font-weight: 600;
  cursor: pointer;
}

.nightly-downloads p,
.next-downloads p {
  margin: 0.25rem 0 0.5rem;
}

.nightly-downloads ul,
.next-downloads ul {
  margin: 0.25rem 0;
  padding-inline-start: 1.25rem;
}

.nightly-downloads a,
.nightly-downloads button,
.next-downloads a,
.next-downloads button {
  display: inline-block;
  padding-block: 0.5rem;
}

.nightly-downloads a,
.next-downloads a {
  color: var(--landing-accent);
  text-decoration: underline;
  text-underline-offset: 0.2em;
}

/* Narrow windows keep the browser and Chrome actions as icons. */
@media (width < 50rem) {
  .home-action-browser :deep([data-slot='label']) {
    display: none;
  }
}

@media (width < 64rem) {
  .home-action-chrome :deep([data-slot='label']) {
    display: none;
  }
}

.home-page {
  display: flex;
  flex-direction: column;
  min-height: calc(100dvh - 2 * clamp(1rem, 2vw, 1.5rem));
}

.home-body {
  flex: 1;
  padding-bottom: clamp(2.5rem, 5vw, 4rem);
}

/* The film sits beside the copy on wide screens, so the whole recording is visible without scrolling.
   Its height is about 0.67 of its width plus the controls; the column stops growing before the fold. */
.home-hero {
  display: grid;
  grid-template:
    'intro film' auto
    'get film' 1fr / minmax(18rem, 26rem) minmax(0, calc((100vh - 11rem) * 1.45));
  gap: 1.75rem clamp(2rem, 4vw, 3.5rem);
  justify-content: center;
  padding: clamp(1.75rem, 3.5vw, 2.75rem) 0 clamp(2.5rem, 5vw, 4rem);
}

.home-hero-intro {
  grid-area: intro;
}

.home-hero-film {
  grid-area: film;
  min-width: 0;
}

.home-hero-get {
  grid-area: get;
}

.home-title {
  margin: 0;
  font-size: clamp(2.25rem, 3.6vw, 3.25rem);
  line-height: 1.02;
  letter-spacing: -0.03em;
  text-wrap: balance;
}

.home-lede {
  margin: 1.125rem 0 0;
  color: var(--landing-ink-soft);
  font-size: 1.0625rem;
  line-height: 1.55;
}

.home-film-caption {
  margin: 0.625rem 0 0;
  color: var(--landing-muted);
  font-size: 0.8125rem;
  text-align: center;
}

.home-section {
  padding: clamp(2.5rem, 5vw, 4rem) 0 0;
  text-align: center;
}

.home-kicker {
  margin: 0;
  color: var(--landing-muted);
  font-family: var(--font-mono);
  font-size: 0.8125rem;
  font-weight: 500;
  letter-spacing: 0.22em;
  text-transform: uppercase;
}

.home-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 1px;
  margin-top: 1.875rem;
  overflow: hidden;
  border: 1px solid var(--landing-border);
  border-radius: 1rem;
  background: var(--landing-border);
  text-align: left;
}

.home-grid-four {
  grid-template-columns: repeat(4, minmax(0, 1fr));
}

.home-card {
  padding: 1.75rem 1.625rem 1.875rem;
  background: var(--landing-surface);
}

.home-card-icon {
  width: 1.375rem;
  height: 1.375rem;
  color: var(--landing-accent);
}

.home-card h3 {
  margin: 1rem 0 0;
  font-size: 1.0625rem;
  font-weight: 650;
}

.home-card p {
  margin: 0.5rem 0 0;
  color: var(--landing-ink-soft);
  font-size: 0.9375rem;
  line-height: 1.55;
}

.home-faq {
  max-width: 53rem;
  margin: 1.875rem auto 0;
  text-align: left;
}

.home-tutorial {
  display: flex;
  align-items: center;
  gap: 0.65rem;
  font-size: 1.0625rem;
  font-weight: 650;
  text-decoration: underline;
  text-underline-offset: 0.2em;
}

.home-tutorial > span {
  flex: none;
  color: var(--landing-accent);
}

.home-faq-item {
  padding: 1.25rem 0;
  border-bottom: 1px solid var(--landing-border);
}

.home-faq-item h3 {
  margin: 0;
  font-size: 1.0625rem;
  font-weight: 650;
}

.home-faq-item p {
  margin: 0.5rem 0 0;
  color: var(--landing-ink-soft);
  font-size: 0.9375rem;
  line-height: 1.6;
}

.home-links {
  display: flex;
  flex-wrap: wrap;
  gap: 0.25rem 1rem;
  font-family: var(--font-mono);
  font-size: 0.78rem;
  color: var(--landing-muted);
}

.home-links a:hover {
  color: var(--landing-ink);
}

/* The credit hugs its own content so it sits flush against the footer's right
   edge; growing it left a gap between the sentence and the edge. */
.home-footer-acknowledgement {
  flex: 0 1 auto;
  min-width: 0;
}

@media (width <= 64rem) {
  .home-hero {
    grid-template:
      'intro' auto
      'film' auto
      'get' auto / minmax(0, 1fr);
  }

  .home-hero-get {
    width: min(100%, 27.5rem);
  }

  .home-grid-four {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@media (width <= 54rem) {
  .home-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@media (width <= 40rem) {
  .home-grid,
  .home-grid-four {
    grid-template-columns: minmax(0, 1fr);
  }

  .home-bottom {
    align-items: flex-start;
  }

  .home-footer-acknowledgement {
    flex-basis: 100%;
  }
}
</style>
