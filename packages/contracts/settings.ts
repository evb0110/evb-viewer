import { DEFAULT_LOCALE, resolveLocale, type TLocale } from '@i18n-core';
import { isBoolean, isString } from 'es-toolkit/predicate';
import { trim } from 'es-toolkit/string';
import type { ISettingsData } from '@contracts/shared';
import { parseClientDiagnosticsPreference } from '@contracts/diagnostics/diagnosticsPreference';
import type { TPerformanceMode } from '@contracts/hostResourceProfile';
import { RELEASE_CHANNELS } from '@contracts/releaseChannels.mjs';
import { isOneOf, isRecord } from '@contracts/runtimeGuards';

const DEFAULT_ANNOTATION_COLOR = '#ffd400';
const SETTINGS_SCHEMA_VERSION = 2;
const DEFAULT_ZOOM_PRESETS = [
    'fit-width',
    'fit-height',
    '100',
    '125',
    '150',
] as const satisfies readonly ISettingsData['defaultZoomPreset'][];
const DEFAULT_VIEW_MODES = ['single', 'facing', 'facing-first-single'] as const satisfies readonly ISettingsData['defaultViewMode'][];
const UI_SCALE_PREFERENCES = ['auto', 'compact', 'default', 'comfortable', 'large'] as const satisfies readonly ISettingsData['uiScale'][];
const TAB_MEMORY_POLICIES = ['conservative', 'aggressive'] as const satisfies readonly ISettingsData['tabMemoryPolicy'][];
export const PEN_PRESSURE_RESPONSES = ['off', 'normal', 'strong'] as const satisfies readonly NonNullable<ISettingsData['penPressure']>[];
const PERFORMANCE_MODES = ['auto', 'low', 'medium', 'high'] as const satisfies readonly TPerformanceMode[];
const MAX_AUTHOR_NAME_LENGTH = 256;
const MAX_SKIPPED_UPDATE_VERSION_LENGTH = 128;
const USAGE_DAY_KEY_PATTERN = /^\d{4}-\d{2}-\d{2}$/u;
const USAGE_WEEK_KEY_PATTERN = /^\d{4}-W\d{2}$/u;
const USAGE_MONTH_KEY_PATTERN = /^\d{4}-\d{2}$/u;

type TSettingsSaveManagedKey =
    | 'agentMcpEnabled'
    | 'updateChannel'
    | 'skippedUpdateVersion'
    | 'usageCountLastSentDay'
    | 'usageCountLastSentWeek'
    | 'usageCountLastSentMonth';
export type TSettingsSaveKey = Exclude<keyof ISettingsData, TSettingsSaveManagedKey>;
export type TSettingsSavePatch = Partial<Pick<ISettingsData, TSettingsSaveKey>>;

export type TSettingsRecoveryReason = 'corrupt' | 'unsupported' | 'unreadable';

export interface ISettingsRecoveryNotice {
    reason: TSettingsRecoveryReason;
    quarantinePath?: string;
}

export const SETTINGS_SAVE_KEYS = [
    'version',
    'authorName',
    'theme',
    'locale',
    'defaultZoomPreset',
    'defaultViewMode',
    'defaultContinuousScroll',
    'rememberDocumentView',
    'equalizePageWidths',
    'defaultAnnotationColor',
    'uiScale',
    'systemTitleBar',
    'tabMemoryPolicy',
    'performanceMode',
    'optimizePdfOnSaveAs',
    'assistantPanelEnabled',
    'clientDiagnosticsPreference',
    'usageCountEnabled',
    'suppressDefaultViewerPrompt',
    'suppressUnencryptedSaveNotice',
    'penTabletMode',
    'penPressure',
] as const satisfies readonly TSettingsSaveKey[];

const SETTINGS_SAVE_KEY_SET: ReadonlySet<string> = new Set(SETTINGS_SAVE_KEYS);

export function isSettingsSaveKey(key: string): key is TSettingsSaveKey {
    return SETTINGS_SAVE_KEY_SET.has(key);
}

export function pickSettingsSavePatch(settings: ISettingsData): TSettingsSavePatch {
    const patch: TSettingsSavePatch = {};
    for (const key of SETTINGS_SAVE_KEYS) {
        if (Object.hasOwn(settings, key)) {
            Object.assign(patch, { [key]: settings[key] });
        }
    }
    return patch;
}

export const DEFAULT_SETTINGS: ISettingsData = {
    version: SETTINGS_SCHEMA_VERSION,
    authorName: '',
    theme: 'light',
    locale: DEFAULT_LOCALE,
    defaultZoomPreset: 'fit-width',
    defaultViewMode: 'single',
    defaultContinuousScroll: true,
    rememberDocumentView: true,
    equalizePageWidths: false,
    defaultAnnotationColor: DEFAULT_ANNOTATION_COLOR,
    uiScale: 'auto',
    tabMemoryPolicy: 'conservative',
    performanceMode: 'auto',
    optimizePdfOnSaveAs: false,
    assistantPanelEnabled: false,
    agentMcpEnabled: false,
    clientDiagnosticsPreference: 'unknown',
    usageCountEnabled: true,
};

