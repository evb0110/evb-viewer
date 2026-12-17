<template>
    <div
        ref="startScroll"
        class="empty-state"
        :class="{ 'is-compact-task': isCompactViewport && activeSection !== 'recent', 'is-tool-section': activeSection !== 'recent' }"
    >
        <div
            class="start-shell"
            :class="{ 'is-compact-task': isCompactViewport && activeSection !== 'recent' }"
        >
            <aside
                v-if="!isCompactViewport"
                class="start-rail"
                :aria-label="t('emptyState.start')"
            >
                <nav
                    class="rail-section"
                    :aria-label="t('emptyState.start')"
                >
                    <AppTooltip
                        :text="isCombineRunning ? t('combinePdf.leaveWhileRunning') : t('emptyState.recentFiles')"
                        :usefulness="isCombineRunning ? 'always' : 'overflow'"
                    >
                        <button
                            type="button"
                            class="rail-item"
                            :class="{ 'is-active': activeSection === 'recent' }"
                            :aria-current="activeSection === 'recent' ? 'page' : undefined"
                            :aria-disabled="isCombineRunning || undefined"
                            @click="selectSection('recent')"
                        >
                            <AppIcon
                                name="i-ph-clock"
                                class="rail-item-icon"
                            />
                            <span>{{ t('emptyState.recentFiles') }}</span>
                            <span
                                v-if="recentFiles.length > 0"
                                class="rail-count"
                                >{{ recentFiles.length }}</span
                            >
                        </button>
                    </AppTooltip>
                </nav>

                <nav
                    class="rail-section"
                    :aria-label="t('menu.file')"
                >
                    <AppTooltip
                        v-if="canCombineFiles"
                        :text="t('dialogs.combineFiles')"
                        usefulness="overflow"
                    >
                        <button
                            type="button"
                            class="rail-item"
                            :class="{ 'is-active': activeSection === 'combine' }"
                            :aria-current="activeSection === 'combine' ? 'page' : undefined"
                            @click="selectSection('combine')"
                        >
                            <AppIcon
                                name="i-ph-stack-plus"
                                class="rail-item-icon"
                            />
                            <span>{{ t('dialogs.combineFiles') }}</span>
                        </button>
                    </AppTooltip>
                </nav>

                <nav
                    class="rail-section"
                    :aria-label="t('emptyState.workspace')"
                >
                    <AppTooltip
                        :text="isCombineRunning ? t('combinePdf.leaveWhileRunning') : t('toolbar.settings')"
                        :usefulness="isCombineRunning ? 'always' : 'overflow'"
                    >
                        <button
                            type="button"
                            class="rail-item"
                            :class="{ 'is-active': activeSection === 'settings' }"
                            :aria-current="activeSection === 'settings' ? 'page' : undefined"
                            :aria-disabled="isCombineRunning || undefined"
                            @click="selectSection('settings')"
                        >
                            <AppIcon
                                name="i-ph-gear"
                                class="rail-item-icon"
                            />
                            <span>{{ t('toolbar.settings') }}</span>
                        </button>
                    </AppTooltip>
                </nav>
            </aside>

            <main class="start-main">
                <template v-if="activeSection === 'recent'">
                    <h1 class="app-visually-hidden">{{ t('emptyState.start') }}</h1>
                    <section
                        class="start-open-panel"
                        :aria-labelledby="openPanelButtonId"
                    >
                        <span
                            class="open-panel-art"
                            aria-hidden="true"
                        >
                            <FileTypeIcon
                                kind="document"
                                class="open-panel-art-icon"
                            />
                        </span>
                        <span class="open-panel-copy">
                            <span>{{ t('emptyState.openSubtitle') }}</span>
                        </span>
                        <AppButton
                            :id="openPanelButtonId"
                            class="open-panel-cta"
                            color="primary"
                            icon="i-ph-folder-open"
                            :label="t('emptyState.openFileEllipsis')"
                            :aria-label="t('toolbar.openPdf')"
                            @click="openFile"
                        />
                        <AppButton
                            v-if="openLibrary"
                            class="open-panel-library"
                            data-library-open
                            color="neutral"
                            variant="outline"
                            icon="i-ph-folder"
                            :label="t('localPdf.library')"
                            @click="openLibrary"
                        />
                        <AppButton
                            v-if="openCameraResult && !hasElectronAPI() && !isBrowserExtensionPage()"
                            class="open-panel-camera"
                            data-camera-open
                            color="neutral"
                            variant="outline"
                            icon="i-ph-scan"
                            :label="t('combinePdf.scanPages')"
                            @click="cameraOpen = true"
                        />
                        <CameraCaptureDialog
                            v-if="cameraOpen && openCameraResult"
                            :visible="isVisible"
                            :open-result="openCameraResult"
                            @close="cameraOpen = false"
                            @running-change="handleCombineRunningChange"
                        />
                    </section>

                    <StartRecentFiles
                        v-model:search="recentSearch"
                        :recent-files="recentFiles"
                        :recent-files-resolved="recentFilesResolved"
                        :recent-files-error="recentFilesError"
                        :is-recent-open-ready="isRecentOpenReady"
                        :is-visible="isVisible"
                        @press-recent="emit('press-recent', $event)"
                        @open-recent="(file, pressed, follow) => emit('open-recent', file, pressed, follow)"
                        @remove-recent="emit('remove-recent', $event)"
                        @reveal-recent="emit('reveal-recent', $event)"
                        @clear-recent="emit('clear-recent')"
                        @retry-recent="emit('retry-recent')"
                    />
                </template>

                <CombinePdfPage
                    v-else-if="activeSection === 'combine'"
                    class="start-tool-page"
                    :show-back="isCompactViewport"
                    :show-eyebrow="false"
                    :show-header="isCompactViewport"
                    :embedded="true"
                    :open-result="openCombineResult"
                    @close="activeSection = 'recent'"
                    @running-change="handleCombineRunningChange"
                />
                <component
                    :is="settingsComponent"
                    v-else-if="isVisible && settingsLoadState === 'loaded' && settingsComponent"
                    class="start-tool-page"
                    :show-back="isCompactViewport"
                    :show-eyebrow="false"
                    :show-header="isCompactViewport"
                    :embedded="true"
                    :presentation="settingsPresentation"
                    :start-scroll="startScroll"
                    @close="activeSection = 'recent'"
                    @save-presentation="emit('save-settings-presentation', $event)"
                />
                <div
                    v-else-if="isVisible && settingsLoadState === 'error'"
                    class="start-settings-status"
                    data-testid="settings-load-error"
                >
                    <AppIcon
                        name="i-ph-warning-circle"
                        class="start-settings-status-icon"
                    />
                    <p>{{ t('errors.settings.load') }}</p>
                    <div class="start-settings-status-actions">
                        <AppButton
                            color="neutral"
                            variant="outline"
                            size="sm"
                            :label="settingsNeedsReload ? t('errors.runtime.reload') : t('common.retry')"
                            @click="recoverSettingsLoad"
                        />
                        <AppButton
                            color="neutral"
                            variant="ghost"
                            size="sm"
                            :label="t('emptyState.recentFiles')"
                            @click="activeSection = 'recent'"
                        />
                    </div>
                </div>
                <div
                    v-else-if="isVisible"
                    class="start-settings-status"
                    role="status"
                    aria-busy="true"
                    data-testid="settings-loading"
                >
                    <p>{{ t('common.loading') }}</p>
                </div>
            </main>
        </div>
    </div>
