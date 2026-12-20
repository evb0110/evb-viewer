<template>
    <DefineUpdates>
        <section
            v-show="matches.updates"
            class="app-inspector-section settings-band"
        >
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
        <AppIcon
            :name="settingsLoadFailed ? 'i-ph-warning-circle' : 'i-ph-circle-notch'"
            :class="['settings-state-icon', { 'app-spin': !settingsLoadFailed }]"
        />
        <p>{{ settingsLoadFailed ? t('errors.settings.load') : t('common.loading') }}</p>
        <AppButton
            v-if="settingsLoadFailed"
            color="neutral"
            variant="outline"
            :label="t('common.retry')"
            @click="retrySettingsLoad"
        />
    </div>

    <div
        v-if="isLoaded"
        class="settings-filter"
    >
        <AppSearchInput
            v-model="query"
            type="search"
            icon="i-ph-magnifying-glass"
            :aria-label="t('settings.search')"
            :placeholder="t('settings.search')"
            @keydown.esc.stop="query = ''"
        />
    </div>
    <p
        v-if="isLoaded && !hasMatches"
        class="settings-empty"
        role="status"
        >{{ t('searchResults.noResults') }}</p
    >
    <div
        class="settings-grid"
        :aria-busy="!isLoaded"
        :inert="!isLoaded ? true : undefined"
    >
        <section
            v-show="matches.general"
            class="app-inspector-section settings-band"
        >
            <SettingsGeneralPanel
                :settings="settings"
                :locale-items="localeItems"
                :selected-flag-icon="selectedFlagIcon"
                :show-title-bar-setting="isDesktopRuntime"
                @update:system-title-bar="updateSettingSafely('systemTitleBar', $event)"
                :show-windows-scale-help="isDesktopRuntime && hostSnapshot.platform === 'win32'"
                @update:author-name="updateSettingSafely('authorName', $event)"
                @update:theme="applyTheme"
                @update:locale="applyLocale"
                @update:ui-scale="updateSettingSafely('uiScale', $event)"
            />
        </section>

        <!-- On Android keep the target near General, with room below to
             scroll its heading to the top even on a tall phone. -->
        <ReuseUpdates v-if="systemInstaller && isUpdateSupported" />

        <section
            v-show="matches.viewer"
            class="app-inspector-section settings-band"
        >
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
            />
        </section>

        <section
            v-show="matches.save"
            class="app-inspector-section settings-band"
        >
            <SettingsSavePanel
                :settings="settings"
                @update:optimize-pdf-on-save-as="updateSettingSafely('optimizePdfOnSaveAs', $event)"
                @update:suppress-unencrypted-save-notice="updateSettingSafely('suppressUnencryptedSaveNotice', $event)"
            />
        </section>

        <section
            v-show="matches.penTablet"
            class="app-inspector-section settings-band"
        >
            <SettingsPenTabletPanel
                :settings="settings"
                @update:pen-tablet-mode="updateSettingSafely('penTabletMode', $event)"
                @update:pen-pressure="updateSettingSafely('penPressure', $event)"
            />
        </section>

        <section
            v-show="matches.performance"
            class="app-inspector-section settings-band"
        >
            <SettingsPerformancePanel
                :settings="settings"
                @update:performance-mode="applyPerformanceMode"
            />
        </section>

        <section
            v-show="matches.privacy"
            class="app-inspector-section settings-band"
        >
            <SettingsPrivacyPanel
                :settings="settings"
                :show-usage-count="isDesktopRuntime"
                @update:client-diagnostics-preference="applyClientDiagnosticsPreference"
                @update:usage-count-enabled="updateSettingSafely('usageCountEnabled', $event)"
            />
        </section>

        <section
            v-show="matches.shortcuts"
            class="app-inspector-section settings-band"
        >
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
            v-show="matches.assistant"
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

        <section
            v-show="matches.about"
            class="app-inspector-section settings-band"
        >
            <div class="settings-section settings-about">
                <div class="settings-about-copy">
                    <h2 class="settings-section-title app-inspector-title">{{ t('settings.aboutTitle') }}</h2>
                    <p class="settings-about-version">
                        {{ t('about.version', { version: appVersion }) }}
                        <AppBadge
                            v-if="channelState?.buildChannel === 'nightly'"
                            size="xs"
                            variant="subtle"
                            >{{ t('updates.nightly') }}</AppBadge
                        >
                    </p>
                    <p class="settings-field-hint app-inspector-note">{{ t('settings.aboutDescription') }}</p>
                </div>
                <NuxtLink
                    class="settings-about-link"
                    to="/about"
                >
                    <span>{{ t('settings.openAbout') }}</span>
                    <AppIcon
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
import { matchUiLabels } from '@app/utils/matchUiLabels';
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
import SettingsPenTabletPanel from '@app/components/settings/SettingsPenTabletPanel.vue';
import SettingsPerformancePanel from '@app/components/settings/SettingsPerformancePanel.vue';
import SettingsPrivacyPanel from '@app/components/settings/SettingsPrivacyPanel.vue';
import SettingsSavePanel from '@app/components/settings/SettingsSavePanel.vue';
import SettingsShortcutsPanel from '@app/components/settings/SettingsShortcutsPanel.vue';
import SettingsUpdatesPanel from '@app/components/settings/SettingsUpdatesPanel.vue';
import SettingsViewerDefaultsPanel from '@app/components/settings/SettingsViewerDefaultsPanel.vue';
import { useShortcutHelpItems } from '@app/constants/shortcuts';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { setRendererDiagnosticsPreference } from '@app/utils/failureReporter';
import type { TSettingsDisclosure } from '@app/types/startSection';
// The panels style parts of shared controls (labels, select values) by
// data-slot. Those elements do not carry a panel's scope attribute, so the
// rules are global.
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

