<template>
    <DefineUpdates>
        <section class="app-inspector-section settings-band">
            <SettingsUpdatesPanel
                :focus-updates="focusUpdates && isLoaded"
                :is-check-in-progress="isCheckInProgress"
                :is-changing-channel="isChangingChannel"
                :channel-state="channelState"
                :app-version="appVersion"
                @channel="handleUpdateChannel"
                :status="updatesStatus"
                @check="handleCheckForUpdates"
                @download="handleDownloadUpdate"
                @defer="deferUpdate"
                @install="handleInstallUpdate"
                @skip="handleSkipUpdate"
            />
        </section>
    </DefineUpdates>
    <!-- Settings that could not load leave the page empty; it says so in place. -->
    <div
        v-if="!isLoaded || settingsLoadFailed"
        class="settings-state"
        :role="settingsLoadFailed ? 'alert' : 'status'"
        aria-live="polite"
    >
        <UIcon
            :name="settingsLoadFailed ? 'i-ph-warning-circle' : 'i-ph-circle-notch'"
            :class="['settings-state-icon', { 'animate-spin motion-reduce:animate-none': !settingsLoadFailed }]"
        />
        <p>{{ settingsLoadFailed ? t('errors.settings.load') : t('common.loading') }}</p>
        <UButton
            v-if="settingsLoadFailed"
            color="neutral"
            variant="outline"
            :label="t('common.retry')"
            @click="retrySettingsLoad"
        />
    </div>

    <div
        class="settings-grid"
        :aria-busy="!isLoaded"
        :inert="!isLoaded ? true : undefined"
    >
        <section class="app-inspector-section settings-band">
            <SettingsGeneralPanel
                :settings="settings"
                :locale-items="localeItems"
                :selected-flag-icon="selectedFlagIcon"
                :show-windows-scale-help="isDesktopRuntime && hostSnapshot.platform === 'win32'"
                @update:author-name="updateSettingSafely('authorName', $event)"
                @update:suppress-unencrypted-save-notice="updateSettingSafely('suppressUnencryptedSaveNotice', $event)"
                @update:theme="applyTheme"
                @update:locale="applyLocale"
                @update:ui-scale="updateSettingSafely('uiScale', $event)"
            />
        </section>

        <!-- On Android keep the target near General, with room below to
             scroll its heading to the top even on a tall phone. -->
        <ReuseUpdates v-if="systemInstaller && isUpdateSupported" />

        <section class="app-inspector-section settings-band">
            <SettingsViewerDefaultsPanel
                :settings="settings"
                :zoom-preset-items="zoomPresetItems"
                :view-mode-items="viewModeItems"
                :scroll-mode-items="scrollModeItems"
                :tab-memory-policy-items="tabMemoryPolicyItems"
                :annotation-color-swatches="annotationColorSwatches"
                @update:zoom-preset="applyZoomPreset"
                @update:view-mode="applyViewMode"
                @update:scroll-mode="applyScrollMode"
                @update:remember-document-view="updateSettingSafely('rememberDocumentView', $event)"
                @update:tab-memory-policy="applyTabMemoryPolicy"
                @update:annotation-color="updateSettingSafely('defaultAnnotationColor', $event)"
                @update:optimize-pdf-on-save-as="updateSettingSafely('optimizePdfOnSaveAs', $event)"
            />
        </section>

        <section class="app-inspector-section settings-band">
            <SettingsPerformancePanel
                :settings="settings"
                @update:performance-mode="applyPerformanceMode"
            />
        </section>

        <section class="app-inspector-section settings-band">
            <SettingsPrivacyPanel
                :settings="settings"
                :show-usage-count="isDesktopRuntime"
                @update:client-diagnostics-preference="applyClientDiagnosticsPreference"
                @update:usage-count-enabled="updateSettingSafely('usageCountEnabled', $event)"
            />
        </section>

        <section class="app-inspector-section settings-band">
            <SettingsShortcutsPanel
                :open="openDisclosures.includes('keyboardShortcuts')"
                :description="shortcutsDescription"
                :items="shortcutItems"
                @update:open="setDisclosure('keyboardShortcuts', $event)"
            />
        </section>

        <ReuseUpdates v-if="!systemInstaller && isUpdateSupported" />

        <!-- Keep the async-hydrating agent MCP panel below static panels so
             provider/status expansion cannot shift Shortcuts or Updates controls. -->
        <section
            v-if="isDesktopRuntime"
            class="app-inspector-section settings-band"
        >
            <SettingsAgentPanel
                :assistant-panel-enabled="settings.assistantPanelEnabled"
                :status="agentMcpStatus"
                :is-busy="isAgentMcpBusy"
                @update:assistant-panel-enabled="updateAssistantPanelEnabled"
                @set-enabled="setAgentMcpEnabled"
                @refresh="refreshAgentMcpStatus"
                @open-install="openAgentMcpInstall"
            />
        </section>

        <section class="app-inspector-section settings-band">
            <div class="settings-section settings-about">
                <div class="settings-about-copy">
                    <h2 class="settings-section-title app-inspector-title">{{ t('settings.aboutTitle') }}</h2>
                    <p class="settings-about-version">
                        {{ t('about.version', { version: appVersion }) }}
                        <UBadge
                            v-if="channelState?.buildChannel === 'nightly'"
                            size="xs"
                            variant="subtle"
                            >{{ t('updates.nightly') }}</UBadge
                        >
                    </p>
                    <p class="settings-field-hint app-inspector-note">{{ t('settings.aboutDescription') }}</p>
                </div>
                <NuxtLink
                    class="settings-about-link"
                    to="/about"
                >
                    <span>{{ t('settings.openAbout') }}</span>
                    <UIcon
                        name="i-ph-arrow-right"
                        aria-hidden="true"
                    />
                </NuxtLink>
            </div>
        </section>
    </div>
