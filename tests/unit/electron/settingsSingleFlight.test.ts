import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { cast } from '@tests/helpers/cast';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type * as FsPromises from 'node:fs/promises';
import type * as Os from 'node:os';
import type * as ElectronTranslations from '@electron/te';

function deferred<T>() {
    let resolve: (value: T) => void = () => {};
    const promise = new Promise<T>((resolvePromise) => {
        resolve = resolvePromise;
    });
    return {
        promise,
        resolve,
    };
}

const mocks = vi.hoisted(() => ({
    readFile: vi.fn(),
    userInfo: vi.fn(),
    userDataPath: '',
    appWindows: [] as unknown[],
    trustedRendererUrl: 'evb-viewer://app/electron',
    setElectronLocale: vi.fn<typeof ElectronTranslations.setElectronLocale>(async () => undefined),
}));

vi.mock('electron', () => ({ app: { getPath: () => mocks.userDataPath } }));
vi.mock('@electron/config', () => ({ config: { renderer: { trustedUrl: mocks.trustedRendererUrl } } }));
vi.mock('@electron/menu', () => ({ updateRecentFilesMenu: vi.fn() }));
vi.mock('@electron/te', () => ({ setElectronLocale: mocks.setElectronLocale }));
vi.mock('@electron/window/registry', () => ({ getAllRegisteredAppWindows: () => mocks.appWindows }));

vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof FsPromises>();
    return {
        ...actual,
        readFile: (...args: Parameters<typeof actual.readFile>) => {
            if (args[0] === join(mocks.userDataPath, 'settings.json')) {
                return mocks.readFile(...args);
            }
            return Promise.reject(Object.assign(new Error('No such file'), { code: 'ENOENT' }));
        },
    };
});
vi.mock('node:os', async (importOriginal) => {
    const actual = await importOriginal<typeof Os>();
    return {
        ...actual,
        userInfo: mocks.userInfo,
    };
});

function createAppWindow(url: string) {
    const send = vi.fn();
    return {
        send,
        window: {
            isDestroyed: () => false,
            webContents: {
                getURL: () => url,
                isDestroyed: () => false,
                send,
            },
        },
    };
}

