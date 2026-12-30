<template>
  <main aria-labelledby="docs-title">
    <section class="page-intro">
      <LandingBadge
        :label="t('header.nav.docs')"
        color="primary"
        variant="subtle"
      />
      <h1
        id="docs-title"
        class="page-title"
      >
        {{ t('docs.hero.title') }}
      </h1>
      <p class="page-subtitle">
        {{ t('docs.hero.subtitle') }}
      </p>

      <div class="section-actions">
        <LandingButton
          :label="t('tutorials.title')"
          :to="localePath('/tutorials')"
          color="neutral"
          variant="outline"
          icon="i-ph-play-fill"
        />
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
        <h2>{{ t('home.explore.heading') }}</h2>
        <p>{{ t('home.explore.description') }}</p>
      </div>

      <div class="docs-grid">
        <LandingCard
          v-for="entry in guideCards"
          :key="entry.id"
          class="doc-card"
        >
          <AppIcon
            :name="entry.icon"
            class="doc-icon"
          />
          <h3>{{ entry.title }}</h3>
          <p>{{ entry.description }}</p>
          <LandingButton
            :label="t('docs.guideCardAction')"
            color="neutral"
            variant="outline"
            trailing-icon="i-ph-arrow-right"
            @click="scrollToBookmark(entry.id)"
          />
        </LandingCard>
      </div>
    </section>

    <div class="docs-layout">
      <aside class="docs-bookmark-column">
        <LandingCard class="docs-bookmark-card">
          <p class="bookmark-title">
            {{ t('docs.bookmarks.title') }}
          </p>
          <nav class="bookmark-nav">
            <button
              v-for="entry in bookmarks"
              :key="entry.id"
              type="button"
              class="bookmark-link"
              @click="scrollToBookmark(entry.id)"
            >
              {{ entry.title }}
            </button>
          </nav>
        </LandingCard>
      </aside>

      <div class="docs-main">
        <section
          id="browser-quickstart"
          class="docs-section"
        >
          <h2>{{ t('docs.browserQuickstart.heading') }}</h2>
          <p>{{ t('docs.browserQuickstart.intro') }}</p>
          <ul class="docs-list">
            <li>{{ t('docs.browserQuickstart.li1') }}</li>
            <li>{{ t('docs.browserQuickstart.li2') }}</li>
            <li>{{ t('docs.browserQuickstart.li3') }}</li>
            <li>{{ t('docs.browserQuickstart.li4') }}</li>
          </ul>
        </section>

        <section
          id="chrome-extension"
          class="docs-section"
        >
          <h2>{{ t('docs.chromeExtension.heading') }}</h2>
          <p>{{ t('docs.chromeExtension.intro') }}</p>
          <ul class="docs-list">
            <li>{{ t('docs.chromeExtension.li1') }}</li>
            <li>{{ t('docs.chromeExtension.li2') }}</li>
            <li>{{ t('docs.chromeExtension.li3') }}</li>
            <LandingTranslation
              keypath="docs.chromeExtension.li4"
              tag="li"
            >
              <template #extensionsUrl><code>chrome://extensions</code></template>
              <template #allowFileUrls
                ><code>{{ t('docs.chromeExtension.allowFileUrlsLabel') }}</code></template
              >
              <template #allowIncognito
                ><code>{{ t('docs.chromeExtension.allowIncognitoLabel') }}</code></template
              >
            </LandingTranslation>
          </ul>
          <div class="section-actions">
            <LandingButton
              :label="t('docs.chromeExtension.action')"
              class="docs-wrapping-action"
              :to="CHROME_WEB_STORE_URL"
              target="_blank"
              rel="noreferrer"
              color="neutral"
              variant="outline"
              icon="i-ph-google-chrome-logo"
            />
          </div>
        </section>

        <section
          id="workspace-overview"
          class="docs-section"
        >
          <h2>{{ t('docs.workspace.heading') }}</h2>
          <p>
            {{ t('docs.workspace.intro') }}
          </p>
          <ul class="docs-list">
            <li>{{ t('docs.workspace.li1') }}</li>
            <li>{{ t('docs.workspace.li2') }}</li>
            <li>{{ t('docs.workspace.li3') }}</li>
            <li>{{ t('docs.workspace.li4') }}</li>
            <li>{{ t('docs.workspace.bookmarksDrag') }}</li>
            <li>{{ t('docs.workspace.li5') }}</li>
          </ul>
        </section>

        <section
          id="pages-panel"
          class="docs-section"
        >
          <h2>{{ t('docs.pagesPanel.heading') }}</h2>
          <ul class="docs-list">
            <li>{{ t('docs.pagesPanel.li1') }}</li>
            <LandingTranslation
              keypath="docs.pagesPanel.li2"
              tag="li"
            >
              <template #shift><code>Shift</code></template>
              <template #cmdCtrl><code>Cmd/Ctrl</code></template>
            </LandingTranslation>
            <li>{{ t('docs.pagesPanel.li3') }}</li>
            <li>{{ t('docs.pagesPanel.li4') }}</li>
            <li>{{ t('docs.pagesPanel.li5') }}</li>
            <li>{{ t('docs.pagesPanel.li6') }}</li>
            <li>{{ t('docs.pagesPanel.li7') }}</li>
          </ul>
        </section>

        <section
          id="unsigned-installation"
          class="docs-section"
        >
          <h2>{{ t('docs.unsigned.heading') }}</h2>
          <p>
            {{ t('docs.unsigned.intro') }}
          </p>
          <ul class="docs-list">
            <LandingTranslation
              keypath="docs.unsigned.li1"
              tag="li"
            >
              <template #repo><code>evb0110/evb-viewer</code></template>
            </LandingTranslation>
            <li>{{ t('docs.unsigned.li2') }}</li>
          </ul>
          <p
            ><strong>{{ t('docs.unsigned.macosHeading') }}</strong></p
          >
          <ul class="docs-list">
            <li>{{ t('docs.unsigned.macosLi1') }}</li>
            <li>{{ t('docs.unsigned.macosLi2') }}</li>
          </ul>
          <p
            ><strong>{{ t('docs.unsigned.windowsHeading') }}</strong></p
          >
          <ul class="docs-list">
            <li>{{ t('docs.unsigned.windowsLi1') }}</li>
            <LandingTranslation
              keypath="docs.unsigned.windowsLi2"
              tag="li"
            >
              <template #moreInfo><code>More info</code></template>
              <template #runAnyway><code>Run anyway</code></template>
            </LandingTranslation>
            <li>{{ t('docs.unsigned.windowsLi3') }}</li>
          </ul>
          <p
            ><strong>{{ t('docs.unsigned.linuxHeading') }}</strong></p
          >
          <ul class="docs-list">
            <li>{{ t('docs.unsigned.linuxLi1') }}</li>
            <LandingTranslation
              keypath="docs.unsigned.linuxLi2"
              tag="li"
            >
              <template #command><code>sudo apt install ./EVB-Viewer-&lt;version&gt;-&lt;arch&gt;.deb</code></template>
            </LandingTranslation>
            <li>{{ t('docs.unsigned.linuxLi3') }}</li>
          </ul>
        </section>

        <section
          v-if="hasAndroid"
          id="android-installation"
          class="docs-section"
        >
          <h2>{{ t('docs.unsigned.androidHeading') }}</h2>
          <ul class="docs-list">
            <li>{{ t('docs.unsigned.androidSource') }}</li>
            <LandingTranslation
              keypath="docs.unsigned.androidVerify"
              tag="li"
            >
              <template #command><code>apksigner verify --print-certs EVB-Viewer-*-android-arm64.apk</code></template>
            </LandingTranslation>
            <li>{{ t('docs.unsigned.androidInstall') }}</li>
            <li>{{ t('docs.unsigned.androidUpdates') }}</li>
            <li>{{ t('docs.unsigned.androidOcr') }}</li>
          </ul>
        </section>

        <section
          id="open-and-combine"
          class="docs-section"
        >
          <h2>{{ t('docs.openCombine.heading') }}</h2>
          <LandingTranslation
            keypath="docs.openCombine.intro"
            tag="p"
          >
            <template #menuPath
              ><code>{{ t('docs.commands.openFile') }}</code></template
            >
          </LandingTranslation>
          <ul class="docs-list">
            <li>{{ t('docs.openCombine.li1') }}</li>
            <li>{{ t('docs.openCombine.li2') }}</li>
            <LandingTranslation
              keypath="docs.openCombine.li3"
              tag="li"
            >
              <template #example><code>combined-….pdf</code></template>
            </LandingTranslation>
            <li>{{ t('docs.openCombine.li4') }}</li>
            <LandingTranslation
              keypath="docs.openCombine.li5"
              tag="li"
            >
              <template #openRecent
                ><code>{{ t('docs.commands.openRecent') }}</code></template
              >
            </LandingTranslation>
            <LandingTranslation
              keypath="docs.openCombine.convertIntro"
              tag="li"
            >
              <template #menuPath
                ><code>{{ t('docs.commands.convertToPdf') }}</code></template
              >
            </LandingTranslation>
          </ul>
        </section>

        <section
          id="tabs-and-splits"
          class="docs-section"
        >
          <h2>{{ t('docs.tabsSplits.heading') }}</h2>
          <p>
            {{ t('docs.tabsSplits.intro') }}
          </p>
          <ul class="docs-list">
            <li>{{ t('docs.tabsSplits.li1') }}</li>
            <li>{{ t('docs.tabsSplits.li2') }}</li>
            <li>{{ t('docs.tabsSplits.li3') }}</li>
            <li>{{ t('docs.tabsSplits.li4') }}</li>
          </ul>
        </section>

        <section
          id="annotations-notes"
          class="docs-section"
        >
          <h2>{{ t('docs.annotations.heading') }}</h2>
          <p>
            {{ t('docs.annotations.intro') }}
          </p>
          <ul class="docs-list">
            <li>{{ t('docs.annotations.li1') }}</li>
            <li>{{ t('docs.annotations.li2') }}</li>
            <li>{{ t('docs.annotations.li3') }}</li>
            <li>{{ t('docs.annotations.li4') }}</li>
            <li>{{ t('docs.annotations.li5') }}</li>
          </ul>
        </section>

        <section
          id="ocr-export"
          class="docs-section"
        >
          <h2>{{ t('docs.ocrExport.heading') }}</h2>
          <p>
            {{ t('docs.ocrExport.intro') }}
          </p>
          <ul class="docs-list">
            <li>{{ t('docs.ocrExport.li1') }}</li>
            <li>{{ t('docs.ocrExport.li2') }}</li>
            <li>{{ t('docs.ocrExport.li3') }}</li>
            <li>{{ t('docs.ocrExport.li4') }}</li>
            <LandingTranslation
              keypath="docs.ocrExport.li5"
              tag="li"
            >
              <template #command
                ><code>{{ t('docs.commands.exportDocx') }}</code></template
              >
            </LandingTranslation>
            <LandingTranslation
              keypath="docs.ocrExport.li6"
              tag="li"
            >
              <template #exportImages
                ><code>{{ t('docs.commands.exportImages') }}</code></template
              >
              <template #exportTiff
                ><code>{{ t('docs.commands.exportMultiPageTiff') }}</code></template
              >
            </LandingTranslation>
            <LandingTranslation
              keypath="docs.ocrExport.li7"
              tag="li"
            >
              <template #captureRegion
                ><code>{{ t('docs.commands.captureRegion') }}</code></template
              >
              <template #esc><code>Esc</code></template>
            </LandingTranslation>
          </ul>
        </section>

        <section
          id="menus-shortcuts"
          class="docs-section"
        >
          <h2>{{ t('docs.menusShortcuts.heading') }}</h2>
          <LandingCard class="table-card">
            <div class="table-wrap">
              <table class="platform-table">
                <thead>
                  <tr>
                    <th scope="col">
                      {{ t('docs.menusShortcuts.menuCol') }}
                    </th>
                    <th scope="col">
                      {{ t('docs.menusShortcuts.menuActionsCol') }}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <tr
                    v-for="row in menuMap"
                    :key="row.id"
                  >
                    <td>{{ row.menu }}</td>
                    <td>{{ row.actions }}</td>
                  </tr>
                </tbody>
              </table>
            </div>
          </LandingCard>
          <LandingCard class="table-card">
            <div class="table-wrap">
              <table class="platform-table">
                <thead>
                  <tr>
                    <th scope="col">
                      {{ t('docs.menusShortcuts.actionCol') }}
                    </th>
                    <th scope="col">
                      {{ t('docs.menusShortcuts.shortcutCol') }}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <tr
                    v-for="shortcut in shortcuts"
                    :key="shortcut.id"
                  >
                    <td>{{ shortcut.action }}</td>
                    <td>{{ shortcut.keys }}</td>
                  </tr>
                </tbody>
              </table>
            </div>
          </LandingCard>
          <p>
            {{ t('docs.menusShortcuts.contextMenuNote') }}
          </p>
          <p>
            {{ t('docs.menusShortcuts.repoNote') }}
          </p>
        </section>

        <section
          id="accessibility"
          class="docs-section"
        >
          <h2>{{ t('docs.accessibility.heading') }}</h2>
          <p>{{ t('docs.accessibility.intro') }}</p>
          <ul class="docs-list">
            <li>{{ t('docs.accessibility.li1') }}</li>
            <li>{{ t('docs.accessibility.li2') }}</li>
            <li>{{ t('docs.accessibility.li3') }}</li>
          </ul>
        </section>

        <section
          id="license"
          class="docs-section"
        >
          <h2>{{ t('docs.license.heading') }}</h2>
          <p>{{ t('docs.license.text') }}</p>
        </section>
      </div>
    </div>
  </main>
