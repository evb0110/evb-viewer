<template>
    <UApp
        :toaster="toasterOptions"
        :locale="uiLocales[locale]"
    >
        <AppFatalRuntimeDialog
            :open="Boolean(fatalRuntimeError)"
            :title="fatalRuntimeTitle"
            :description="fatalRuntimeDescription"
            :detail="fatalRuntimeError?.detail ?? null"
            :failure="fatalRuntimeError?.failure ?? null"
            :detail-label="t('errors.runtime.details')"
            :error-id-label="t('errors.runtime.errorId')"
            :reload-label="t('errors.runtime.reload')"
            :copy-label="t('errors.runtime.copy')"
            :copied="recentlyCopiedFatalDetail"
            @reload="reloadAfterFatalRuntimeError"
            @copy="handleCopyFatalRuntimeDetail"
        >
            <NuxtPage />
            <DevOnly>
                <ClientOnly>
                    <component
                        :is="AgentationWidget"
                        v-if="AgentationWidget"
                    />
                </ClientOnly>
            </DevOnly>
        </AppFatalRuntimeDialog>
        <ClientOnly>
            <AppToastDismissAll />
        </ClientOnly>
    </UApp>
</template>

<script lang="ts">
import { de, en, es, fr, it, nl, pt, pt_br as ptBr, ru } from '@nuxt/ui/locale';
import { defineAsyncComponent } from 'vue';
import type { TLocale } from '@i18n-core';

// Nuxt UI supplies labels for controls such as the modal close button.
const uiLocales = { en, ru, fr, de, es, it, pt, 'pt-BR': ptBr, nl } as const satisfies Readonly<Record<TLocale, typeof en>>;

// The <DevOnly> template block is stripped from production builds, but a static
// import would still pull agentation-vue3 into the production entry chunk.
const AgentationWidget = import.meta.dev ? defineAsyncComponent(() => import('@app/components/AgentationWidget.vue')) : null;
</script>

<script setup lang="ts">
import { useClipboard, useEventListener } from '@vueuse/core';
import AppFatalRuntimeDialog from '@app/components/AppFatalRuntimeDialog.vue';
import AppToastDismissAll from '@app/components/AppToastDismissAll.vue';
import { setRendererDiagnosticsPreference } from '@app/utils/failureReporter';
import type { IRuntimeErrorReport } from '@app/composables/useRuntimeErrorReports';
import { useFailureToast, type IFailurePresentation } from '@app/composables/useFailureToast';
import { applyUiScaleToDocument } from '@app/composables/useUiScale';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getOrCaptureRendererBootstrapFailure } from '@app/utils/getOrCaptureRendererBootstrapFailure';
import { waitForVisualFrames } from '@app/utils/asyncHelpers';
import { markStartupMetricOnce } from '@app/utils/startupMetrics';
import { traceRendererStartup } from '@app/utils/traceRendererStartup';
import { onBrowserDocumentPersistenceWarning } from '@app/platform/browser/browserDocumentPersistenceWarnings';
import { isElectronRoutePath, shouldPreferDesktopPlatform } from '@app/utils/platform';
import { getSettingsCapability } from '@app/utils/getSettingsCapability';
import { hasElectronPlatformBridge } from '@app/utils/electronPlatformBridge';
import { getWindowTabsCapability } from '@app/utils/platformWindowTabs';

// Every failure and notice is a toast, stacked upward from the bottom-right
// corner, at most three at a time.
const toasterOptions = {
    position: 'bottom-right' as const,
    max: 3,
    ui: {
        viewport: 'app-toast-viewport',
        base: 'app-toast',
    },
};
const DIAGNOSTICS_CONSENT_TOAST_PREFIX = 'diagnostics-consent:';