</template>

<script lang="ts">
import { defineAsyncComponent, ref, shallowRef } from 'vue';

// User-initiated surfaces: stay out of the startup chunk and load on first open,
// matching the split policy documented in warmupDesktopViewerChunks.ts.
const CameraCaptureDialog = defineAsyncComponent(() => import('@app/modules/combine/public').then((module) => module.CameraCaptureDialog));
const CombinePdfPage = defineAsyncComponent(() => import('@app/modules/combine/public').then((module) => module.CombinePdfPage));

type TSettingsPageComponent = typeof import('@app/components/settings/SettingsPage.vue').default;

// Vite's preload cache and document stylesheet links are window-scoped, so every
// Start tab shares one Settings loader and recovery state.
const settingsComponent = shallowRef<TSettingsPageComponent | null>(null);
const settingsLoadState = ref<'idle' | 'loading' | 'loaded' | 'error'>('idle');
const settingsNeedsReload = ref(false);
let loadedSettingsComponent: TSettingsPageComponent | null = null;
let settingsLoadPromise: Promise<void> | null = null;
const failedSettingsStylesheets = new Set<string>();

function readStylesheetPreloadErrorUrl(event: Event): string | null {
    const payload = (event as Event & { payload?: unknown }).payload;
    if (!(payload instanceof Error)) {
        return null;
    }
    const match = /^Unable to preload CSS for (\S+)$/u.exec(payload.message);
    return match?.[1] ?? null;
}

