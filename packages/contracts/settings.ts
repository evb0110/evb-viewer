import {DEFAULT_LOCALE, resolveLocale, type TLocale} from '@i18n-core';
import {isBoolean, isString} from 'es-toolkit/predicate';
import {trim} from 'es-toolkit/string';
import type {ISettingsData} from '@contracts/shared';
import {parseClientDiagnosticsPreference} from '@contracts/diagnostics/diagnosticsPreference';
import type {TPerformanceMode} from '@contracts/hostResourceProfile';
import {isRecord} from '@contracts/runtimeGuards';

const DEFAULT_ANNOTATION_COLOR = '#ffd400';
const SETTINGS_SCHEMA_VERSION = 2;
const DEFAULT_ZOOM_PRESETS: ReadonlySet<string> = new Set<ISettingsData['defaultZoomPreset']>([
    'fit-width',
    'fit-height',
    '100',
    '125',
    '150',
]);
const DEFAULT_VIEW_MODES: ReadonlySet<string> = new Set<ISettingsData['defaultViewMode']>(['single', 'facing', 'facing-first-single']);
const UI_SCALE_PREFERENCES: ReadonlySet<string> = new Set<ISettingsData['uiScale']>(['auto', 'compact', 'default', 'comfortable', 'large']);
const TAB_MEMORY_POLICIES: ReadonlySet<string> = new Set<ISettingsData['tabMemoryPolicy']>(['conservative', 'aggressive']);
const PERFORMANCE_MODES: ReadonlySet<string> = new Set<TPerformanceMode>(['auto', 'low', 'medium', 'high']);
const MAX_AUTHOR_NAME_LENGTH = 256;
const MAX_SKIPPED_UPDATE_VERSION_LENGTH = 128;

type TSettingsSaveManagedKey = 'agentMcpEnabled' | 'skippedUpdateVersion';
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
    'tabMemoryPolicy',
    'performanceMode',
    'optimizePdfOnSaveAs',
    'assistantPanelEnabled',
    'clientDiagnosticsPreference',
    'suppressDefaultViewerPrompt',
    'suppressUnencryptedSaveNotice',
] as const satisfies readonly TSettingsSaveKey[];

const SETTINGS_SAVE_KEY_SET: ReadonlySet<string> = new Set(SETTINGS_SAVE_KEYS);

export function isSettingsSaveKey(key: string): key is TSettingsSaveKey {
    return SETTINGS_SAVE_KEY_SET.has(key);
}

export function pickSettingsSavePatch(settings: ISettingsData): TSettingsSavePatch {
    const patch: TSettingsSavePatch = {};
    for (const key of SETTINGS_SAVE_KEYS) {
        if (Object.hasOwn(settings, key)) {
            Object.assign(patch, {[key]: settings[key]});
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
    rememberDocumentView: false,
    equalizePageWidths: false,
    defaultAnnotationColor: DEFAULT_ANNOTATION_COLOR,
    uiScale: 'auto',
    tabMemoryPolicy: 'conservative',
    performanceMode: 'auto',
    optimizePdfOnSaveAs: false,
    assistantPanelEnabled: false,
    agentMcpEnabled: false,
    clientDiagnosticsPreference: 'unknown',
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
        ...(typeof value.quarantinePath === 'string' ? {quarantinePath: value.quarantinePath} : {}),
    };
}

export function assertSupportedSettingsSchema(raw: unknown): asserts raw is unknown {
    if (!isRecord(raw)) {
        return;
    }

    const version = raw.version;
    if (typeof version === 'number' && Number.isFinite(version) && version > DEFAULT_SETTINGS.version) {
        throw new UnsupportedSettingsSchemaError(version);
    }
}

function isDefaultZoomPreset(value: string): value is ISettingsData['defaultZoomPreset'] {
    return DEFAULT_ZOOM_PRESETS.has(value);
}

function isDefaultViewMode(value: string): value is ISettingsData['defaultViewMode'] {
    return DEFAULT_VIEW_MODES.has(value);
}

function isUiScalePreference(value: string): value is ISettingsData['uiScale'] {
    return UI_SCALE_PREFERENCES.has(value);
}

/** Carries the stored UI scale to a window's preload, so the first layout can use it. */
export const UI_SCALE_PREFERENCE_ARGUMENT_PREFIX = '--evb-ui-scale-preference=';

/** Carries the resolved startup window theme (`'light' | 'dark'`) to preload so the startup overlay matches the window surface. */
export const STARTUP_THEME_ARGUMENT_PREFIX = '--evb-startup-theme=';

export function decodeUiScalePreference(value: unknown): ISettingsData['uiScale'] | null {
    return isString(value) && isUiScalePreference(value) ? value : null;
}

export function decodeStartupTheme(value: unknown): ISettingsData['theme'] | null {
    return value === 'light' || value === 'dark' ? value : null;
}

function isTabMemoryPolicy(value: string): value is ISettingsData['tabMemoryPolicy'] {
    return TAB_MEMORY_POLICIES.has(value);
}

function isPerformanceMode(value: string): value is TPerformanceMode {
    return PERFORMANCE_MODES.has(value);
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

function normalizeDefaultZoomPreset(value: unknown): ISettingsData['defaultZoomPreset'] {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.defaultZoomPreset;
    }

    return isDefaultZoomPreset(value) ? value : DEFAULT_SETTINGS.defaultZoomPreset;
}

function normalizeDefaultViewMode(value: unknown): ISettingsData['defaultViewMode'] {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.defaultViewMode;
    }

    return isDefaultViewMode(value) ? value : DEFAULT_SETTINGS.defaultViewMode;
}