</template>

<script setup lang="ts">
import { createReusableTemplate } from '@vueuse/core';
import { usesSystemUpdateInstaller } from '@app/utils/platform';
import type { TAppUpdateChannel } from '@contracts/updatesPlatformFeature';
import type { ISettingsData, TAppLocale, TAppTheme, TDefaultZoomPreset, TTabMemoryPolicy, TPdfViewMode } from '@contracts/shared';
import type { TPerformanceMode } from '@contracts/hostResourceProfile';
import type { IAgentMcpIntegrationStatus } from '@contracts/agent';
import type { IExpectedOutcome } from '@contracts/diagnostics/failureReceipt';
import { ANNOTATION_COLOR_SWATCHES } from '@app/constants/pdfColors';
import type { IFailurePresentation } from '@app/composables/useFailureToast';
import { useFailureToast } from '@app/composables/useFailureToast';
import { useUiScale } from '@app/composables/useUiScale';
import { LOCALE_DEFINITIONS } from '@i18n-core';
import { BrowserLogger } from '@app/utils/browserLogger';
import { createDisposalFlag } from '@app/utils/createDisposalFlag';
import { getErrorMessage } from '@app/utils/error';
import { getAgentCapability } from '@app/utils/getAgentCapability';
import { getShellCapability } from '@app/utils/getShellCapability';
import { captureAssistantFailure, getAssistantExpectedOutcome } from '@app/modules/agent-panel/public/assistantFailure';
import type { TAssistantFailureAction } from '@app/modules/agent-panel/public/assistantFailure';
import SettingsAgentPanel from '@app/components/settings/SettingsAgentPanel.vue';
import SettingsGeneralPanel from '@app/components/settings/SettingsGeneralPanel.vue';
import SettingsPerformancePanel from '@app/components/settings/SettingsPerformancePanel.vue';
import SettingsPrivacyPanel from '@app/components/settings/SettingsPrivacyPanel.vue';
import SettingsShortcutsPanel from '@app/components/settings/SettingsShortcutsPanel.vue';
import SettingsUpdatesPanel from '@app/components/settings/SettingsUpdatesPanel.vue';
import SettingsViewerDefaultsPanel from '@app/components/settings/SettingsViewerDefaultsPanel.vue';
import { useShortcutHelpItems } from '@app/constants/shortcuts';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { setRendererDiagnosticsPreference } from '@app/utils/failureReporter';
import type { TSettingsDisclosure } from '@app/types/startSection';
// The panels hand these classes to Nuxt UI slots through `:ui`. Slot
// elements do not carry a panel's scope attribute, so the classes are global.
import '@app/assets/css/settings-panel-shared.css';

const [DefineUpdates, ReuseUpdates] = createReusableTemplate();
const systemInstaller = usesSystemUpdateInstaller();
const { focusUpdates = false } = defineProps<{ focusUpdates?: boolean }>();
const openDisclosures = defineModel<TSettingsDisclosure[]>('openDisclosures', { default: () => [] });

function setDisclosure(disclosure: TSettingsDisclosure, open: boolean) {
    openDisclosures.value = open ? [...openDisclosures.value, disclosure] : openDisclosures.value.filter((item) => item !== disclosure);
}

