import { omit } from 'es-toolkit/object';
import {
    assertSupportedSettingsSchema,
    decodeUiScalePreference,
    DEFAULT_SETTINGS,
    migrateSettings,
    UnsupportedSettingsSchemaError,
} from '@contracts/settings';
import { isRecord } from '@contracts/runtimeGuards';
import type { ISettingsData, TAppLocale, TAppTheme, TUiScalePreference } from '@contracts/shared';
import type { TPerformanceMode } from '@contracts/hostResourceProfile';
import { DEFAULT_LOCALE, LOCALE_CODES, resolveLocale } from '@i18n-core';
import { safeDecodeURIComponent } from '@app/utils/browserSafe';
import { readLocalStorageItem } from '@app/utils/localStorage';
import { BROWSER_CAPABILITIES_COOKIE_KEY, BROWSER_SETTINGS_STORAGE_KEY, expireBrowserCookie } from '@app/utils/browserRuntimePersistence';
import * as v from 'valibot';

// Legacy cookie keys retained for one-release read-only migration and expiry.
export const BROWSER_SETTINGS_COOKIE_KEY = 'evb_viewer_settings';
export const BROWSER_THEME_COOKIE_KEY = 'nuxt-color-mode';
export const BROWSER_LOCALE_COOKIE_KEY = 'i18n_redirected';
export const BROWSER_UI_SCALE_COOKIE_KEY = 'evb_viewer_ui_scale';

type TBrowserSettingsCookiePayload = Omit<
    ISettingsData,
    | 'agentMcpEnabled'
    | 'clientDiagnosticsPreference'
    | 'usageCountEnabled'
    | 'usageCountLastSentDay'
    | 'usageCountLastSentWeek'
    | 'usageCountLastSentMonth'
    | 'theme'
    | 'locale'
>;
const SUPPORTED_LOCALES: ReadonlySet<string> = new Set<TAppLocale>(LOCALE_CODES);

function parseRawBrowserSettingsPayload(raw: unknown): Record<PropertyKey, unknown> | null {
    if (!raw) {
        return null;
    }

    if (isRecord(raw)) {
        return raw;
    }

    if (typeof raw !== 'string') {
        return null;
    }

    try {
        const parsed: unknown = JSON.parse(raw);
        return isRecord(parsed) ? parsed : null;
    } catch {
        return null;
    }
}

const settingsShapeFields = {
    version: v.pipe(
        v.number(),
        v.check((value) => Number.isInteger(value)),
        v.minValue(1),
        v.maxValue(DEFAULT_SETTINGS.version),
    ),
    authorName: v.string(),
    defaultZoomPreset: v.string(),
    defaultViewMode: v.string(),
    defaultContinuousScroll: v.boolean(),
    rememberDocumentView: v.optional(v.boolean()),
    equalizePageWidths: v.optional(v.boolean()),
    defaultAnnotationColor: v.string(),
    optimizePdfOnSaveAs: v.optional(v.boolean()),
    assistantPanelEnabled: v.optional(v.boolean()),
    agentMcpEnabled: v.optional(v.boolean()),
    suppressDefaultViewerPrompt: v.optional(v.boolean()),
    penTabletMode: v.optional(v.boolean()),
    penPressure: v.optional(v.string()),
    uiScale: v.optional(v.string()),
    tabMemoryPolicy: v.optional(v.string()),
    performanceMode: v.optional(v.string()),
    skippedUpdateVersion: v.optional(v.string()),
};
const legacyBrowserSettingsSchema = v.object(settingsShapeFields);
const browserSettingsStorageSchema = v.object({
    ...settingsShapeFields,
    locale: v.custom<TAppLocale>(isAppLocale),
    theme: v.picklist(['light', 'dark']),
});

export function isValidLegacyBrowserSettingsPayload(raw: unknown) {
    const payload = parseRawBrowserSettingsPayload(raw);
    return payload !== null && v.safeParse(legacyBrowserSettingsSchema, payload, { abortEarly: true }).success;
}

export function isValidBrowserSettingsStoragePayload(raw: unknown) {
    const payload = parseRawBrowserSettingsPayload(raw);
    return payload !== null && v.safeParse(browserSettingsStorageSchema, payload, { abortEarly: true }).success;
}

export function parseBrowserSettingsStoragePayload(raw: unknown): ISettingsData | null {
    const payload = parseRawBrowserSettingsPayload(raw);
    if (!payload || !v.safeParse(browserSettingsStorageSchema, payload, { abortEarly: true }).success) {
        return null;
    }
    return migrateSettings(payload);
}

export function assertSupportedBrowserSettingsPayload(raw: unknown) {
    assertSupportedSettingsSchema(parseRawBrowserSettingsPayload(raw));
}