function reloadFailedStylesheet(href: string): Promise<void> {
    if (typeof document === 'undefined') {
        return Promise.resolve();
    }
    for (const existing of document.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')) {
        if (existing.href === href) {
            existing.remove();
        }
    }
    const cspMeta = document.querySelector<HTMLMetaElement>('meta[property="csp-nonce"]');
    const nonce = cspMeta?.nonce || cspMeta?.getAttribute('nonce') || '';
    const link = document.createElement('link');
    link.rel = 'stylesheet';
    link.crossOrigin = '';
    if (nonce) {
        link.setAttribute('nonce', nonce);
    }
    return new Promise<void>((resolve, reject) => {
        link.addEventListener('load', () => resolve(), { once: true });
        link.addEventListener(
            'error',
            () => {
                link.remove();
                reject(new Error(`Unable to reload CSS for ${href}`));
            },
            { once: true },
        );
        link.href = href;
        document.head.appendChild(link);
    });
}

async function retryFailedSettingsStylesheets() {
    const pendingHrefs = [...failedSettingsStylesheets];
    if (pendingHrefs.length === 0) {
        return;
    }
    await Promise.all(
        pendingHrefs.map(async (href) => {
            await reloadFailedStylesheet(href);
            failedSettingsStylesheets.delete(href);
        }),
    );
}

async function importSettingsPageTrackingStylesheets() {
    const onDocumentError = (event: Event) => {
        const target = event.target;
        if (target instanceof HTMLLinkElement && target.rel === 'stylesheet' && target.href) {
            failedSettingsStylesheets.add(target.href);
        }
    };
    const onPreloadError = (event: Event) => {
        const url = readStylesheetPreloadErrorUrl(event);
        if (url) {
            failedSettingsStylesheets.add(url);
        }
    };
    if (typeof document !== 'undefined') {
        document.addEventListener('error', onDocumentError, true);
    }
    if (typeof window !== 'undefined') {
        window.addEventListener('vite:preloadError', onPreloadError);
    }
    try {
        return await import('@app/components/settings/SettingsPage.vue');
    } finally {
        if (typeof document !== 'undefined') {
            document.removeEventListener('error', onDocumentError, true);
        }
        if (typeof window !== 'undefined') {
            window.removeEventListener('vite:preloadError', onPreloadError);
        }
    }
}

function loadSettingsPage() {
    const existing = settingsComponent.value;
    if (existing !== null && failedSettingsStylesheets.size === 0) {
        settingsLoadState.value = 'loaded';
        return Promise.resolve();
    }
    if (settingsLoadPromise !== null) {
        return settingsLoadPromise;
    }
    settingsLoadState.value = 'loading';
    const pending = (async () => {
        await retryFailedSettingsStylesheets();
        if (loadedSettingsComponent === null) {
            try {
                const module = await importSettingsPageTrackingStylesheets();
                loadedSettingsComponent = module.default;
                settingsNeedsReload.value = false;
            } catch (error) {
                // Browsers cache failed ES module fetches in the document module map,
                // so a failed JS chunk needs a page reload for a fresh asset fetch.
                settingsNeedsReload.value = true;
                throw error;
            }
        }
        if (failedSettingsStylesheets.size > 0) {
            throw new Error('Settings stylesheet preload failed');
        }
        settingsComponent.value = loadedSettingsComponent;
        settingsLoadState.value = 'loaded';
    })()
        .catch(() => {
            settingsLoadState.value = 'error';
        })
        .finally(() => {
            if (settingsLoadPromise === pending) {
                settingsLoadPromise = null;
            }
        });
    settingsLoadPromise = pending;
    return pending;
}
</script>