const {
    loadOrThrow: loadSettings,
    isLoaded,
    settings,
    save: saveSettings,
    settingsSaveError,
    settingsSaveFailure,
    settingsSaveStatus,
    updateSetting,
} = useSettings();
const {
    effectiveScale: uiEffectiveScale,
    hostSnapshot: uiHostSnapshot,
    attachHostEnvironmentListener,
    refreshHostSnapshot,
    setPreferenceFromSettings,
} = useUiScale();
const hostEnvironmentUnsubscribers: Array<() => void> = [];
const toast = useToast();
const { isDesktopRuntime } = useRuntimeEnvironment();
const { locale, t, loadLocaleMessages, setLocale } = useTypedI18n();
const { fatalRuntimeError, setFatalRuntimeError, reloadAfterFatalRuntimeError } = useFatalRuntimeError();
const {
    reports: runtimeErrorReports,
    clearRuntimeErrorReports,
    discardPendingDiagnostics,
    resendPendingDiagnosticOnce,
} = useRuntimeErrorReports();
let diagnosticsConsentBusy: string | null = null;
const { presentFailureToast } = useFailureToast();

const settingsSaveFailurePresentation = computed<IFailurePresentation | null>(() => {
    const capture = settingsSaveFailure.value;
    if (!capture) {
        return null;
    }
    return {
        ...capture,
        title: t('status.saveFailed'),
        description:
            settingsSaveError.value?.name === 'QuotaExceededError'
                ? t('errors.settings.storageFull')
                : settingsSaveError.value?.name === 'SecurityError' || settingsSaveError.value?.name === 'NotAllowedError'
                  ? t('errors.settings.storageUnavailable')
                  : t('errors.settings.save'),
        ...(settingsSaveError.value ? { technicalDetails: `${settingsSaveError.value.name}: ${settingsSaveError.value.message}` } : {}),
    };
});

// Every save that ends failed is told, a retried one too; its receipt keeps
// it one toast while it is still showing.
watch(
    [settingsSaveFailurePresentation, settingsSaveStatus],
    ([presentation, status]) => {
        if (presentation && status === 'failed') {
            presentFailureToast({
                ...presentation,
                actions: [
                    {
                        label: t('common.retry'),
                        color: 'primary',
                        onClick: () => {
                            void saveSettings();
                        },
                    },
                ],
            });
        }
    },
    { immediate: true },
);

const route = useRoute();
const standaloneWebAppEnabled = useRuntimeConfig().public.standaloneWebAppEnabled;
const showStandaloneWebAppMetadata = computed(() => standaloneWebAppEnabled && !isElectronRoutePath(route.path));
const colorMode = useColorMode();
const localeHead = useLocaleHead({
    dir: true,
    lang: true,
    seo: true,
});
const DEV_RELOAD_EVENT_KEY = 'evb-viewer:dev:last-vite-reload-event';
const fatalRuntimeTitle = computed(() =>
    fatalRuntimeError.value?.kind === 'startup' ? t('errors.runtime.startupTitle') : t('errors.runtime.title'),
);
const fatalRuntimeDescription = computed(() =>
    fatalRuntimeError.value?.kind === 'startup' ? t('errors.runtime.startupDescription') : t('errors.runtime.description'),
);
const pendingDiagnosticConsentReport = computed(() =>
    isLoaded.value && settings.value.clientDiagnosticsPreference === 'unknown'
        ? (runtimeErrorReports.value.find((report) => report.pendingDiagnostic?.isLive) ?? null)
        : null,
);
const {
    copied: recentlyCopiedFatalDetail,
    copy: copyFatalDetailToClipboard,
    isSupported: isFatalDetailClipboardSupported,
} = useClipboard({ copiedDuring: 1500 });
let appReadyDispatched = false;

// A runtime error is told like any other failure: once when it first
// happens, and again (the toast pulses) each time it repeats.
const toldRuntimeReportCounts = new Map<string, number>();
watch(
    runtimeErrorReports,
    (reports) => {
        for (const report of reports) {
            if (!report.failure || toldRuntimeReportCounts.get(report.id) === report.count) {
                continue;
            }
            toldRuntimeReportCounts.set(report.id, report.count);
            presentFailureToast({
                failure: report.failure,
                title: report.title,
                description: report.detail || t('errors.runtime.reportDescription'),
                ...(report.technicalDetails ? { technicalDetails: report.technicalDetails } : {}),
            });
        }
        if (reports.length === 0) {
            toldRuntimeReportCounts.clear();
        }
    },
    { immediate: true },
);