</template>

<script setup lang="ts">
import { CHROME_WEB_STORE_URL } from '~/constants/chromeWebStoreUrl';

const { t } = useTypedI18n();
const hasAndroid = useAndroidAvailability();
const localePath = useLocalePath();
const pageDescription = computed(() => t('docs.seo.ogDescription'));

const bookmarks = computed(() => [
  {
    id: 'browser-quickstart',
    title: t('docs.bookmarks.browserQuickstart'),
  },
  {
    id: 'chrome-extension',
    title: t('docs.bookmarks.chromeExtension'),
  },
  {
    id: 'workspace-overview',
    title: t('docs.bookmarks.workspaceOverview'),
  },
  {
    id: 'pages-panel',
    title: t('docs.bookmarks.pagesPanel'),
  },
  {
    id: 'unsigned-installation',
    title: t('docs.bookmarks.unsignedInstallation'),
  },
  {
    id: 'open-and-combine',
    title: t('docs.bookmarks.openAndCombine'),
  },
  {
    id: 'tabs-and-splits',
    title: t('docs.bookmarks.tabsAndSplits'),
  },
  {
    id: 'annotations-notes',
    title: t('docs.bookmarks.annotationsNotes'),
  },
  {
    id: 'ocr-export',
    title: t('docs.bookmarks.ocrExport'),
  },
  {
    id: 'menus-shortcuts',
    title: t('docs.bookmarks.menusShortcuts'),
  },
  {
    id: 'accessibility',
    title: t('docs.bookmarks.accessibility'),
  },
  {
    id: 'license',
    title: t('docs.bookmarks.license'),
  },
]);