<script setup lang="ts">
import { useManagedLibrary } from '@app/composables/useManagedLibrary';
import { useBackDismissal } from '@app/composables/androidBackStack';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import type { IRecentFile } from '@contracts/shared';
import { hasElectronAPI } from '@app/utils/platform';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';
import FileTypeIcon from '@app/components/icons/FileTypeIcon.vue';
import type { ISettingsPresentation, TStartSection } from '@app/types/startSection';
import StartRecentFiles from '@app/modules/pdf-viewer/components/StartRecentFiles.vue';

const {
    recentFiles,
    recentFilesResolved = true,
    recentFilesError = null,
    isRecentOpenReady = () => true,
    canCombineFiles = false,
    startSection = 'recent',
    openCameraResult = undefined,
    openCombineResult = undefined,
    isVisible = true,
} = defineProps<{
    recentFiles: IRecentFile[];
    recentFilesResolved?: boolean | undefined;
    recentFilesError?: string | null | undefined;
    isRecentOpenReady?: ((file: IRecentFile) => boolean) | undefined;
    canCombineFiles?: boolean | undefined;
    startSection?: TStartSection | undefined;
    settingsPresentation?: ISettingsPresentation | undefined;
    openCameraResult?: (result: TOpenFileResult) => Promise<boolean>;
    openCombineResult?: (result: TOpenFileResult) => Promise<boolean>;
    /** Whether Start is on screen; its host keeps it mounted while hidden. */
    isVisible?: boolean | undefined;
}>();
const emit = defineEmits<{
    'update:start-section': [section: TStartSection];
    'save-settings-presentation': [settings: ISettingsPresentation];
    /** Whether this Start runs a combine, which its tab must stay mounted for. */
    'update:busy': [busy: boolean];
    'open-file': [];
    'press-recent': [file: IRecentFile];
    'open-recent': [file: IRecentFile, pressed: boolean, follow: (opening: Promise<unknown>) => void];
    'remove-recent': [file: IRecentFile];
    'reveal-recent': [file: IRecentFile];
    'clear-recent': [];
    'retry-recent': [];
}>();
const { t } = useTypedI18n();
const { isCompactViewport } = useCompactViewport();
const openLibrary = useManagedLibrary();
const openPanelButtonId = useId();
const startScroll = useTemplateRef<HTMLElement>('startScroll');
const cameraOpen = ref(false);
// The shell owns the chosen section per tab; this view reads and requests it.
const activeSection = computed({
    get: () => startSection,
    set: (section: TStartSection) => emit('update:start-section', section),
});
const recentSearch = ref('');
// Leaving the Combine section unmounts its page, which cancels a running
// combine, so the other sections wait until it ends; the page's Cancel is the
// way out.
const isCombineRunning = ref(false);

// Reported as it changes, including when the page unmounts with its tab.
function handleCombineRunningChange(running: boolean) {
    if (running === isCombineRunning.value) {
        return;
    }
    isCombineRunning.value = running;
    emit('update:busy', running);
}

useBackDismissal(
    () => isVisible && isCompactViewport.value && activeSection.value !== 'recent',
    () => selectSection('recent'),
);

function selectSection(section: TStartSection) {
    if (isCombineRunning.value && section !== 'combine') {
        return;
    }
    activeSection.value = section;
}

function recoverSettingsLoad() {
    if (settingsNeedsReload.value) {
        if (typeof window !== 'undefined') {
            window.location.reload();
        }
        return;
    }
    void loadSettingsPage();
}

watch(
    activeSection,
    (section) => {
        if (section === 'settings' && !settingsNeedsReload.value && settingsComponent.value === null) {
            void loadSettingsPage();
        }
    },
    { immediate: true },
);

function openFile() {
    emit('open-file');
}
</script>

<style scoped>
.empty-state {
    width: 100%;
    height: 100%;

    /* The critical shell centres this box; once Start is taller than the
       pane, plain centring would push its top out of scroll reach. */
    align-items: safe center;
    overflow: hidden auto;
    background: var(--app-start-bg);
    color: var(--app-text);
    container: start-pane / size;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .empty-state {
        padding: 0;
    }
}

/* Settings and Combine scroll inside their own page. A floor on Start here
   would only add a second, shorter scroll around them in a short window. */