const { isDesktopRuntime } = useRuntimeEnvironment();
const { hostSnapshot } = useUiScale();
const appVersion = resolveRendererAppVersion();
const LOCALE_FLAGS = {
    en: 'i-circle-flags-gb',
    ru: 'i-circle-flags-ru',
    fr: 'i-circle-flags-fr',
    de: 'i-circle-flags-de',
    es: 'i-circle-flags-es',
    it: 'i-circle-flags-it',
    pt: 'i-circle-flags-pt',
    'pt-BR': 'i-circle-flags-br',
    nl: 'i-circle-flags-nl',
} as const satisfies Record<TAppLocale, string>;
const LOCALE_OPTION_DEFINITIONS = LOCALE_DEFINITIONS.map((localeDefinition) => ({
    value: localeDefinition.code,
    label: localeDefinition.name,
    icon: LOCALE_FLAGS[localeDefinition.code],
})) satisfies ReadonlyArray<{
    value: TAppLocale;
    label: string;
    icon: string;
}>;
const ZOOM_PRESET_OPTION_DEFINITIONS = [
    {
        value: 'fit-width',
        labelKey: 'zoom.fitWidth',
        label: null,
    },
    {
        value: 'fit-height',
        labelKey: 'zoom.fitHeight',
        label: null,
    },
    {
        value: '100',
        labelKey: null,
        label: '100%',
    },
    {
        value: '125',
        labelKey: null,
        label: '125%',
    },
    {
        value: '150',
        labelKey: null,
        label: '150%',
    },
] as const satisfies ReadonlyArray<{
    value: TDefaultZoomPreset;
    labelKey: string | null;
    label: string | null;
}>;
const VIEW_MODE_OPTION_DEFINITIONS = [
    {
        value: 'single',
        labelKey: 'zoom.singlePage',
    },
    {
        value: 'facing',
        labelKey: 'zoom.facingPages',
    },
    {
        value: 'facing-first-single',
        labelKey: 'zoom.facingWithFirstSingle',
    },
] as const satisfies ReadonlyArray<{
    value: TPdfViewMode;
    labelKey: string;
}>;
const TAB_MEMORY_POLICY_OPTION_DEFINITIONS = [
    {
        value: 'conservative',
        labelKey: 'settings.tabMemoryConservative',
    },
    {
        value: 'aggressive',
        labelKey: 'settings.tabMemoryAggressive',
    },
] as const satisfies ReadonlyArray<{
    value: TTabMemoryPolicy;
    labelKey: string;
}>;
const SUPPORTED_LOCALES: ReadonlySet<string> = new Set<TAppLocale>(LOCALE_OPTION_DEFINITIONS.map((option) => option.value));
const DEFAULT_ZOOM_PRESETS: ReadonlySet<string> = new Set<TDefaultZoomPreset>(ZOOM_PRESET_OPTION_DEFINITIONS.map((option) => option.value));
const DEFAULT_VIEW_MODES: ReadonlySet<string> = new Set<TPdfViewMode>(VIEW_MODE_OPTION_DEFINITIONS.map((option) => option.value));
const TAB_MEMORY_POLICIES: ReadonlySet<string> = new Set<TTabMemoryPolicy>(
    TAB_MEMORY_POLICY_OPTION_DEFINITIONS.map((option) => option.value),
);
const PERFORMANCE_MODES: ReadonlySet<string> = new Set<TPerformanceMode>(['auto', 'low', 'medium', 'high']);

const { t, setLocale } = useTypedI18n();
const colorMode = useColorMode();
const toast = useToast();
const { presentFailureToast } = useFailureToast();
const { settings, isLoaded, loadOrThrow, settingsLoadError, settingsLoadFailure, save, updateSetting } = useSettings();
const { discardPendingDiagnostics, resendPendingDiagnosticOnce } = useRuntimeErrorReports();
const {
    channelState,
    isChangingChannel,
    setUpdateChannel,
    checkForUpdates,
    deferUpdate,
    downloadUpdate,
    ensureInitialized: ensureUpdatesInitialized,
    installUpdateNow,
    isCheckInProgress,
    isUpdateSupported,
    skipUpdateVersion,
    status: updatesStatus,
} = useAppUpdates();

