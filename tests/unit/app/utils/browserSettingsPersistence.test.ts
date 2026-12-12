import { afterEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import {
    BROWSER_SETTINGS_COOKIE_KEY,
    expireLegacyBrowserSettingsCookie,
    isValidBrowserSettingsStoragePayload,
    isValidLegacyBrowserSettingsPayload,
    parseBrowserSettingsPayload,
    parseBrowserSettingsStoragePayload,
    readBrowserPerformanceModeSnapshot,
    serializeBrowserSettingsPayload,
} from '@app/utils/browserSettingsPersistence';
import { BROWSER_SETTINGS_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';

function expectedLegacySettingsCookieExpiry(secure = false) {
    return `${BROWSER_SETTINGS_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax${secure ? '; Secure' : ''}`;
}

function stubBrowserPersistence(
    options: {
        cookieValue?: string;
        protocol?: 'http:' | 'https:';
        storageValue?: string;
        throwOnGet?: boolean;
        throwOnSet?: boolean;
        localeValue?: string;
        themeValue?: string;
    } = {},
) {
    const storage = new Map<string, string>();
    if (options.storageValue !== undefined) {
        storage.set(BROWSER_SETTINGS_STORAGE_KEY, options.storageValue);
    }
    const cookieWrites: string[] = [];
    vi.stubGlobal('window', {
        localStorage: {
            getItem: (key: string) => {
                if (options.throwOnGet) {
                    throw new DOMException('Access is denied', 'SecurityError');
                }
                return storage.get(key) ?? null;
            },
            setItem: (key: string, value: string) => {
                if (options.throwOnSet) {
                    throw new Error('storage unavailable');
                }
                storage.set(key, value);
            },
        },
    });
    vi.stubGlobal('location', { protocol: options.protocol ?? 'http:' });
    vi.stubGlobal('document', {
        get cookie() {
            return [
                options.cookieValue === undefined ? null : `${BROWSER_SETTINGS_COOKIE_KEY}=${encodeURIComponent(options.cookieValue)}`,
                options.localeValue === undefined ? null : `i18n_redirected=${options.localeValue}`,
                options.themeValue === undefined ? null : `nuxt-color-mode=${options.themeValue}`,
            ]
                .filter((value): value is string => value !== null)
                .join('; ');
        },
        set cookie(value: string) {
            cookieWrites.push(value);
        },
    });
    return {
        cookieWrites,
        storage,
    };
}

describe('browserSettingsPersistence performanceMode', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('migrates an older payload with fields added after its schema version', () => {
        const olderPayload = JSON.stringify({
            version: 2,
            authorName: 'Older user',
            defaultZoomPreset: '150',
            defaultViewMode: 'facing',
            defaultContinuousScroll: false,
            defaultAnnotationColor: '#123456',
            optimizePdfOnSaveAs: true,
        });

        expect(isValidLegacyBrowserSettingsPayload(olderPayload)).toBe(true);
        expect(parseBrowserSettingsPayload(olderPayload)).toMatchObject({
            authorName: 'Older user',
            defaultZoomPreset: '150',
            defaultViewMode: 'facing',
            defaultContinuousScroll: false,
            defaultAnnotationColor: '#123456',
            optimizePdfOnSaveAs: true,
            equalizePageWidths: false,
            performanceMode: 'auto',
            uiScale: 'auto',
            tabMemoryPolicy: 'conservative',
        });
    });

    it('round-trips equalizePageWidths through browser persistence and rejects non-boolean values', () => {
        const serialized = serializeBrowserSettingsPayload({
            ...DEFAULT_SETTINGS,
            equalizePageWidths: true,
        });
        expect(isValidLegacyBrowserSettingsPayload(serialized)).toBe(true);
        expect(parseBrowserSettingsPayload(serialized).equalizePageWidths).toBe(true);

        const storagePayload = JSON.stringify({
            ...DEFAULT_SETTINGS,
            equalizePageWidths: true,
        });
        expect(isValidBrowserSettingsStoragePayload(storagePayload)).toBe(true);
        expect(parseBrowserSettingsStoragePayload(storagePayload)?.equalizePageWidths).toBe(true);

        const invalidStoragePayload = JSON.stringify({
            ...DEFAULT_SETTINGS,
            equalizePageWidths: 'true',
        });
        expect(isValidBrowserSettingsStoragePayload(invalidStoragePayload)).toBe(false);
        expect(parseBrowserSettingsStoragePayload(invalidStoragePayload)).toBeNull();
    });

    it('reads committed storage over a stale legacy cookie and writes nothing', () => {
        const storageValue = JSON.stringify({
            ...DEFAULT_SETTINGS,
            performanceMode: 'medium',
        });
        const browser = stubBrowserPersistence({
            cookieValue: serializeBrowserSettingsPayload({
                ...DEFAULT_SETTINGS,
                performanceMode: 'low',
            }),
            storageValue,
        });

        expect(readBrowserPerformanceModeSnapshot()).toBe('medium');
        expect(browser.storage.get(BROWSER_SETTINGS_STORAGE_KEY)).toBe(storageValue);
        expect(browser.cookieWrites).toEqual([]);
    });

    it('does not replace a future storage schema with a legacy cookie', () => {
        const futureSettings = JSON.stringify({
            version: DEFAULT_SETTINGS.version + 1,
            futureSetting: true,
        });
        const browser = stubBrowserPersistence({
            cookieValue: serializeBrowserSettingsPayload(DEFAULT_SETTINGS),
            storageValue: futureSettings,
        });

        expect(readBrowserPerformanceModeSnapshot()).toBe('auto');
        expect(browser.storage.get(BROWSER_SETTINGS_STORAGE_KEY)).toBe(futureSettings);
        expect(browser.cookieWrites).toEqual([]);
    });

    it('falls back from wrong-shaped storage to a valid legacy cookie', () => {
        const browser = stubBrowserPersistence({
            cookieValue: serializeBrowserSettingsPayload({
                ...DEFAULT_SETTINGS,
                performanceMode: 'high',
            }),
            storageValue: JSON.stringify({}),
        });

        expect(readBrowserPerformanceModeSnapshot()).toBe('high');
        expect(browser.storage.get(BROWSER_SETTINGS_STORAGE_KEY)).toBe('{}');
        expect(browser.cookieWrites).toEqual([]);
    });

    it('leaves malformed stored settings for the settings capability to reset and report', () => {
        const browser = stubBrowserPersistence({
            storageValue: '{"version": 2, "authorName": ',
            localeValue: 'ru',
            themeValue: 'dark',
        });

        expect(readBrowserPerformanceModeSnapshot()).toBe('auto');
        expect(browser.storage.get(BROWSER_SETTINGS_STORAGE_KEY)).toBe('{"version": 2, "authorName": ');
    });

    it.each([
        [
            'bootstrap',
            {
                localeValue: 'ru',
                themeValue: 'dark',
            },
        ],
        [
            'legacy',
            {
                cookieValue: serializeBrowserSettingsPayload({
                    ...DEFAULT_SETTINGS,
                    performanceMode: 'high',
                }),
            },
        ],
    ] as const)('writes nothing over unreadable storage with %s cookies', (_kind, cookies) => {
        const browser = stubBrowserPersistence({
            ...cookies,
            storageValue: JSON.stringify(DEFAULT_SETTINGS),
            throwOnGet: true,
        });

        readBrowserPerformanceModeSnapshot();
        expect(browser.storage.get(BROWSER_SETTINGS_STORAGE_KEY)).toBe(JSON.stringify(DEFAULT_SETTINGS));
        expect(browser.cookieWrites).toEqual([]);
    });

    it('adds Secure to legacy cookie expiry only over HTTPS', () => {
        const browser = stubBrowserPersistence({
            cookieValue: serializeBrowserSettingsPayload(DEFAULT_SETTINGS),
            protocol: 'https:',
        });

        expireLegacyBrowserSettingsCookie();
        expect(browser.cookieWrites).toEqual([expectedLegacySettingsCookieExpiry(true)]);
    });

    it('retains the request cookie when local storage migration fails', () => {
        const browser = stubBrowserPersistence({
            cookieValue: serializeBrowserSettingsPayload({
                ...DEFAULT_SETTINGS,
                performanceMode: 'low',
            }),
            throwOnSet: true,
        });

        expect(readBrowserPerformanceModeSnapshot()).toBe('low');
        expect(browser.cookieWrites).toEqual([]);
    });
});