.empty-state.is-tool-section .start-shell {
    --app-start-shell-min-height: 0px;
}

/* A phone or tablet shows Start as one page that scrolls: the recent list
   takes the height of its rows instead of a box of its own that scrolls inside
   the page, which on a phone is a sliver with a second scrollbar. The same
   rules repeat below for a narrow pane and for coarse pointers.

   Too short for the open panel and a usable recent list, Start scrolls as one
   page rather than wrapping the list's own scroll in a few pixels of another. */
@container start-pane (max-height: 32rem) {
    .empty-state:not(.is-tool-section) {
        .start-shell {
            height: auto;
            min-height: 100%;
        }

        /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
        @media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
            html[data-shell-runtime='browser'] & .start-shell {
                /* Tool pages hide the shell bar, leaving its inset at 0, yet
                   still need to clear the system status bar. */
                padding-block-start: max(var(--app-compact-topbar-inset), env(safe-area-inset-top, 0px));
            }
        }

        .start-main {
            /* A section whose list scrolls on its own, such as Combine's queue,
               keeps that list to this height, so the list stays a scroller and
               the controls under it stay a short scroll away. */
            --start-page-scroll-list-max-height: 50svh;

            height: auto;
            flex: 0 0 auto;
            overflow: visible;
        }
    }
}

.start-shell {
    display: grid;
    grid-template-columns: var(--app-start-shell-rail-width) minmax(0, 1fr);
    gap: var(--app-start-shell-gap);
    width: 100%;
    max-width: var(--app-content-width-2xl);

    /* A phone, especially in landscape, has less height than the open panel
       and a usable recent list need, so Start scrolls instead of crushing the list. */
    height: max(100%, var(--app-start-shell-min-height));
    min-height: 0;
    margin: 0 auto;
    padding: var(--app-start-shell-padding);
}

.start-rail {
    display: flex;
    flex-direction: column;
    gap: var(--app-start-rail-gap);
    padding: var(--app-start-rail-padding);
}

.rail-section {
    display: flex;
    flex-direction: column;
    gap: var(--app-start-rail-section-gap);
}

.rail-item {
    display: flex;
    align-items: center;
    gap: var(--app-start-rail-item-gap);
    width: 100%;
    height: var(--app-start-rail-item-height);
    padding: 0 var(--app-start-rail-item-padding-x);
    border: 1px solid transparent;
    border-radius: var(--app-start-rail-item-radius);
    background: transparent;
    color: var(--app-start-rail-item-fg);
    font-size: var(--app-start-rail-item-font-size);
    font-weight: var(--app-font-weight-medium);
    text-align: left;
    cursor: pointer;
    transition:
        background-color var(--app-transition-quick),
        border-color var(--app-transition-quick),
        color var(--app-transition-quick);
}

.rail-item span:not(.rail-count) {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

@media (hover: hover) {
    .rail-item:hover:not(.is-active, :disabled, [aria-disabled='true']) {
        background: var(--app-start-rail-item-hover-bg);
        color: var(--app-start-rail-item-active-fg);
    }
}

.rail-item.is-active {
    background: var(--app-start-rail-item-active-bg);
    border-color: var(--app-start-rail-item-active-border);
    color: var(--app-start-rail-item-active-fg);
}

@media (hover: hover) {
    .rail-item.is-active:hover:not(:disabled) {
        background: var(--app-start-rail-item-active-hover-bg);
    }
}

.rail-item:disabled,
.rail-item[aria-disabled='true'] {
    opacity: var(--app-opacity-muted);
    cursor: default;
}

.rail-item-icon {
    width: var(--app-start-rail-item-icon-size);
    height: var(--app-start-rail-item-icon-size);
    flex: 0 0 auto;
    color: currentcolor;
    opacity: 1;
}

.rail-count {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: var(--app-start-rail-badge-size);
    height: auto;
    min-height: var(--app-start-rail-badge-size);
    margin-left: auto;
    padding: 0 var(--app-start-rail-badge-padding-x);
    border-radius: var(--app-radius-full);
    border: 1px solid transparent;
    background: var(--app-start-rail-item-hover-bg);
    color: var(--app-text-muted);
    font-size: var(--app-start-rail-badge-font-size);
    font-weight: var(--app-font-weight-semibold);
    line-height: var(--app-line-height-tight);
}

.rail-item.is-active .rail-count {
    border-color: var(--app-start-rail-item-active-border);
}

.start-main {
    display: flex;
    flex-direction: column;
    gap: var(--app-start-main-gap);
    min-width: 0;
    height: 100%;
    min-height: 0;
}

.start-tool-page {
    --app-tool-page-padding: 0;

    height: 100%;
    min-height: 0;
}

.start-settings-status {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-3xl);
    height: 100%;
    padding: var(--app-start-panel-padding);
    border: 1px solid var(--app-start-card-border);
    border-radius: var(--app-start-panel-radius);
    background: var(--app-start-card-bg);
    color: var(--app-text-muted);
    text-align: center;
}