const selectedFlagIcon = computed(() => LOCALE_FLAGS[settings.value.locale]);
const annotationColorSwatches = ANNOTATION_COLOR_SWATCHES;
const agentMcpRuntime = shallowRef<Omit<IAgentMcpIntegrationStatus, 'enabled'> | null>(null);
const agentMcpStatus = computed(
    () =>
        agentMcpRuntime.value && {
            ...agentMcpRuntime.value,
            enabled: settings.value.agentMcpEnabled,
        },
);
const isAgentMcpBusy = ref(false);
const settingsLoadPending = ref(false);
const settingsLoadFailed = computed(() => !isLoaded.value && !settingsLoadPending.value && settingsLoadFailure.value !== null);
let assistantPanelPreferenceSave: Promise<boolean> | null = null;
let diagnosticsPreferenceSave: Promise<boolean> | null = null;

const settingsLoadFailurePresentation = computed<IFailurePresentation | null>(() => {
    const capture = settingsLoadFailure.value;
    if (!settingsLoadFailed.value || !capture) {
        return null;
    }
    return {
        ...capture,
        title: t('errors.settings.load'),
        description: settingsLoadError.value ?? t('errors.runtime.description'),
    };
});

// Each failure is told once, with Retry for a save; a page that could not
// load also says so in place of its content.
watch(settingsLoadFailurePresentation, (presentation) => {
    if (presentation) {
        presentFailureToast(presentation);
    }
});
const lifecycle = createDisposalFlag();
const shortcutsDescription = computed(() =>
    isDesktopRuntime.value ? t('settings.shortcutsDescription') : t('settings.browserShortcutsDescription'),
);

const localeItems = computed(() =>
    LOCALE_OPTION_DEFINITIONS.map((option) => ({
        label: option.label,
        value: option.value,
        icon: option.icon,
    })),
);

const zoomPresetItems = computed(() =>
    ZOOM_PRESET_OPTION_DEFINITIONS.map((option) => ({
        value: option.value,
        label: option.labelKey ? t(option.labelKey) : option.label,
    })),
);

const viewModeItems = computed(() =>
    VIEW_MODE_OPTION_DEFINITIONS.map((option) => ({
        value: option.value,
        label: t(option.labelKey),
    })),
);

const scrollModeItems = computed(() => [
    {
        value: true,
        label: t('settings.scrollContinuous'),
    },
    {
        value: false,
        label: t('settings.scrollPageByPage'),
    },
]);

const tabMemoryPolicyItems = computed(() =>
    TAB_MEMORY_POLICY_OPTION_DEFINITIONS.map((option) => ({
        value: option.value,
        label: t(option.labelKey),
    })),
);

const shortcutHelpItems = useShortcutHelpItems();
const shortcutItems = computed(() =>
    shortcutHelpItems.value.map((item) => ({
        id: item.labelKey,
        label: t(item.labelKey),
        keys: item.keys,
    })),
);

async function retrySettingsLoad() {
    if (settingsLoadPending.value) {
        return;
    }
    settingsLoadPending.value = true;
    try {
        await loadOrThrow();
    } catch {
        // Load failure state is derived from settingsLoadFailure once the attempt finishes.
    } finally {
        settingsLoadPending.value = false;
    }
}

function updateSettingSafely<K extends keyof ISettingsData>(key: K, value: ISettingsData[K]) {
    if (!isLoaded.value) {
        return;
    }
    updateSetting(key, value);
}

function restoreDiagnosticsPreference(preference: ISettingsData['clientDiagnosticsPreference']) {
    settings.value = {
        ...settings.value,
        clientDiagnosticsPreference: preference,
    };
    setRendererDiagnosticsPreference(preference);
}

async function applyClientDiagnosticsPreference(preference: ISettingsData['clientDiagnosticsPreference']) {
    if (!isLoaded.value || diagnosticsPreferenceSave) {
        return;
    }

    const previousPreference = settings.value.clientDiagnosticsPreference;
    if (preference !== 'granted') {
        // updateSetting changes the live gate synchronously. Dispose the old
        // presentation before the persistence request is started.
        updateSetting('clientDiagnosticsPreference', preference);
        discardPendingDiagnostics();
        diagnosticsPreferenceSave = save().finally(() => {
            diagnosticsPreferenceSave = null;
        });
        await diagnosticsPreferenceSave;
        return;
    }

    updateSetting('clientDiagnosticsPreference', preference);
    diagnosticsPreferenceSave = save().finally(() => {
        diagnosticsPreferenceSave = null;
    });
    const saved = await diagnosticsPreferenceSave;
    if (lifecycle.isDisposed()) {
        return;
    }
    if (!saved) {
        restoreDiagnosticsPreference(previousPreference);
        return;
    }
    if (settings.value.clientDiagnosticsPreference === 'granted') {
        resendPendingDiagnosticOnce();
    }
}

