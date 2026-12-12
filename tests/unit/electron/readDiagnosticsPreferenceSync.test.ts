import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type * as Fs from 'node:fs';
import { DEFAULT_SETTINGS } from '@contracts/settings';

const mocks = vi.hoisted(() => ({
    loadSettings: vi.fn(),
    readFileSync: vi.fn(),
    useRealReadFileSync: false,
    userDataPath: '/diagnostics-user-data',
}));

vi.mock('electron', () => ({ app: { getPath: () => mocks.userDataPath } }));
vi.mock('node:fs', async (importOriginal) => {
    const actual = await importOriginal<typeof Fs>();
    return {
        ...actual,
        readFileSync: (...args: Parameters<typeof actual.readFileSync>) =>
            mocks.useRealReadFileSync ? actual.readFileSync(...args) : mocks.readFileSync(...args),
    };
});
vi.mock('@electron/settings', () => ({ loadSettings: mocks.loadSettings }));

function settingsPayload(preference: unknown = 'granted') {
    return JSON.stringify({
        ...DEFAULT_SETTINGS,
        clientDiagnosticsPreference: preference,
    });
}

describe('synchronous diagnostics preference reader', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.useRealReadFileSync = false;
        mocks.userDataPath = '/diagnostics-user-data';
        mocks.readFileSync.mockReturnValue(settingsPayload());
    });

    it('reads a granted preference directly from the user-data settings file', async () => {
        const { readDiagnosticsPreferenceSync } = await import('@electron/features/diagnostics/readDiagnosticsPreferenceSync');

        expect(readDiagnosticsPreferenceSync()).toBe('granted');
        expect(mocks.readFileSync).toHaveBeenCalledWith(join(mocks.userDataPath, 'settings.json'), 'utf-8');
    });

    it.each([
        ['corrupt JSON', () => '{'],
        ['wrong preference type', () => settingsPayload(false)],
        [
            'newer schema',
            () =>
                JSON.stringify({
                    ...DEFAULT_SETTINGS,
                    version: DEFAULT_SETTINGS.version + 1,
                    clientDiagnosticsPreference: 'granted',
                }),
        ],
    ])('fails closed for %s', async (_caseName, read) => {
        mocks.readFileSync.mockImplementation(read);
        const { readDiagnosticsPreferenceSync } = await import('@electron/features/diagnostics/readDiagnosticsPreferenceSync');

        expect(readDiagnosticsPreferenceSync()).toBe('unknown');
    });

    it('normalizes optional keys while preserving valid extension keys in readCompleteSettingsSync', async () => {
        mocks.readFileSync.mockReturnValueOnce(
            JSON.stringify({
                ...DEFAULT_SETTINGS,
                suppressDefaultViewerPrompt: 'false',
                skippedUpdateVersion: '1.2.3',
                futureExtensionKey: 'kept',
            }),
        );
        const { readCompleteSettingsSync } = await import('@electron/features/diagnostics/readDiagnosticsPreferenceSync');

        const parsed = readCompleteSettingsSync() as Record<string, unknown> | null;
        expect(parsed).not.toBeNull();
        expect(parsed?.suppressDefaultViewerPrompt).toBeUndefined();
        expect(parsed?.skippedUpdateVersion).toBe('1.2.3');
        expect(parsed?.futureExtensionKey).toBe('kept');
    });

    it('admits an existing v2 settings file that omits equalizePageWidths and rejects non-boolean values', async () => {
        const legacyV2 = Object.fromEntries(Object.entries(DEFAULT_SETTINGS).filter(([key]) => key !== 'equalizePageWidths'));
        mocks.readFileSync.mockReturnValue(
            JSON.stringify({
                ...legacyV2,
                clientDiagnosticsPreference: 'granted',
            }),
        );
        const { readCompleteSettingsSync, readDiagnosticsPreferenceSync } =
            await import('@electron/features/diagnostics/readDiagnosticsPreferenceSync');

        expect(readDiagnosticsPreferenceSync()).toBe('granted');
        expect(readCompleteSettingsSync()).toMatchObject({
            clientDiagnosticsPreference: 'granted',
            equalizePageWidths: false,
        });

        mocks.readFileSync.mockReturnValue(
            JSON.stringify({
                ...DEFAULT_SETTINGS,
                clientDiagnosticsPreference: 'granted',
                equalizePageWidths: true,
            }),
        );
        expect(readCompleteSettingsSync()).toMatchObject({
            clientDiagnosticsPreference: 'granted',
            equalizePageWidths: true,
        });

        mocks.readFileSync.mockReturnValue(
            JSON.stringify({
                ...DEFAULT_SETTINGS,
                clientDiagnosticsPreference: 'granted',
                equalizePageWidths: 'true',
            }),
        );
        expect(readCompleteSettingsSync()).toBeNull();
        expect(readDiagnosticsPreferenceSync()).toBe('unknown');
    });

    it('invalidates a startup settings snapshot if settings.json is atomically replaced before lock acquisition', async () => {
        const tempDir = mkdtempSync(join(tmpdir(), 'evb-startup-settings-snapshot-'));
        try {
            mocks.useRealReadFileSync = true;
            mocks.userDataPath = tempDir;
            const settingsPath = join(tempDir, 'settings.json');
            writeFileSync(settingsPath, settingsPayload('granted'), 'utf-8');

            const { isStartupSettingsSnapshotCurrent, readCompleteSettingsSync, readStartupSettingsSnapshotSync } =
                await import('@electron/features/diagnostics/readDiagnosticsPreferenceSync');

            const snapshot = readStartupSettingsSnapshotSync();
            expect(snapshot).not.toBeNull();
            expect(snapshot?.settings.clientDiagnosticsPreference).toBe('granted');
            expect(isStartupSettingsSnapshotCurrent(snapshot!)).toBe(true);

            // Simulate a previous primary process atomically committing a revocation before exiting.
            const tempPath = join(tempDir, 'settings.json.tmp');
            writeFileSync(tempPath, settingsPayload('denied'), 'utf-8');
            renameSync(tempPath, settingsPath);

            expect(isStartupSettingsSnapshotCurrent(snapshot!)).toBe(false);
            expect(readCompleteSettingsSync()?.clientDiagnosticsPreference).toBe('denied');
        } finally {
            rmSync(tempDir, { force: true, recursive: true });
        }
    });
});