export class UnsupportedSettingsSchemaError extends Error {
    readonly code = 'unsupported-settings-schema' as const;
    readonly version: number;

    constructor(version: number) {
        super(`Settings schema version ${version} is newer than the supported version ${DEFAULT_SETTINGS.version}`);
        this.name = 'UnsupportedSettingsSchemaError';
        this.version = version;
    }
}

export function decodeSettingsRecoveryNotice(value: unknown): ISettingsRecoveryNotice | null {
    if (!isRecord(value) || (value.reason !== 'corrupt' && value.reason !== 'unsupported' && value.reason !== 'unreadable')) {
        return null;
    }
    return {
        reason: value.reason,
        ...(typeof value.quarantinePath === 'string' ? { quarantinePath: value.quarantinePath } : {}),
    };
}

export function assertSupportedSettingsSchema(raw: unknown): void {
    if (!isRecord(raw)) {
        return;
    }

    const version = raw.version;
    if (typeof version === 'number' && Number.isFinite(version) && version > DEFAULT_SETTINGS.version) {
        throw new UnsupportedSettingsSchemaError(version);
    }
}

/** Carries the stored UI scale to a window's preload, so the first layout can use it. */
export const UI_SCALE_PREFERENCE_ARGUMENT_PREFIX = '--evb-ui-scale-preference=';

/** Carries the resolved startup window theme (`'light' | 'dark'`) to preload so the startup overlay matches the window surface. */
export const STARTUP_THEME_ARGUMENT_PREFIX = '--evb-startup-theme=';

export function decodeUiScalePreference(value: unknown): ISettingsData['uiScale'] | null {
    return isOneOf(UI_SCALE_PREFERENCES, value) ? value : null;
}

export function decodeStartupTheme(value: unknown): ISettingsData['theme'] | null {
    return value === 'light' || value === 'dark' ? value : null;
}

export function normalizeTheme(theme: unknown): ISettingsData['theme'] {
    return theme === 'dark' ? 'dark' : 'light';
}

export function normalizeLocale(locale: unknown): TLocale {
    return resolveLocale(locale);
}

function isHexColor(value: string) {
    return /^#[\da-f]{6}$/iu.test(value.trim());
}

function normalizeBoundedString(value: unknown, maxLength: number) {
    if (!isString(value)) {
        return '';
    }

    return trim(value).slice(0, maxLength);
}

function normalizeDefaultAnnotationColor(value: unknown) {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.defaultAnnotationColor;
    }

    const normalized = trim(value).toLowerCase();
    return isHexColor(normalized) ? normalized : DEFAULT_SETTINGS.defaultAnnotationColor;
}

export function normalizePerformanceMode(value: unknown): TPerformanceMode {
    return isOneOf(PERFORMANCE_MODES, value) ? value : DEFAULT_SETTINGS.performanceMode;
}