.start-settings-status-icon {
    width: var(--app-control-height-sm);
    height: var(--app-control-height-sm);
    color: var(--app-text-dimmed);
}

.start-settings-status-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: var(--app-start-recent-controls-gap);
}

.start-open-panel {
    display: flex;
    flex-direction: row;
    align-items: center;
    gap: var(--app-start-panel-gap);
    width: 100%;
    padding: var(--app-start-panel-padding);
    border: 1px solid var(--app-start-card-border);
    border-radius: var(--app-start-panel-radius);
    background: var(--app-start-card-bg);
    color: var(--app-text);
    flex: 0 0 auto;
}

.open-panel-art {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--app-document-icon-width);
    height: var(--app-document-icon-height);
    flex: 0 0 auto;
}

.open-panel-art-icon {
    width: 100%;
    height: 100%;
}

.open-panel-copy {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--app-start-panel-copy-gap);
    min-width: 0;
    flex: 1 1 auto;
}

.open-panel-copy span {
    color: var(--app-text-muted);
    font-size: var(--app-start-panel-copy-font-size);
}

.open-panel-cta {
    flex: 0 0 auto;
    min-width: var(--app-start-cta-min-width);
}

@container (max-width: 880px) {
    .start-shell {
        grid-template-columns: minmax(0, 1fr);
        grid-template-rows: auto minmax(0, 1fr);
        gap: var(--app-start-responsive-gap);
    }

    .start-rail {
        flex-flow: row nowrap;
        align-items: center;
        gap: var(--app-start-responsive-rail-gap);
        padding: var(--app-start-responsive-rail-padding);
        min-width: 0;
    }

    .rail-section {
        flex: 0 1 auto;
        min-width: 0;
    }

    .rail-item {
        width: auto;
        min-width: 0;
    }

    .rail-count {
        margin-left: var(--app-start-responsive-rail-gap);
        flex: 0 0 auto;
    }
}

@container (max-width: 640px) {
    .start-shell {
        padding: var(--app-space-3xl);
        padding-inline: var(--app-space-9xl);
        padding-bottom: max(var(--app-space-6xl), env(safe-area-inset-bottom));
        gap: var(--app-space-4xl);
    }

    /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
    @media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
        html[data-shell-runtime='browser'] .start-shell {
            padding-bottom: max(var(--app-space-6xl), var(--app-bottom-lane-inset));
        }
    }

    .start-rail {
        align-items: stretch;
    }

    .rail-section {
        flex: 1 1 0;
    }

    .rail-item {
        position: relative;
        flex-direction: column;
        justify-content: flex-start;
        align-items: center;
        gap: var(--app-space-sm);
        width: 100%;
        height: 100%;
        min-height: calc(var(--app-control-height-md) * 2);
        padding: var(--app-space-3xl) var(--app-space-sm);
    }

    .rail-item span:not(.rail-count) {
        overflow: visible;
        font-size: var(--app-text-size-caption);
        text-align: center;
        text-overflow: clip;
        white-space: normal;
        max-inline-size: 100%;
        overflow-wrap: anywhere;
        hyphens: auto;
    }

    .rail-count {
        position: absolute;
        inset-block-start: var(--app-space-sm);
        inset-inline-end: var(--app-space-sm);
    }

    .start-open-panel {
        flex-direction: column;
        align-items: stretch;
        padding: var(--app-start-responsive-panel-padding);
        gap: var(--app-start-responsive-panel-gap);
        text-align: center;
    }

    .open-panel-art {
        align-self: center;
    }

    .open-panel-copy {
        align-items: center;
    }

    .open-panel-copy span {
        overflow-wrap: anywhere;
        hyphens: auto;
    }

    .open-panel-cta {
        width: 100%;
        justify-content: center;
    }

    .start-shell {
        height: auto;
        min-height: 100%;
    }

    /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
    @media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
        html[data-shell-runtime='browser'] .start-shell {
            /* Tool pages hide the shell bar, leaving its inset at 0, yet
               still need to clear the system status bar. */
            padding-block-start: max(var(--app-compact-topbar-inset), env(safe-area-inset-top, 0px));
        }
    }

    .start-main {
        /* A section whose list scrolls on its own, such as Combine's queue,
           keeps that list to this height, so the list stays a scroller and
           the controls under it stay a short scroll away. */
        --start-page-scroll-list-max-height: 50svh;

        height: auto;
        flex: 0 0 auto;
        overflow: visible;
    }
}