export function isFutureBrowserSettingsPayload(raw: unknown) {
    try {
        assertSupportedBrowserSettingsPayload(raw);
        return false;
    } catch (error) {
        if (error instanceof UnsupportedSettingsSchemaError) {
            return true;
        }
        return false;
    }
}

function isAppLocale(value: unknown): value is TAppLocale {
    return typeof value === 'string' && SUPPORTED_LOCALES.has(value);
}

function isAppTheme(value: unknown): value is TAppTheme {
    return value === 'light' || value === 'dark';
}

function omitCookieBackedSettingsFields<T extends Record<PropertyKey, unknown> | null>(
    settings: T,
): Omit<
    NonNullable<T>,
    | 'clientDiagnosticsPreference'
    | 'usageCountEnabled'
    | 'usageCountLastSentDay'
    | 'usageCountLastSentWeek'
    | 'usageCountLastSentMonth'
    | 'theme'
    | 'locale'
> | null {
    if (!settings) {
        return null;
    }

    return omit(settings, [
        'theme',
        'locale',
        'clientDiagnosticsPreference',
        'usageCountEnabled',
        'usageCountLastSentDay',
        'usageCountLastSentWeek',
        'usageCountLastSentMonth',
    ]);
}

function parseStoredBrowserSettingsSnapshot(raw: string | null) {
    return raw === null ? null : parseBrowserSettingsStoragePayload(raw);
}

export function parseBrowserSettingsPayload(raw: unknown, fallback: Partial<ISettingsData> | null = null) {
    const rawSettings = parseRawBrowserSettingsPayload(raw);
    assertSupportedSettingsSchema(rawSettings);
    const parsed = omitCookieBackedSettingsFields(rawSettings);
    const normalizedFallback = fallback ? { ...fallback } : null;
    if (normalizedFallback && !isAppLocale(normalizedFallback.locale)) {
        delete normalizedFallback.locale;
    }
    if (normalizedFallback && !isAppTheme(normalizedFallback.theme)) {
        delete normalizedFallback.theme;
    }
    return migrateSettings({
        ...parsed,
        ...normalizedFallback,
    });
}

export function serializeBrowserSettingsPayload(settings: ISettingsData) {
    const sanitized = migrateSettings(settings);
    const payload: TBrowserSettingsCookiePayload = {
        version: sanitized.version,
        authorName: sanitized.authorName,
        defaultZoomPreset: sanitized.defaultZoomPreset,
        defaultViewMode: sanitized.defaultViewMode,
        defaultContinuousScroll: sanitized.defaultContinuousScroll,
        rememberDocumentView: sanitized.rememberDocumentView,
        equalizePageWidths: sanitized.equalizePageWidths,
        defaultAnnotationColor: sanitized.defaultAnnotationColor,
        uiScale: sanitized.uiScale,
        tabMemoryPolicy: sanitized.tabMemoryPolicy,
        performanceMode: sanitized.performanceMode,
        optimizePdfOnSaveAs: sanitized.optimizePdfOnSaveAs,
        assistantPanelEnabled: sanitized.assistantPanelEnabled,
    };
    if (sanitized.suppressDefaultViewerPrompt !== undefined) {
        payload.suppressDefaultViewerPrompt = sanitized.suppressDefaultViewerPrompt;
    }
    if (sanitized.suppressUnencryptedSaveNotice !== undefined) {
        payload.suppressUnencryptedSaveNotice = sanitized.suppressUnencryptedSaveNotice;
    }
    if (sanitized.penTabletMode !== undefined) {
        payload.penTabletMode = sanitized.penTabletMode;
    }
    if (sanitized.penPressure !== undefined) {
        payload.penPressure = sanitized.penPressure;
    }
    if (sanitized.skippedUpdateVersion !== undefined) {
        payload.skippedUpdateVersion = sanitized.skippedUpdateVersion;
    }
    return JSON.stringify(payload);
}

export function expireLegacyBrowserSettingsCookie() {
    expireBrowserCookie(BROWSER_SETTINGS_COOKIE_KEY);
}

export function expireLegacyBrowserBootstrapCookies() {
    for (const cookieKey of [
        BROWSER_THEME_COOKIE_KEY,
        BROWSER_LOCALE_COOKIE_KEY,
        BROWSER_UI_SCALE_COOKIE_KEY,
        BROWSER_CAPABILITIES_COOKIE_KEY,
    ]) {
        expireBrowserCookie(cookieKey);
    }
}

export function resolveBrowserNavigatorLocale(): TAppLocale {
    if (typeof navigator === 'undefined') {
        return DEFAULT_LOCALE;
    }
    const candidates = Array.isArray(navigator.languages) && navigator.languages.length > 0 ? navigator.languages : [navigator.language];
    for (const candidate of candidates) {
        if (typeof candidate === 'string' && candidate.trim().length > 0) {
            return resolveLocale(candidate);
        }
    }
    return DEFAULT_LOCALE;
}