// The first report the user may send asks beside its failure toast and
// stays until they answer or decide in Settings; a newer toast that pushes it
// out of the stack does not end the question, so it comes back.
const consentToastId = (report: IRuntimeErrorReport) => `${DIAGNOSTICS_CONSENT_TOAST_PREFIX}${report.id}`;
watch([pendingDiagnosticConsentReport, () => toast.toasts.value.map((entry) => entry.id)], ([report, shownIds], previous) => {
    const previousReport = previous?.[0];
    if (previousReport && previousReport.id !== report?.id) {
        toast.remove(consentToastId(previousReport));
    }
    if (!report || shownIds.includes(consentToastId(report))) {
        return;
    }
    toast.add({
        id: consentToastId(report),
        close: false,
        color: 'info',
        icon: 'i-ph-info',
        title: t('errors.runtime.diagnosticsConsentTitle'),
        description: t('errors.runtime.diagnosticsConsentDescription'),
        duration: Number.POSITIVE_INFINITY,
        progress: false,
        actions: [
            {
                label: t('errors.runtime.diagnosticsConsentGrant'),
                color: 'primary',
                onClick: () => {
                    void grantDiagnosticsConsent(report);
                },
            },
            {
                label: t('errors.runtime.diagnosticsConsentDeny'),
                color: 'neutral',
                variant: 'outline',
                onClick: () => denyDiagnosticsConsent(report),
            },
        ],
    });
});

async function copyText(value: string, copyToClipboard: (value: string) => Promise<void>, isClipboardSupported: boolean) {
    if (!import.meta.client || !isClipboardSupported) {
        return false;
    }
    try {
        await copyToClipboard(value);
        return true;
    } catch (error) {
        BrowserLogger.warn('runtime-errors', 'Failed to copy runtime error report', error);
        return false;
    }
}

async function handleCopyFatalRuntimeDetail() {
    const detail = fatalRuntimeError.value?.detail;
    if (!detail) {
        return;
    }
    await copyText(detail, copyFatalDetailToClipboard, isFatalDetailClipboardSupported.value);
}

async function grantDiagnosticsConsent(report: IRuntimeErrorReport) {
    const lease = report.pendingDiagnostic;
    if (diagnosticsConsentBusy !== null || !lease?.isLive || settings.value.clientDiagnosticsPreference !== 'unknown') {
        return;
    }

    diagnosticsConsentBusy = report.id;
    const presentationRoute = route.fullPath;
    const previousPreference = settings.value.clientDiagnosticsPreference;
    updateSetting('clientDiagnosticsPreference', 'granted');
    const saved = await saveSettings();
    if (!saved) {
        settings.value = {
            ...settings.value,
            clientDiagnosticsPreference: previousPreference,
        };
        setRendererDiagnosticsPreference(previousPreference);
    } else {
        const preferenceAfterSave: string = settings.value.clientDiagnosticsPreference;
        if (
            preferenceAfterSave === 'granted' &&
            route.fullPath === presentationRoute &&
            runtimeErrorReports.value.some((candidate) => candidate.id === report.id && candidate.pendingDiagnostic?.isLive)
        ) {
            resendPendingDiagnosticOnce();
        }
    }
    diagnosticsConsentBusy = null;
}

function denyDiagnosticsConsent(report: IRuntimeErrorReport) {
    if (diagnosticsConsentBusy !== null) {
        return;
    }

    diagnosticsConsentBusy = report.id;
    updateSetting('clientDiagnosticsPreference', 'denied');
    discardPendingDiagnostics();
    void saveSettings().finally(() => {
        diagnosticsConsentBusy = null;
    });
}