const guideCards = computed(() => [
  {
    id: 'browser-quickstart',
    icon: 'i-ph-globe',
    title: t('docs.bookmarks.browserQuickstart'),
    description: t('docs.browserQuickstart.intro'),
  },
  {
    id: 'workspace-overview',
    icon: 'i-ph-sidebar',
    title: t('docs.bookmarks.workspaceOverview'),
    description: t('docs.workspace.intro'),
  },
  {
    id: 'ocr-export',
    icon: 'i-ph-folder-open',
    title: t('docs.bookmarks.ocrExport'),
    description: t('docs.ocrExport.intro'),
  },
]);

const shortcuts = computed(() => [
  {
    id: 'open-file',
    action: t('docs.menusShortcuts.shortcutOpenFile'),
    keys: 'Cmd/Ctrl + O',
  },
  {
    id: 'save',
    action: t('docs.menusShortcuts.shortcutSave'),
    keys: 'Cmd/Ctrl + S',
  },
  {
    id: 'save-as',
    action: t('docs.menusShortcuts.shortcutSaveAs'),
    keys: 'Cmd/Ctrl + Shift + S',
  },
  {
    id: 'export-docx',
    action: t('docs.menusShortcuts.shortcutExportDocx'),
    keys: 'Cmd/Ctrl + Shift + E',
  },
  {
    id: 'new-tab',
    action: t('docs.menusShortcuts.shortcutNewTab'),
    keys: 'Cmd/Ctrl + T',
  },
  {
    id: 'close-tab',
    action: t('docs.menusShortcuts.shortcutCloseTab'),
    keys: 'Cmd/Ctrl + W',
  },
  {
    id: 'undo',
    action: t('docs.menusShortcuts.shortcutUndo'),
    keys: 'Cmd/Ctrl + Z',
  },
  {
    id: 'redo',
    action: t('docs.menusShortcuts.shortcutRedo'),
    keys: 'Cmd + Shift + Z (macOS) / Ctrl + Y (Windows/Linux)',
  },
  {
    id: 'zoom-in',
    action: t('docs.menusShortcuts.shortcutZoomIn'),
    keys: 'Cmd/Ctrl + =',
  },
  {
    id: 'zoom-out',
    action: t('docs.menusShortcuts.shortcutZoomOut'),
    keys: 'Cmd/Ctrl + -',
  },
  {
    id: 'actual-size',
    action: t('docs.menusShortcuts.shortcutActualSize'),
    keys: 'Cmd/Ctrl + 0',
  },
  {
    id: 'fit-width',
    action: t('docs.menusShortcuts.shortcutFitWidth'),
    keys: 'Cmd/Ctrl + 1',
  },
  {
    id: 'fit-height',
    action: t('docs.menusShortcuts.shortcutFitHeight'),
    keys: 'Cmd/Ctrl + 2',
  },
  {
    id: 'split-editor',
    action: t('docs.menusShortcuts.shortcutSplitEditor'),
    keys: 'Cmd/Ctrl + \\',
  },
  {
    id: 'find',
    action: t('docs.menusShortcuts.shortcutFind'),
    keys: 'Cmd/Ctrl + F',
  },
  {
    id: 'cycle-tabs',
    action: t('docs.menusShortcuts.shortcutCycleTabs'),
    keys: 'Ctrl + Tab / Ctrl + Shift + Tab',
  },
]);