@container (max-width: 28rem) {
    .start-rail {
        flex-direction: column;
    }

    .rail-section {
        flex: 0 0 auto;
    }

    .rail-item {
        flex-direction: row;
        height: auto;
        min-block-size: var(--app-compact-touch-target);
        align-items: center;
        gap: var(--app-space-3xl);
        padding: var(--app-space-sm) var(--app-space-3xl);
    }

    .rail-item span:not(.rail-count) {
        text-align: start;
        font-size: var(--app-text-size-body-sm);
    }

    .rail-count {
        position: static;
        margin-inline-start: auto;
    }
}

@media (pointer: coarse) and (width >= 641px) {
    .start-rail {
        align-items: stretch;
    }

    .rail-item {
        min-block-size: var(--app-compact-touch-target);
        height: 100%;
    }

    .rail-item span:not(.rail-count) {
        overflow: visible;
        text-overflow: clip;
        white-space: normal;
        overflow-wrap: anywhere;
        hyphens: auto;
    }

    .start-open-panel {
        align-items: stretch;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .start-open-panel :deep(button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        max-inline-size: 100%;
        justify-content: center;
    }

    html[data-shell-runtime='browser'] .start-open-panel :deep(button [data-slot='label']) {
        white-space: normal;
        overflow: visible;
        overflow-wrap: break-word;
        text-overflow: clip;
    }
}

.start-open-panel:has(.open-panel-library) {
    flex-wrap: wrap;
}

.open-panel-library {
    justify-content: center;
    min-block-size: var(--app-compact-touch-target);
    white-space: normal;
}

.open-panel-camera {
    display: none;
}

@media (pointer: coarse) {
    .open-panel-camera {
        display: inline-flex;
        justify-content: center;
    }

    .start-shell {
        height: auto;
        min-height: 100%;
    }

    /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
    @media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
        html[data-shell-runtime='browser'] .start-shell {
            /* Tool pages hide the shell bar, leaving its inset at 0, yet
               still need to clear the system status bar. */
            padding-block-start: max(var(--app-compact-topbar-inset), env(safe-area-inset-top, 0px));
        }
    }

    .start-main {
        /* A section whose list scrolls on its own, such as Combine's queue,
           keeps that list to this height, so the list stays a scroller and
           the controls under it stay a short scroll away. */
        --start-page-scroll-list-max-height: 50svh;

        height: auto;
        flex: 0 0 auto;
        overflow: visible;
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .empty-state {
        /* Flat sections on the 16px page margin, as Android lists are, instead of
           cards nested in a padded page. Combine and Settings live in the menu. */
        .start-shell {
            padding-inline: 0;
        }

        .start-open-panel {
            gap: var(--app-space-3xl);
            padding: var(--app-space-3xl) var(--app-compact-page-inset);
            border: 0;
            border-radius: 0;
            background: transparent;
        }

        .open-panel-art,
        .open-panel-copy {
            display: none;
        }

        &.is-compact-task {
            overflow: hidden;
        }

        .start-shell.is-compact-task {
            height: 100%;
            min-height: 0;
            grid-template-rows: minmax(0, 1fr);
        }

        .start-shell.is-compact-task .start-main {
            height: 100%;
            min-height: 0;
            overflow: hidden;
        }
    }
}
</style>