export function sanitizeSettings(raw: unknown): ISettingsData {
    const value = isRecord(raw) ? raw : null;
    const settings: ISettingsData = {
        version: typeof value?.version === 'number' && Number.isFinite(value.version) ? value.version : DEFAULT_SETTINGS.version,
        authorName: normalizeBoundedString(value?.authorName, MAX_AUTHOR_NAME_LENGTH),
        theme: normalizeTheme(value?.theme),
        locale: normalizeLocale(value?.locale),
        defaultZoomPreset: isOneOf(DEFAULT_ZOOM_PRESETS, value?.defaultZoomPreset)
            ? value.defaultZoomPreset
            : DEFAULT_SETTINGS.defaultZoomPreset,
        defaultViewMode: isOneOf(DEFAULT_VIEW_MODES, value?.defaultViewMode) ? value.defaultViewMode : DEFAULT_SETTINGS.defaultViewMode,
        defaultContinuousScroll: isBoolean(value?.defaultContinuousScroll)
            ? value.defaultContinuousScroll
            : DEFAULT_SETTINGS.defaultContinuousScroll,
        rememberDocumentView: isBoolean(value?.rememberDocumentView) ? value.rememberDocumentView : DEFAULT_SETTINGS.rememberDocumentView,
        equalizePageWidths: value?.equalizePageWidths === true,
        defaultAnnotationColor: normalizeDefaultAnnotationColor(value?.defaultAnnotationColor),
        uiScale: isOneOf(UI_SCALE_PREFERENCES, value?.uiScale) ? value.uiScale : DEFAULT_SETTINGS.uiScale,
        tabMemoryPolicy: isOneOf(TAB_MEMORY_POLICIES, value?.tabMemoryPolicy) ? value.tabMemoryPolicy : DEFAULT_SETTINGS.tabMemoryPolicy,
        performanceMode: normalizePerformanceMode(value?.performanceMode),
        optimizePdfOnSaveAs: value?.optimizePdfOnSaveAs === true,
        assistantPanelEnabled: isBoolean(value?.assistantPanelEnabled)
            ? value.assistantPanelEnabled
            : DEFAULT_SETTINGS.assistantPanelEnabled,
        agentMcpEnabled: isBoolean(value?.agentMcpEnabled) ? value.agentMcpEnabled : DEFAULT_SETTINGS.agentMcpEnabled,
        clientDiagnosticsPreference: parseClientDiagnosticsPreference(value?.clientDiagnosticsPreference),
        usageCountEnabled: isBoolean(value?.usageCountEnabled) ? value.usageCountEnabled : DEFAULT_SETTINGS.usageCountEnabled,
    };
    if (isString(value?.usageCountLastSentDay) && USAGE_DAY_KEY_PATTERN.test(value.usageCountLastSentDay)) {
        settings.usageCountLastSentDay = value.usageCountLastSentDay;
    }
    if (isString(value?.usageCountLastSentWeek) && USAGE_WEEK_KEY_PATTERN.test(value.usageCountLastSentWeek)) {
        settings.usageCountLastSentWeek = value.usageCountLastSentWeek;
    }
    if (isString(value?.usageCountLastSentMonth) && USAGE_MONTH_KEY_PATTERN.test(value.usageCountLastSentMonth)) {
        settings.usageCountLastSentMonth = value.usageCountLastSentMonth;
    }
    if (isBoolean(value?.systemTitleBar)) {
        settings.systemTitleBar = value.systemTitleBar;
    }
    if (isBoolean(value?.suppressDefaultViewerPrompt)) {
        settings.suppressDefaultViewerPrompt = value.suppressDefaultViewerPrompt;
    }
    if (isBoolean(value?.suppressUnencryptedSaveNotice)) {
        settings.suppressUnencryptedSaveNotice = value.suppressUnencryptedSaveNotice;
    }
    if (isBoolean(value?.penTabletMode)) {
        settings.penTabletMode = value.penTabletMode;
    }
    if (isOneOf(PEN_PRESSURE_RESPONSES, value?.penPressure)) {
        settings.penPressure = value.penPressure;
    }
    if (isOneOf(RELEASE_CHANNELS, value?.updateChannel)) {
        settings.updateChannel = value.updateChannel;
    }
    const skippedUpdateVersion = normalizeBoundedString(value?.skippedUpdateVersion, MAX_SKIPPED_UPDATE_VERSION_LENGTH);
    if (skippedUpdateVersion) {
        settings.skippedUpdateVersion = skippedUpdateVersion;
    }
    return settings;
}

type TSettingsMigration = (settings: Record<string, unknown>) => Record<string, unknown>;

const SETTINGS_MIGRATIONS: Readonly<Record<number, TSettingsMigration>> = {
    1: (settings) => ({
        ...settings,
        performanceMode: settings.performanceMode ?? DEFAULT_SETTINGS.performanceMode,
        tabMemoryPolicy: settings.tabMemoryPolicy ?? DEFAULT_SETTINGS.tabMemoryPolicy,
        version: SETTINGS_SCHEMA_VERSION,
    }),
};

const SETTINGS_STORAGE_KNOWN_KEYS: ReadonlySet<string> = new Set([
    ...SETTINGS_SAVE_KEYS,
    'agentMcpEnabled',
    'updateChannel',
    'skippedUpdateVersion',
    'usageCountLastSentDay',
    'usageCountLastSentWeek',
    'usageCountLastSentMonth',
]);

function sanitizeSettingsForStorage(raw: unknown): ISettingsData {
    const sanitized = sanitizeSettings(raw);
    if (!isRecord(raw)) {
        return sanitized;
    }

    for (const [key, value] of Object.entries(raw)) {
        if (!SETTINGS_STORAGE_KNOWN_KEYS.has(key)) {
            Object.assign(sanitized, { [key]: value });
        }
    }
    return sanitized;
}

export function migrateSettings(raw: unknown): ISettingsData {
    const source = isRecord(raw) ? Object.fromEntries(Object.entries(raw)) : {};
    assertSupportedSettingsSchema(source);

    let version = typeof source.version === 'number' && Number.isInteger(source.version) && source.version >= 1 ? source.version : 1;
    let migrated = source;
    while (version < DEFAULT_SETTINGS.version) {
        const migration = SETTINGS_MIGRATIONS[version];
        if (!migration) {
            throw new Error(`Missing settings migration from version ${version}`);
        }
        migrated = migration(migrated);
        version += 1;
    }
    migrated.version = SETTINGS_SCHEMA_VERSION;
    return sanitizeSettingsForStorage(migrated);
}