watch(
    () => colorMode.value,
    async (_colorMode, _previous, onCleanup) => {
        if (!import.meta.client) {
            return;
        }
        let cancelled = false;
        onCleanup(() => {
            cancelled = true;
        });
        await nextTick();
        await waitForVisualFrames();
        if (cancelled) {
            return;
        }

        // Hidden workspace tabs are retained with v-show. Some Chromium builds can
        // leave their composited layers painted in the prior color scheme until a
        // layout event occurs, so make the theme commit an explicit layout epoch.
        document.documentElement.getBoundingClientRect();
        window.dispatchEvent(new Event('resize'));
    },
);

let unmounted = false;

useEventListener('pagehide', clearRuntimeErrorReports);

onBeforeUnmount(() => {
    unmounted = true;
    clearRuntimeErrorReports();
    while (hostEnvironmentUnsubscribers.length > 0) {
        const unsubscribe = hostEnvironmentUnsubscribers.pop();
        try {
            unsubscribe?.();
        } catch (error) {
            BrowserLogger.warn('host-env', 'Failed to unsubscribe host environment listener', error);
        }
    }
});

watch(
    () => route.fullPath,
    () => {
        clearRuntimeErrorReports();
    },
    { flush: 'sync' },
);

colorMode.preference = settings.value.theme;

setPreferenceFromSettings(settings.value);

watch(
    () => settings.value.uiScale,
    () => {
        setPreferenceFromSettings(settings.value);
    },
);

useHead(() => ({
    htmlAttrs: {
        ...localeHead.value.htmlAttrs,
        dir: 'ltr',
        'data-shell-runtime': isElectronRoutePath(route.path) ? 'desktop' : 'browser',
        'data-platform': uiHostSnapshot.value.platform,
        style: `--app-ui-scale: ${uiEffectiveScale.value};`,
        class: settings.value.theme,
    },
    meta: [
        ...(localeHead.value.meta ?? []),
        ...(showStandaloneWebAppMetadata.value
            ? [
                  { name: 'apple-mobile-web-app-capable', content: 'yes' },
                  { name: 'apple-mobile-web-app-status-bar-style', content: 'black-translucent' },
              ]
            : []),
    ],
    link: [
        ...(localeHead.value.link ?? []),
        ...(showStandaloneWebAppMetadata.value ? [{ rel: 'manifest' as const, href: '/manifest.webmanifest' }] : []),
    ],
}));

function dispatchAppReady() {
    if (typeof window === 'undefined' || appReadyDispatched) {
        return;
    }
    appReadyDispatched = true;
    window.__appReady = true;
    window.__appReadyAt = Date.now();
    window.dispatchEvent(new Event('evb:app-ready'));
    traceRendererStartup('evb:app-ready dispatched');
}

// The startup overlay yields to the fatal dialog at once, and main reveals the
// window instead of waiting for its startup deadline. Without the bridge only
// the overlay hears it; main's deadline covers that window.
function publishStartupFailure() {
    window.dispatchEvent(new Event('evb:startup-failed'));
    if (hasElectronPlatformBridge()) {
        getWindowTabsCapability().notifyRendererReady({
            phase: 'failed',
            reason: 'renderer-error',
        });
    }
}

function installViteReloadDiagnostics() {
    if (!import.meta.dev || typeof window === 'undefined') {
        return;
    }

    try {
        const rawPreviousEvent = window.sessionStorage.getItem(DEV_RELOAD_EVENT_KEY);
        if (rawPreviousEvent) {
            const previousEvent: unknown = JSON.parse(rawPreviousEvent);
            BrowserLogger.debug('dev-reload', 'Previous Vite reload event (persisted)', previousEvent);
            window.sessionStorage.removeItem(DEV_RELOAD_EVENT_KEY);
        }
    } catch {
        // sessionStorage may be unavailable or contain invalid JSON
    }

    const hot = import.meta.hot;

    if (typeof hot?.on !== 'function') {
        return;
    }

    hot.on('vite:beforeFullReload', (payload: unknown) => {
        const event = {
            timestamp: Date.now(),
            event: 'vite:beforeFullReload',
            payload,
        };

        BrowserLogger.debug('dev-reload', 'Vite announced full reload', event);
        try {
            window.sessionStorage.setItem(DEV_RELOAD_EVENT_KEY, JSON.stringify(event));
        } catch {
            // sessionStorage may be unavailable
        }
    });

    hot.on('vite:error', (payload: unknown) => {
        BrowserLogger.error('dev-reload', 'Vite HMR error event received', payload, { code: 'RENDERER_DEVELOPMENT_HMR_FAILED' });
    });
}

