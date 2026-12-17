import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, nextTick, ref, watch } from 'vue';
import type { EffectScope, Ref } from 'vue';
import type { StorageLike } from '@vueuse/core';
import { BROWSER_INSTALL_HINT_COOKIE_KEY, BROWSER_INSTALL_HINT_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';

const mocks = vi.hoisted(() => ({
    mountedCallbacks: [] as Array<() => void>,
    startAutoDismiss: vi.fn(),
    trackWebEvent: vi.fn(),
    useStorage: vi.fn(),
    useTimeoutFn: vi.fn(),
}));

vi.mock('@app/utils/trackWebEvent', () => ({
    trackWebEvent: mocks.trackWebEvent,
}));

vi.mock('vue', async (importOriginal) => ({
    ...(await importOriginal()),
    onMounted: (callback: () => void) => {
        mocks.mountedCallbacks.push(callback);
    },
}));

vi.mock('@vueuse/core', () => ({
    useStorage: mocks.useStorage,
    useTimeoutFn: mocks.useTimeoutFn,
}));

const browserStorage = new Map<string, string>();
const stateStore = new Map<string, Ref<unknown>>();
const cookieWrites: string[] = [];
const scopes: EffectScope[] = [];
let cookieHeader = '';

function readCookieFromHeader(key: string) {
    const prefix = `${key}=`;
    const match = cookieHeader
        .split(';')
        .map((part) => part.trim())
        .find((part) => part.startsWith(prefix));
    return match ? decodeURIComponent(match.slice(prefix.length)) : null;
}

function installBrowserGlobals() {
    const localStorage = {
        getItem: (key: string) => browserStorage.get(key) ?? null,
        setItem: (key: string, value: string) => {
            browserStorage.set(key, value);
        },
    };
    vi.stubGlobal('window', { localStorage });
    vi.stubGlobal('location', { protocol: 'https:' });
    vi.stubGlobal('document', {
        get cookie() {
            return cookieHeader;
        },
        set cookie(value: string) {
            cookieWrites.push(value);
            const [pair] = value.split(';');
            if (pair) {
                cookieHeader = pair;
            }
        },
    });
    vi.stubGlobal('useRuntimeConfig', () => ({ public: { landingUrl: 'https://evb-viewer.com' } }));
    vi.stubGlobal('useCookie', (key: string, options?: { default?: () => string | null }) =>
        ref(readCookieFromHeader(key) ?? options?.default?.() ?? null),
    );
    vi.stubGlobal('useState', <T>(key: string, init: () => T) => {
        const existing = stateStore.get(key);
        if (existing) {
            return existing;
        }
        const state = ref(init());
        stateStore.set(key, state);
        return state;
    });
}

async function createBrowserInstallHint(options: { runMount?: boolean } = {}) {
    const scope = effectScope();
    scopes.push(scope);
    const { useBrowserInstallHint } = await import('@app/modules/workspace-shell/composables/useBrowserInstallHint');
    const hint = scope.run(() => useBrowserInstallHint({ isBrowserRuntime: ref(true) }));
    if (!hint) {
        throw new Error('Failed to create browser install hint composable');
    }
    if (options.runMount !== false) {
        for (const callback of mocks.mountedCallbacks.splice(0)) {
            callback();
        }
        await nextTick();
    }
    return { hint };
}

describe('useBrowserInstallHint persistence', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        browserStorage.clear();
        stateStore.clear();
        cookieWrites.length = 0;
        mocks.mountedCallbacks.length = 0;
        cookieHeader = '';
        mocks.useStorage.mockImplementation((key: string, defaultValue: boolean, storage: StorageLike) => {
            const stored = storage.getItem(key);
            const state = ref(stored === null ? defaultValue : stored === 'true');
            watch(state, (value) => storage.setItem(key, String(value)), { flush: 'sync' });
            return state;
        });
        mocks.useTimeoutFn.mockReturnValue({ start: mocks.startAutoDismiss });
        installBrowserGlobals();
    });

    afterEach(() => {
        for (const scope of scopes.splice(0)) {
            scope.stop();
        }
        vi.unstubAllGlobals();
    });

    it('does not offer or persist the desktop promotion inside the installed Android shell', async () => {
        vi.stubGlobal('__EVB_ANDROID_SHELL__', true);
        const { hint } = await createBrowserInstallHint();
        expect(hint.browserInstallUrl.value).toBeUndefined();
        expect(hint.showBrowserInstallHint.value).toBe(false);
        expect(mocks.startAutoDismiss).not.toHaveBeenCalled();
        expect(cookieWrites).toEqual([]);
    });

    it('does not offer the desktop app on Windows 7, 8 or 8.1, which it does not support', async () => {
        vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Windows NT 6.1; Win64; x64; rv:115.0) Gecko/20100101 Firefox/115.0' });
        const { hint } = await createBrowserInstallHint();
        expect(hint.browserInstallUrl.value).toBeUndefined();
        expect(hint.showBrowserInstallHint.value).toBe(false);
    });

    it('offers the desktop app on Windows 10 and 11', async () => {
        vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:146.0) Gecko/20100101 Firefox/146.0' });
        const { hint } = await createBrowserInstallHint();
        expect(hint.browserInstallUrl.value).toBe('https://evb-viewer.com');
        expect(hint.showBrowserInstallHint.value).toBe(true);
    });

    it('migrates a legacy dismissal cookie into local storage and expires the cookie', async () => {
        cookieHeader = `${BROWSER_INSTALL_HINT_COOKIE_KEY}=1; unrelated=value`;

        const { hint } = await createBrowserInstallHint({ runMount: false });
        expect(hint.showBrowserInstallHint.value).toBe(false);

        for (const callback of mocks.mountedCallbacks.splice(0)) {
            callback();
        }
        await nextTick();

        expect(browserStorage.get(BROWSER_INSTALL_HINT_STORAGE_KEY)).toBe('true');
        expect(hint.showBrowserInstallHint.value).toBe(false);
        expect(cookieWrites).toEqual([`${BROWSER_INSTALL_HINT_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax; Secure`]);
    });

    it('persists a new manual dismissal in local storage without setting cookies', async () => {
        const { hint } = await createBrowserInstallHint();
        expect(hint.showBrowserInstallHint.value).toBe(true);

        hint.dismissBrowserInstallHint('manual');

        expect(browserStorage.get(BROWSER_INSTALL_HINT_STORAGE_KEY)).toBe('true');
        expect(hint.showBrowserInstallHint.value).toBe(false);
        expect(cookieWrites).toEqual([`${BROWSER_INSTALL_HINT_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax; Secure`]);
    });
});
