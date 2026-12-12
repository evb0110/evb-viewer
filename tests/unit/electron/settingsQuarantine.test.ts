import type * as TViMockOriginalModule from '@electron/features/diagnostics/public';

import { mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    setMainDiagnosticsPreference: vi.fn(),
    waitForMainDiagnosticsTransportReady: vi.fn(async () => undefined),
    userDataPath: '',
    logger: {
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
    },
}));

vi.mock('electron', () => ({ app: { getPath: () => mocks.userDataPath } }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));
vi.mock('@electron/features/diagnostics/public', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    setMainDiagnosticsPreference: mocks.setMainDiagnosticsPreference,
    waitForMainDiagnosticsTransportReady: mocks.waitForMainDiagnosticsTransportReady,
}));

describe('settings corruption quarantine', () => {
    afterEach(() => {
        rmSync(mocks.userDataPath, {
            force: true,
            recursive: true,
        });
        vi.resetModules();
        vi.clearAllMocks();
    });

    it('quarantines malformed JSON and atomically persists clean defaults', async () => {
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-settings-quarantine-'));
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        writeFileSync(settingsPath, '{malformed');
        const { consumeSettingsRecoveryNotice, loadSettings } = await import('@electron/settings');

        const settings = await loadSettings();

        expect(settings).toBeTypeOf('object');
        expect(JSON.parse(readFileSync(settingsPath, 'utf-8'))).toEqual(settings);
        expect(readdirSync(mocks.userDataPath).some((name) => /^settings\.json\.\d+\.corrupt$/u.test(name))).toBe(true);
        const recoveryNotice = consumeSettingsRecoveryNotice();
        expect(recoveryNotice).toEqual({
            reason: 'corrupt',
            quarantinePath: expect.stringMatching(/^.*settings\.json\.\d+\.corrupt$/u),
        });
        expect(mocks.logger.warn).toHaveBeenCalledWith('Quarantined settings', {
            reason: 'corrupt',
            path: recoveryNotice?.quarantinePath,
        });
    });

    it('quarantines a valid settings file from a future schema and loads defaults', async () => {
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-settings-future-schema-'));
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        const futureContent = JSON.stringify({
            version: 99,
            authorName: 'Future user',
            futureSetting: true,
        });
        writeFileSync(settingsPath, futureContent);
        const { consumeSettingsRecoveryNotice, loadSettings } = await import('@electron/settings');

        await expect(loadSettings()).resolves.toMatchObject({
            version: 2,
            theme: 'light',
        });
        expect(readFileSync(settingsPath, 'utf-8')).not.toBe(futureContent);
        expect(readdirSync(mocks.userDataPath)).toEqual(
            expect.arrayContaining(['settings.json', expect.stringMatching(/^settings\.json\.\d+\.corrupt$/u)]),
        );
        const recoveryNotice = consumeSettingsRecoveryNotice();
        expect(recoveryNotice).toEqual({
            reason: 'unsupported',
            quarantinePath: expect.stringMatching(/^.*settings\.json\.\d+\.corrupt$/u),
        });
        expect(mocks.logger.warn).toHaveBeenCalledWith('Quarantined settings', {
            reason: 'unsupported',
            path: recoveryNotice?.quarantinePath,
        });
        expect(consumeSettingsRecoveryNotice()).toBeNull();
    });

    it('preserves unknown settings through a migrated update', async () => {
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-settings-migration-'));
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        writeFileSync(
            settingsPath,
            JSON.stringify({
                version: 1,
                authorName: 'Migrated user',
                futureSetting: { enabled: true },
            }),
        );
        const { loadSettings, updateSettings } = await import('@electron/settings');

        await expect(loadSettings()).resolves.toMatchObject({
            version: 2,
            futureSetting: { enabled: true },
        });
        await updateSettings(() => ({ theme: 'dark' }));

        expect(JSON.parse(readFileSync(settingsPath, 'utf-8'))).toMatchObject({
            version: 2,
            authorName: 'Migrated user',
            futureSetting: { enabled: true },
            theme: 'dark',
        });
    });

    it('preserves the existing target and removes staged data when atomic promotion fails', async () => {
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-settings-atomic-failure-'));
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        mkdirSync(settingsPath);
        const { updateSettings } = await import('@electron/settings');

        await expect(
            updateSettings((settings) => ({
                ...settings,
                theme: 'dark',
            })),
        ).rejects.toThrow();

        expect(mocks.setMainDiagnosticsPreference).not.toHaveBeenCalled();
        expect(readdirSync(settingsPath)).toEqual([]);
        expect(readdirSync(mocks.userDataPath)).toEqual(['settings.json']);
    });

    it('serializes concurrent updates without losing either mutation', async () => {
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-settings-concurrent-'));
        const settingsPath = join(mocks.userDataPath, 'settings.json');
        const { updateSettings } = await import('@electron/settings');
        let releaseFirst: () => void = () => {};
        const firstCanFinish = new Promise<void>((resolve) => {
            releaseFirst = resolve;
        });

        const first = updateSettings(async (settings) => {
            await firstCanFinish;
            settings.theme = 'dark';
            return undefined;
        });
        const second = updateSettings((settings) => {
            settings.authorName = 'Concurrent Author';
            return undefined;
        });
        releaseFirst();
        await Promise.all([first, second]);

        expect(JSON.parse(readFileSync(settingsPath, 'utf-8'))).toMatchObject({
            authorName: 'Concurrent Author',
            theme: 'dark',
        });
    });

    it('settles a pending Windows atomicReplace journal on ENOENT instead of silently falling back to defaults', async () => {
        const originalPlatform = process.platform;
        Object.defineProperty(process, 'platform', { configurable: true, value: 'win32' });
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-settings-win-journal-'));
        try {
            const settingsPath = join(mocks.userDataPath, 'settings.json');
            const stagedPath = join(mocks.userDataPath, '.staged.tmp');
            const backupPath = `${settingsPath}.bak-0123456789abcdef`;
            const journalPath = `${settingsPath}.evb-atomic-replace.json`;
            writeFileSync(settingsPath, JSON.stringify({ version: 2, theme: 'dark', authorName: 'Recovered User' }));
            writeFileSync(stagedPath, JSON.stringify({ version: 2, theme: 'light', authorName: 'New User' }));
            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(settingsPath))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(stagedPath))!.getSnapshotForJournal();
            writeFileSync(
                journalPath,
                JSON.stringify({
                    version: 1,
                    sourcePath: stagedPath,
                    destinationPath: settingsPath,
                    backupPath,
                    destinationSnapshot,
                    sourceSnapshot,
                }),
            );
            // Simulate a crash after displacing settings.json to backupPath and before promoting stagedPath.
            renameSync(settingsPath, backupPath);

            const { loadSettings } = await import('@electron/settings');
            await expect(loadSettings()).resolves.toMatchObject({
                theme: 'dark',
                authorName: 'Recovered User',
            });
            expect(JSON.parse(readFileSync(settingsPath, 'utf-8'))).toMatchObject({
                theme: 'dark',
                authorName: 'Recovered User',
            });
            expect(readdirSync(mocks.userDataPath)).not.toContain('settings.json.evb-atomic-replace.json');
        } finally {
            Object.defineProperty(process, 'platform', { configurable: true, value: originalPlatform });
        }
    });
});