function normalizeDefaultAnnotationColor(value: unknown) {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.defaultAnnotationColor;
    }

    const normalized = trim(value).toLowerCase();
    return isHexColor(normalized) ? normalized : DEFAULT_SETTINGS.defaultAnnotationColor;
}

function normalizeUiScale(value: unknown): ISettingsData['uiScale'] {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.uiScale;
    }

    return isUiScalePreference(value) ? value : DEFAULT_SETTINGS.uiScale;
}

function normalizeTabMemoryPolicy(value: unknown): ISettingsData['tabMemoryPolicy'] {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.tabMemoryPolicy;
    }

    return isTabMemoryPolicy(value) ? value : DEFAULT_SETTINGS.tabMemoryPolicy;
}

export function normalizePerformanceMode(value: unknown): TPerformanceMode {
    if (!isString(value)) {
        return DEFAULT_SETTINGS.performanceMode;
    }

    return isPerformanceMode(value) ? value : DEFAULT_SETTINGS.performanceMode;
}

export function sanitizeSettings(raw: unknown): ISettingsData {
    const value = isRecord(raw) ? raw : null;
    const settings: ISettingsData = {
        version: typeof value?.version === 'number' && Number.isFinite(value.version) ? value.version : DEFAULT_SETTINGS.version,
        authorName: normalizeBoundedString(value?.authorName, MAX_AUTHOR_NAME_LENGTH),
        theme: normalizeTheme(value?.theme),
        locale: normalizeLocale(value?.locale),
        defaultZoomPreset: normalizeDefaultZoomPreset(value?.defaultZoomPreset),
        defaultViewMode: normalizeDefaultViewMode(value?.defaultViewMode),
        defaultContinuousScroll: isBoolean(value?.defaultContinuousScroll)
            ? value.defaultContinuousScroll
            : DEFAULT_SETTINGS.defaultContinuousScroll,
        rememberDocumentView: value?.rememberDocumentView === true,
        equalizePageWidths: value?.equalizePageWidths === true,
        defaultAnnotationColor: normalizeDefaultAnnotationColor(value?.defaultAnnotationColor),
        uiScale: normalizeUiScale(value?.uiScale),
        tabMemoryPolicy: normalizeTabMemoryPolicy(value?.tabMemoryPolicy),
        performanceMode: normalizePerformanceMode(value?.performanceMode),
        optimizePdfOnSaveAs: value?.optimizePdfOnSaveAs === true,
        assistantPanelEnabled: isBoolean(value?.assistantPanelEnabled)
            ? value.assistantPanelEnabled
            : DEFAULT_SETTINGS.assistantPanelEnabled,
        agentMcpEnabled: isBoolean(value?.agentMcpEnabled) ? value.agentMcpEnabled : DEFAULT_SETTINGS.agentMcpEnabled,
        clientDiagnosticsPreference: parseClientDiagnosticsPreference(value?.clientDiagnosticsPreference),
    };
    if (isBoolean(value?.suppressDefaultViewerPrompt)) {
        settings.suppressDefaultViewerPrompt = value.suppressDefaultViewerPrompt;
    }
    if (isBoolean(value?.suppressUnencryptedSaveNotice)) {
        settings.suppressUnencryptedSaveNotice = value.suppressUnencryptedSaveNotice;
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

const SETTINGS_STORAGE_KNOWN_KEYS: ReadonlySet<string> = new Set([...SETTINGS_SAVE_KEYS, 'agentMcpEnabled', 'skippedUpdateVersion']);

function sanitizeSettingsForStorage(raw: unknown): ISettingsData {
    const sanitized = sanitizeSettings(raw);
    if (!isRecord(raw)) {
        return sanitized;
    }

    for (const [key, value] of Object.entries(raw)) {
        if (!SETTINGS_STORAGE_KNOWN_KEYS.has(key)) {
            Object.assign(sanitized, {[key]: value});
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