/**
 * Synchronous initial browser settings snapshot read from canonical
 * localStorage (with one-release fallback to legacy cookies and browser
 * navigator locale) so the first rendered SPA frame uses the user's real theme,
 * scale, and locale without waiting for async capability startup.
 */
export function readBrowserInitialSettingsSnapshot(): ISettingsData {
    const storageRead = readLocalStorageItem(BROWSER_SETTINGS_STORAGE_KEY);
    const storageSnapshot = storageRead.status === 'present' ? storageRead.value : null;
    const cookieSnapshot = readBrowserSettingsCookies();
    const legacyCookie = cookieSnapshot?.rawSettings ?? null;
    // Settings a newer version wrote are not this version's to read.
    if (isFutureBrowserSettingsPayload(storageSnapshot) || isFutureBrowserSettingsPayload(legacyCookie)) {
        return { ...DEFAULT_SETTINGS };
    }
    const stored = parseStoredBrowserSettingsSnapshot(storageSnapshot);
    if (stored) {
        return stored;
    }
    if (cookieSnapshot) {
        const fallbackSettings: Partial<ISettingsData> = {
            ...cookieSnapshot.fallbackSettings,
            ...(cookieSnapshot.fallbackSettings.locale === undefined ? { locale: resolveBrowserNavigatorLocale() } : {}),
        };
        return parseBrowserSettingsPayload(
            legacyCookie !== null && isValidLegacyBrowserSettingsPayload(legacyCookie) ? legacyCookie : null,
            fallbackSettings,
        );
    }
    return {
        ...DEFAULT_SETTINGS,
        locale: resolveBrowserNavigatorLocale(),
    };
}

export function readBrowserSettingsCookies() {
    if (typeof document === 'undefined') {
        return null;
    }

    let rawSettings: string | null = null;
    let locale: TAppLocale | undefined;
    let theme: TAppTheme | undefined;
    let uiScale: TUiScalePreference | undefined;
    for (const cookie of document.cookie.split(';')) {
        const separatorIndex = cookie.indexOf('=');
        if (separatorIndex === -1) {
            continue;
        }

        const name = cookie.slice(0, separatorIndex).trim();
        const value = safeDecodeURIComponent(cookie.slice(separatorIndex + 1).trim());
        if (name === BROWSER_SETTINGS_COOKIE_KEY) {
            rawSettings = value;
        } else if (name === BROWSER_LOCALE_COOKIE_KEY && isAppLocale(value)) {
            locale = value;
        } else if (name === BROWSER_THEME_COOKIE_KEY && isAppTheme(value)) {
            theme = value;
        } else if (name === BROWSER_UI_SCALE_COOKIE_KEY) {
            const parsedUiScale = decodeUiScalePreference(value);
            if (parsedUiScale !== null) {
                uiScale = parsedUiScale;
            }
        }
    }

    if (rawSettings === null && locale === undefined && theme === undefined && uiScale === undefined) {
        return null;
    }

    return {
        rawSettings,
        fallbackSettings: {
            ...(locale === undefined ? {} : { locale }),
            ...(theme === undefined ? {} : { theme }),
            ...(uiScale === undefined ? {} : { uiScale }),
        } satisfies Partial<ISettingsData>,
    };
}

/**
 * The performance mode to start with, read before the settings capability
 * loads. It only reads: the capability migrates and writes settings, so this
 * early read never writes over settings another tab is installing.
 */
export function readBrowserPerformanceModeSnapshot(): TPerformanceMode {
    const storageRead = readLocalStorageItem(BROWSER_SETTINGS_STORAGE_KEY);
    const storageSnapshot = storageRead.status === 'present' ? storageRead.value : null;
    const cookieSnapshot = readBrowserSettingsCookies();
    const legacyCookie = cookieSnapshot?.rawSettings ?? null;
    // Settings a newer version wrote are not this version's to read.
    if (isFutureBrowserSettingsPayload(storageSnapshot) || isFutureBrowserSettingsPayload(legacyCookie)) {
        return DEFAULT_SETTINGS.performanceMode;
    }
    const stored = parseStoredBrowserSettingsSnapshot(storageSnapshot);
    if (stored) {
        return stored.performanceMode;
    }
    if (legacyCookie !== null && isValidLegacyBrowserSettingsPayload(legacyCookie)) {
        return parseBrowserSettingsPayload(legacyCookie, cookieSnapshot?.fallbackSettings).performanceMode;
    }
    return DEFAULT_SETTINGS.performanceMode;
}

/** Whether the legacy settings cookie belongs to a newer schema. */
export function hasFutureLegacyBrowserSettingsCookie() {
    return isFutureBrowserSettingsPayload(readBrowserSettingsCookies()?.rawSettings ?? null);
}