function applyTheme(theme: TAppTheme) {
    if (!isLoaded.value) {
        return;
    }
    colorMode.preference = theme;
    updateSetting('theme', theme);
}

function readSelectValue(payload: string | { value: string }) {
    return typeof payload === 'string' ? payload : payload.value;
}

function isDefaultZoomPreset(value: string): value is TDefaultZoomPreset {
    return DEFAULT_ZOOM_PRESETS.has(value);
}

function isPdfViewMode(value: string): value is TPdfViewMode {
    return DEFAULT_VIEW_MODES.has(value);
}

function isAppLocale(value: string): value is TAppLocale {
    return SUPPORTED_LOCALES.has(value);
}

function isTabMemoryPolicy(value: string): value is TTabMemoryPolicy {
    return TAB_MEMORY_POLICIES.has(value);
}

function isPerformanceMode(value: string): value is TPerformanceMode {
    return PERFORMANCE_MODES.has(value);
}

function applyZoomPreset(preset: string | { value: string }) {
    if (!isLoaded.value) {
        return;
    }
    const value = readSelectValue(preset);
    if (isDefaultZoomPreset(value)) {
        updateSetting('defaultZoomPreset', value);
    }
}

function applyViewMode(mode: string | { value: string }) {
    if (!isLoaded.value) {
        return;
    }
    const value = readSelectValue(mode);
    if (isPdfViewMode(value)) {
        updateSetting('defaultViewMode', value);
    }
}

function applyScrollMode(mode: boolean | { value: boolean }) {
    updateSettingSafely('defaultContinuousScroll', typeof mode === 'boolean' ? mode : mode.value);
}

function applyTabMemoryPolicy(policy: string | { value: string }) {
    if (!isLoaded.value) {
        return;
    }
    const value = readSelectValue(policy);
    if (isTabMemoryPolicy(value)) {
        updateSetting('tabMemoryPolicy', value);
    }
}

function applyPerformanceMode(mode: string | { value: string }) {
    if (!isLoaded.value) {
        return;
    }
    const value = readSelectValue(mode);
    if (isPerformanceMode(value)) {
        updateSetting('performanceMode', value);
    }
}

async function applyLocale(locale: string | { value: string }) {
    if (!isLoaded.value) {
        return;
    }
    const code = readSelectValue(locale);
    if (isAppLocale(code)) {
        await setLocale(code);
        updateSetting('locale', code);
    }
}

async function handleUpdateChannel(channel: TAppUpdateChannel) {
    const failure = await setUpdateChannel(channel);
    if (lifecycle.isDisposed()) {
        return;
    }
    if (failure === 'nightly-unavailable') {
        toast.add({ color: 'warning', title: t('updates.nightlyUnavailable') });
    } else if (failure) {
        presentFailureToast({ ...failure, title: t('updates.channelSaveFailed') });
    }
}

function handleCheckForUpdates() {
    void checkForUpdates();
}

function handleDownloadUpdate() {
    void downloadUpdate();
}

function handleInstallUpdate() {
    void installUpdateNow();
}

function handleSkipUpdate() {
    void skipUpdateVersion();
}

async function updateAssistantPanelEnabled(enabled: boolean) {
    if (!isLoaded.value) {
        return;
    }
    updateSetting('assistantPanelEnabled', enabled);
    assistantPanelPreferenceSave = save().finally(() => {
        assistantPanelPreferenceSave = null;
    });
    await assistantPanelPreferenceSave;
}

function showExpectedAssistantOutcome(action: TAssistantFailureAction, expected: IExpectedOutcome, description: string) {
    BrowserLogger.warn('settings', 'Assistant settings operation was not completed', {
        action,
        expected,
    });
    toast.add({
        color: 'warning',
        title: t('settings.agentMcpStatusError'),
        description,
    });
}

function presentAssistantFailure(error: unknown, action: TAssistantFailureAction, logMessage: string) {
    const expected = getAssistantExpectedOutcome(error);
    if (expected) {
        showExpectedAssistantOutcome(action, expected, getErrorMessage(error) || t('settings.agentMcpUnavailable'));
        return;
    }

    presentFailureToast(
        captureAssistantFailure(error, {
            action,
            section: 'settings',
            logMessage,
            title: t('settings.agentMcpStatusError'),
        }),
    );
}