installViteReloadDiagnostics();

// `settings` is seeded from the persisted locale cookie before the authoritative
// load resolves, so the message chunk can download during the bridge/settings wait
// instead of after it. The real switch still happens once settings are loaded.
function prefetchPersistedLocaleMessages() {
    if (locale.value === settings.value.locale) {
        return;
    }

    void loadLocaleMessages(settings.value.locale).catch((error) => {
        BrowserLogger.debug('i18n', 'Speculative locale message prefetch failed', error);
    });
}

onMounted(async () => {
    prefetchPersistedLocaleMessages();
    try {
        hostEnvironmentUnsubscribers.push(
            onBrowserDocumentPersistenceWarning(({ fileName, error }) => {
                BrowserLogger.warn('browser-storage', 'Document remains available only in memory', {
                    fileName,
                    error,
                });
                toast.add({
                    color: 'warning',
                    title: t('errors.file.browserStorageTitle'),
                    description: t('errors.file.browserStorageDescription', { name: fileName }),
                });
            }),
        );
        if (shouldPreferDesktopPlatform(route.path, isDesktopRuntime.value) && !hasElectronPlatformBridge()) {
            const presentation = getOrCaptureRendererBootstrapFailure({
                error: new Error('Electron preload bridge is unavailable during app bootstrap.'),
                key: 'electron-preload-bridge',
                message: 'App bootstrap failed',
                section: 'loader',
                title: t('errors.runtime.title'),
            });
            setFatalRuntimeError('startup', presentation);
            publishStartupFailure();
            return;
        }

        applyUiScaleToDocument(uiEffectiveScale.value, uiHostSnapshot.value);
        const unsubscribeHostEnvironment = attachHostEnvironmentListener();
        hostEnvironmentUnsubscribers.push(unsubscribeHostEnvironment);
        void refreshHostSnapshot();
        let settingsRecoveryNotice;
        if (hasElectronPlatformBridge()) {
            // Main already loaded settings before window creation, so both IPC
            // calls can overlap safely without waiting on sequential round-trips.
            [, settingsRecoveryNotice] = await Promise.all([loadSettings(), getSettingsCapability().getRecoveryNotice()]);
        } else {
            await loadSettings();
            if (unmounted) {
                return;
            }
            settingsRecoveryNotice = await getSettingsCapability().getRecoveryNotice();
        }
        if (unmounted) {
            return;
        }
        if (settingsRecoveryNotice) {
            toast.add({
                color: 'warning',
                title: t('settings.title'),
                description: settingsRecoveryNotice.quarantinePath
                    ? t('errors.settings.recoveredWithPath', { path: settingsRecoveryNotice.quarantinePath })
                    : settingsRecoveryNotice.reason === 'unsupported' && !hasElectronPlatformBridge()
                      ? t('errors.settings.newerVersion')
                      : t('errors.settings.recovered'),
            });
        }
        setPreferenceFromSettings(settings.value);
        if (locale.value !== settings.value.locale) {
            await setLocale(settings.value.locale);
            if (unmounted) {
                return;
            }
        }
        colorMode.preference = settings.value.theme;
        traceRendererStartup('app bootstrap settings and locale ready');
        await nextTick();
        await waitForVisualFrames();
        if (unmounted) {
            return;
        }
        markStartupMetricOnce('evb:shell-interactive');
        dispatchAppReady();
    } catch (error) {
        if (unmounted) {
            return;
        }
        const presentation = getOrCaptureRendererBootstrapFailure({
            error,
            key: 'app-bootstrap',
            message: 'App bootstrap failed',
            section: 'loader',
            title: t('errors.runtime.title'),
        });
        setFatalRuntimeError('startup', presentation);
        publishStartupFailure();
    }
});
</script>