// Select values are strings; the setting is whether scrolling is continuous.
const scrollModeItems = computed(() => [
    {
        value: 'continuous' as const,
        label: t('settings.scrollContinuous'),
    },
    {
        value: 'paged' as const,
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

// Filter whole sections. Keep them mounted so changing the query cannot
// dispose an update transfer, an unsaved provider form or a shortcut list.
const query = ref('');
const matches = computed(() => {
    const includes = matchUiLabels(query.value);
    return {
        general: includes(
            t('settings.general'),
            t('settings.author'),
            t('settings.authorDescription'),
            t('settings.theme'),
            t('settings.themeLight'),
            t('settings.themeDark'),
            t('settings.language'),
            ...(isDesktopRuntime.value ? [t('settings.systemTitleBar')] : []),
            t('settings.uiScale'),
            t('settings.uiScaleAuto'),
            t('settings.uiScaleCompact'),
            t('settings.uiScaleDefault'),
            t('settings.uiScaleComfortable'),
            t('settings.uiScaleLarge'),
            ...localeItems.value.map(({ label }) => label),
        ),
        viewer: includes(
            t('settings.viewerDefaults'),
            t('settings.defaultZoom'),
            t('settings.defaultViewMode'),
            t('settings.defaultScrollMode'),
            t('settings.rememberDocumentView'),
            t('settings.defaultAnnotationColor'),
            t('settings.tabMemoryPolicy'),
            ...[...viewModeItems.value, ...scrollModeItems.value, ...zoomPresetItems.value, ...tabMemoryPolicyItems.value].map(
                ({ label }) => label,
            ),
        ),
        save: includes(
            t('settings.pdfSaveAs'),
            t('settings.optimizePdfOnSaveAs'),
            t('settings.optimizePdfOnSaveAsDescription'),
            t('settings.suppressUnencryptedSaveNotice'),
            t('settings.suppressUnencryptedSaveNoticeDescription'),
        ),
        penTablet: includes(
            t('settings.penTablet'),
            t('annotations.penTabletMode'),
            t('annotations.penTabletModeDescription'),
            t('settings.penPressure'),
            t('settings.penPressureOff'),
            t('settings.penPressureNormal'),
            t('settings.penPressureStrong'),
        ),
        performance: includes(
            t('settings.performance'),
            t('settings.performanceMode'),
            t('settings.performanceDescription'),
            t('settings.performanceModeDescription'),
        ),
        privacy: includes(
            t('settings.privacy'),
            t('settings.clientDiagnostics'),
            t('settings.clientDiagnosticsDescription'),
            isDesktopRuntime.value ? t('settings.usageCount') : '',
        ),
        shortcuts: includes(
            t('settings.shortcuts'),
            shortcutsDescription.value,
            ...shortcutItems.value.flatMap(({ label, keys }) => [label, ...keys]),
        ),
        updates: isUpdateSupported.value && includes(t('settings.updates'), t('settings.checkForUpdates'), t('updates.channel')),
        assistant:
            isDesktopRuntime.value &&
            includes(t('settings.assistantPanel'), t('settings.agentMcp'), t('settings.agentMcpDescription'), t('assistant.providers')),
        about: includes(t('settings.aboutTitle'), t('settings.aboutDescription'), t('settings.openAbout'), appVersion),
    };
});
const hasMatches = computed(() => Object.values(matches.value).some(Boolean));

// A menu jump to Updates must also reveal a section hidden by a filter.
watch(
    () => focusUpdates,
    (focus) => {
        if (focus) {
            query.value = '';
        }
    },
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

function applyScrollMode(continuous: boolean) {
    updateSettingSafely('defaultContinuousScroll', continuous);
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
    color: var(--app-text-muted);
    text-align: center;
}

.settings-state p {
    margin: 0;
}

.settings-state-icon {
    width: var(--app-space-16xl);
    height: var(--app-space-16xl);
    color: var(--app-text-dimmed);
}

.settings-filter {
    position: sticky;
    inset-block-start: 0;
    z-index: var(--app-z-local-sticky);
    display: flex;
    padding-block: var(--app-space-sm) var(--app-space-9xl);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
    background: var(--app-start-bg);
}

.settings-filter > * {
    width: min(100%, var(--app-content-width-sm));
}

.settings-empty {
    margin-block-start: var(--app-space-12xl);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body);
}

.settings-grid {
    display: flex;
    flex-direction: column;
    min-inline-size: 0;
    container-type: inline-size;
}

.settings-band {
    min-inline-size: 0;
    padding-block: var(--app-space-15xl);
    scroll-margin-block-start: var(--app-overlay-header-height);
}

.settings-band :deep(input),
.settings-band :deep(button),
.settings-band :deep(fieldset) {
    scroll-margin-block-start: var(--app-overlay-header-height);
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
    color: var(--app-text);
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
    border: var(--app-hairline-height) solid var(--app-border);
    border-radius: var(--app-control-radius);
    background: var(--app-bg);
    color: var(--app-text);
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
    outline: 2px solid var(--app-primary);
    outline-offset: 2px;
}

@media (pointer: coarse) {
    .settings-about-link {
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