const menuMap = computed(() => [
  {
    id: 'file',
    menu: t('docs.menusShortcuts.menuFile'),
    actions: t('docs.menusShortcuts.menuFileActions'),
  },
  {
    id: 'actions',
    menu: t('docs.menusShortcuts.menuActions'),
    actions: t('docs.menusShortcuts.menuActionsActions'),
  },
  {
    id: 'pages',
    menu: t('docs.menusShortcuts.menuPages'),
    actions: t('docs.menusShortcuts.menuPagesActions'),
  },
  {
    id: 'view',
    menu: t('docs.menusShortcuts.menuView'),
    actions: t('docs.menusShortcuts.menuViewActions'),
  },
  {
    id: 'annotate',
    menu: t('docs.menusShortcuts.menuAnnotate'),
    actions: t('docs.menusShortcuts.menuAnnotateActions'),
  },
  {
    id: 'scan-ocr',
    menu: t('docs.menusShortcuts.menuScanOcr'),
    actions: t('docs.menusShortcuts.menuScanOcrActions'),
  },
  {
    id: 'window',
    menu: t('docs.menusShortcuts.menuWindow'),
    actions: t('docs.menusShortcuts.menuWindowActions'),
  },
  {
    id: 'help',
    menu: t('docs.menusShortcuts.menuHelp'),
    actions: t('docs.menusShortcuts.menuHelpActions'),
  },
]);

useLandingPageSeo({
  title: () => t('docs.seo.title'),
  description: () => pageDescription.value,
  ogTitle: () => t('docs.seo.ogTitle'),
});

function scrollToBookmark(id: string) {
  const target = document.getElementById(id);
  if (!target) {
    return;
  }

  try {
    target.scrollIntoView({
      behavior: 'smooth',
      block: 'start',
    });
  } catch {
    target.scrollIntoView();
  }
}
</script>

<style scoped>
/* A long action label wraps inside a narrow column instead of overflowing. */
.docs-wrapping-action :deep([data-slot='label']) {
  white-space: normal;
  overflow-wrap: anywhere;
}
</style>