async function refreshAgentMcpStatus() {
    if (!isDesktopRuntime.value || isAgentMcpBusy.value) {
        return;
    }

    isAgentMcpBusy.value = true;
    try {
        await getAgentCapability().getMcpIntegrationStatus();
    } catch (error) {
        if (lifecycle.isDisposed()) {
            return;
        }
        presentAssistantFailure(error, 'mcp-refresh', 'Failed to refresh agent MCP integration status');
    } finally {
        if (!lifecycle.isDisposed()) {
            isAgentMcpBusy.value = false;
        }
    }
}

async function setAgentMcpEnabled(enabled: boolean) {
    if (!isDesktopRuntime.value || isAgentMcpBusy.value) {
        return;
    }

    isAgentMcpBusy.value = true;
    try {
        const result = await getAgentCapability().setMcpIntegrationEnabled(enabled);
        if (lifecycle.isDisposed()) {
            return;
        }
        if (!result.ok) {
            showExpectedAssistantOutcome(
                'mcp-update',
                {
                    kind: 'expected',
                    code: result.cancelled ? 'canceled' : 'temporarily-unavailable',
                },
                result.error ?? t('settings.agentMcpUnavailable'),
            );
        }
    } catch (error) {
        if (lifecycle.isDisposed()) {
            return;
        }
        presentAssistantFailure(error, 'mcp-update', 'Failed to update agent MCP integration status');
        try {
            await getAgentCapability().getMcpIntegrationStatus();
        } catch (statusError) {
            BrowserLogger.warn('settings', 'Failed to refresh agent MCP status after update failure', { statusError });
        }
    } finally {
        if (!lifecycle.isDisposed()) {
            isAgentMcpBusy.value = false;
        }
    }
}

function openAgentMcpInstall() {
    const installUrl = agentMcpStatus.value?.installUrl ?? 'https://developers.openai.com/codex/app';
    void getShellCapability()
        .openExternal(installUrl)
        .catch((error: unknown) => {
            if (lifecycle.isDisposed()) {
                return;
            }
            presentAssistantFailure(error, 'mcp-install', 'Failed to open agent MCP install URL');
        });
}

if (isDesktopRuntime.value) {
    const unsubscribe = getAgentCapability().onMcpIntegrationChanged?.((status) => {
        agentMcpRuntime.value = status;
    });
    onScopeDispose(() => unsubscribe?.());
}

onMounted(() => {
    if (!isLoaded.value) {
        void retrySettingsLoad();
    }
    void ensureUpdatesInitialized();
    if (isDesktopRuntime.value) {
        void refreshAgentMcpStatus();
    }
});

onBeforeUnmount(() => {
    lifecycle.dispose();
});
</script>

<style scoped>
.settings-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--app-space-3xl);
    margin-block-end: var(--app-space-12xl);
    color: var(--ui-text-muted);
    text-align: center;
}

.settings-state p {
    margin: 0;
}

.settings-state-icon {
    width: var(--app-space-16xl);
    height: var(--app-space-16xl);
    color: var(--ui-text-dimmed);
}

.settings-grid {
    display: flex;
    flex-direction: column;
    min-inline-size: 0;
    container-type: inline-size;
}

.settings-band {
    min-inline-size: 0;
}

.settings-band :deep([aria-haspopup='listbox']) {
    max-inline-size: 100%;
}

.settings-about {
    gap: var(--app-space-6xl);
}

.settings-about-copy {
    display: grid;
    gap: var(--app-space-sm);
}

.settings-about-version {
    margin: 0;
    color: var(--ui-text);
    font-size: var(--app-text-size-body-sm);
    font-variant-numeric: tabular-nums;
    font-weight: var(--app-font-weight-medium);
}

.settings-about-link {
    display: inline-flex;
    align-items: center;
    align-self: flex-start;
    gap: var(--app-space-lg);
    min-block-size: var(--app-control-height-sm);
    padding: var(--app-space-xs) var(--app-space-9xl);
    border: var(--app-hairline-height) solid var(--ui-border);
    border-radius: var(--app-control-radius);
    background: var(--ui-bg);
    color: var(--ui-text);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    text-decoration: none;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast);
}

.settings-about-link:hover {
    border-color: var(--app-control-active-hover-border);
    background: var(--app-toolbar-control-hover-bg);
}

.settings-about-link:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: 2px;

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: 2px;
    }
}

@media (pointer: coarse) {
    .settings-about-link {
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