describe('settings single-flight loading', () => {
    const paths: string[] = [];

    beforeEach(async () => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.appWindows.length = 0;
        mocks.setElectronLocale.mockReset().mockResolvedValue(undefined);
        mocks.userDataPath = await mkdtemp(join(tmpdir(), 'evb-settings-single-flight-'));
        paths.push(mocks.userDataPath);
        await writeFile(join(mocks.userDataPath, 'settings.json'), '{}');
        mocks.readFile.mockResolvedValue('{}');
        mocks.userInfo.mockReturnValue({ username: 'electron-user' });
    });

    afterEach(async () => {
        await Promise.all(
            paths.splice(0).map((path) =>
                rm(path, {
                    force: true,
                    recursive: true,
                }),
            ),
        );
    });

    it('leaves out a window that no longer shows the app', async () => {
        const foreign = createAppWindow('https://example.com/elsewhere');
        const app = createAppWindow(mocks.trustedRendererUrl);
        mocks.appWindows.push(foreign.window, app.window);
        const { updateSettings } = await import('@electron/settings');

        await updateSettings((settings) => {
            settings.skippedUpdateVersion = '9.9.9';
            return undefined;
        });

        expect(foreign.send).not.toHaveBeenCalled();
        expect(app.send).toHaveBeenCalledWith('settings:changed', expect.objectContaining({ skippedUpdateVersion: '9.9.9' }));
    });

    it('does not send a write from a replaced profile to the windows of the new one', async () => {
        const window = createAppWindow(mocks.trustedRendererUrl);
        mocks.appWindows.push(window.window);
        const started = deferred<undefined>();
        const release = deferred<undefined>();
        const settingsModule = await import('@electron/settings');
        const update = settingsModule.updateSettings(async (settings) => {
            started.resolve(undefined);
            await release.promise;
            settings.theme = 'dark';
            return undefined;
        });
        await started.promise;
        mocks.userDataPath = await mkdtemp(join(tmpdir(), 'evb-settings-broadcast-next-'));
        paths.push(mocks.userDataPath);
        settingsModule.resetSettingsCacheAfterUserDataPathChange();
        release.resolve(undefined);

        await update;

        expect(window.send).not.toHaveBeenCalled();
    });

    it('keeps native UI text in the current locale after an older shutdown finishes', async () => {
        const translations = await vi.importActual<typeof ElectronTranslations>('@electron/te');
        mocks.setElectronLocale.mockImplementation(translations.setElectronLocale);
        const { updateSettings } = await import('@electron/settings');
        await updateSettings(() => ({
            assistantPanelEnabled: true,
            locale: 'en',
        }));
        const { createSettingsMainBindings } = await import('@electron/features/settings/createSettingsMainBindings');
        const started = deferred<undefined>();
        const release = deferred<undefined>();
        const bindings = createSettingsMainBindings(async () => {
            started.resolve(undefined);
            await release.promise;
        });
        const first = bindings.save({ senderId: 11 } as never, { assistantPanelEnabled: false });
        await started.promise;
        try {
            await bindings.save({ senderId: 12 } as never, { locale: 'ru' });
        } finally {
            release.resolve(undefined);
        }
        await first;
        expect(translations.te('toolbar.settings')).toBe('Настройки');
    });

    it('loads defaults but keeps the file when it cannot be read', async () => {
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        const originalContent = JSON.stringify({
            theme: 'dark',
            authorName: 'Existing user',
        });
        await writeFile(settingsPath, originalContent);
        const readError = Object.assign(new Error('I/O failure'), { code: 'EIO' });
        mocks.readFile.mockRejectedValue(readError);
        const { consumeSettingsRecoveryNotice, loadSettings } = await import('@electron/settings');

        await expect(loadSettings()).resolves.toMatchObject({
            version: 2,
            theme: 'light',
        });
        expect(readFileSync(settingsPath, 'utf-8')).toBe(originalContent);
        expect(consumeSettingsRecoveryNotice()).toEqual({ reason: 'unreadable' });
    });

    it('does not let a queued update write or repopulate the cache for an old profile', async () => {
        const firstStarted = deferred<undefined>();
        const releaseFirst = deferred<undefined>();
        const oldPath = mocks.userDataPath;
        const settingsModule = await import('@electron/settings');
        const first = settingsModule.updateSettings(async (settings) => {
            firstStarted.resolve(undefined);
            await releaseFirst.promise;
            settings.theme = 'dark';
            return undefined;
        });
        await firstStarted.promise;

        const second = settingsModule.updateSettings((settings) => {
            settings.authorName = 'New profile user';
            return undefined;
        });
        const newPath = await mkdtemp(join(tmpdir(), 'evb-settings-single-flight-generation-'));
        paths.push(newPath);
        mocks.userDataPath = newPath;
        settingsModule.resetSettingsCacheAfterUserDataPathChange();
        releaseFirst.resolve(undefined);

        await Promise.all([first, second]);

        expect(readFileSync(join(oldPath, 'settings.json'), 'utf-8')).toContain('"theme": "dark"');
        expect(readFileSync(join(newPath, 'settings.json'), 'utf-8')).toMatch(/New profile user/u);
        await expect(settingsModule.loadSettings()).resolves.toMatchObject({
            authorName: 'New profile user',
            theme: 'light',
        });
    });

    it('keeps stored settings that one read could not reach', async () => {
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        const stored = JSON.stringify({
            version: 2,
            theme: 'dark',
            authorName: 'Existing user',
            locale: 'ru',
        });
        writeFileSync(settingsPath, stored);
        const unreadable = Object.assign(new Error('transient I/O failure'), { code: 'EIO' });
        mocks.readFile.mockRejectedValueOnce(unreadable).mockRejectedValueOnce(unreadable);
        const settingsModule = await import('@electron/settings');

        await expect(settingsModule.loadSettings()).resolves.toMatchObject({ theme: 'light' });
        // Still unreadable: the change is refused and the file is left alone.
        await expect(settingsModule.updateSettings(() => ({ skippedUpdateVersion: '9.9.9' }))).rejects.toThrow('could not be read');
        expect(readFileSync(settingsPath, 'utf-8')).toBe(stored);

        // Readable again: the change lands on the stored settings.
        mocks.readFile.mockResolvedValue(stored);
        await settingsModule.updateSettings(() => ({ skippedUpdateVersion: '9.9.9' }));
        expect(JSON.parse(readFileSync(settingsPath, 'utf-8'))).toMatchObject({
            theme: 'dark',
            authorName: 'Existing user',
            locale: 'ru',
            skippedUpdateVersion: '9.9.9',
        });
    });

    it('does not let a grant refused over unreadable settings reach a later save', async () => {
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        const stored = JSON.stringify({
            version: 2,
            clientDiagnosticsPreference: 'denied',
        });
        writeFileSync(settingsPath, stored);
        mocks.readFile.mockRejectedValue(Object.assign(new Error('transient I/O failure'), { code: 'EIO' }));
        const { createSettingsMainBindings } = await import('@electron/features/settings/createSettingsMainBindings');
        const diagnostics = await import('@electron/features/diagnostics/public');
        const reporter = vi.spyOn(diagnostics, 'setMainDiagnosticsPreference').mockImplementation(() => undefined);
        const bindings = createSettingsMainBindings(async () => undefined);

        await expect(bindings.save(cast({ senderId: 811 }), { clientDiagnosticsPreference: 'granted' })).rejects.toThrow(
            'could not be read',
        );
        expect(readFileSync(settingsPath, 'utf-8')).toBe(stored);

        // Readable again, an unrelated change saves the stored choice with it.
        mocks.readFile.mockResolvedValue(stored);
        await bindings.save(cast({ senderId: 811 }), { authorName: 'Unrelated edit' });
        expect(JSON.parse(readFileSync(settingsPath, 'utf-8'))).toMatchObject({
            authorName: 'Unrelated edit',
            clientDiagnosticsPreference: 'denied',
        });
        expect(reporter).not.toHaveBeenCalledWith('granted');
    });
});
