import { mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({ userDataPath: '' }));
vi.mock('electron', () => ({ app: { getPath: () => mocks.userDataPath } }));

describe('updateHealthMarker', () => {
    beforeEach(() => {
        mocks.userDataPath = mkdtempSync(join(tmpdir(), 'evb-update-health-'));
    });

    afterEach(() => {
        rmSync(mocks.userDataPath, {
            force: true,
            recursive: true,
        });
        vi.resetModules();
    });

    it('tracks failed startups until renderer readiness clears the pending marker', async () => {
        const marker = await import('@electron/updateHealthMarker');
        const markerPath = join(mocks.userDataPath, 'update-health.json');

        await marker.markUpdateInstallPending('2.0.0');
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toMatchObject({ startupAttempts: 1 });
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toMatchObject({ startupAttempts: 2 });
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toMatchObject({ startupAttempts: 3 });
        expect(JSON.parse(readFileSync(markerPath, 'utf-8'))).toMatchObject({ pendingVersion: '2.0.0' });
        await expect(marker.getSuppressedUpdateVersion('1.0.0')).resolves.toBe('2.0.0');
        await expect(marker.getSuppressedUpdateVersion('2.0.0')).resolves.toBeNull();

        await expect(marker.markPendingUpdateHealthy('1.0.0')).resolves.toBe(false);
        await expect(marker.markPendingUpdateHealthy(`2.0.0+${'a'.repeat(40)}`)).resolves.toBe(true);
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toBeNull();
    });

    it('reads a persisted marker into the startup result and strips unknown fields', async () => {
        const markerPath = join(mocks.userDataPath, 'update-health.json');
        writeFileSync(
            markerPath,
            JSON.stringify({
                version: 1,
                pendingVersion: '2.0.0',
                installRequestedAt: 1234,
                startupAttempts: 2,
                futureField: 'ignored',
            }),
        );
        const marker = await import('@electron/updateHealthMarker');

        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toEqual({
            version: 1,
            pendingVersion: '2.0.0',
            installRequestedAt: 1234,
            startupAttempts: 3,
            installationApplied: false,
            startupMismatchReported: true,
            shouldReportMismatch: true,
        });
        expect(JSON.parse(readFileSync(markerPath, 'utf-8'))).toEqual({
            version: 1,
            pendingVersion: '2.0.0',
            installRequestedAt: 1234,
            startupAttempts: 3,
            startupMismatchReported: true,
        });
    });

    it('retires a provably superseded marker', async () => {
        const marker = await import('@electron/updateHealthMarker');
        await marker.markUpdateInstallPending('v0.1.626+build.1');
        await expect(marker.recordPendingUpdateStartup('0.1.637')).resolves.toBeNull();
        expect(readdirSync(mocks.userDataPath)).toEqual([]);
    });

    it('leaves incomparable and newer markers pending', async () => {
        const marker = await import('@electron/updateHealthMarker');
        await marker.markUpdateInstallPending('0.1.626');
        await expect(marker.recordPendingUpdateStartup('0.1.516')).resolves.toMatchObject({ installationApplied: false });
        await expect(marker.recordPendingUpdateStartup('v0.1.626+build.5')).resolves.toMatchObject({ installationApplied: true });
        await marker.markUpdateInstallPending('unknown');
        await expect(marker.recordPendingUpdateStartup('0.1.637')).resolves.toMatchObject({ installationApplied: false });
        expect(readdirSync(mocks.userDataPath)).toContain('update-health.json');
    });

    it('reports once per attempt even across launches, preserving suppression history', async () => {
        let marker = await import('@electron/updateHealthMarker');
        await marker.markUpdateInstallPending('2.0.0');
        const first = await marker.recordPendingUpdateStartup('1.0.0');
        expect(first).toMatchObject({ startupAttempts: 1, shouldReportMismatch: true });
        vi.resetModules();
        marker = await import('@electron/updateHealthMarker');
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
            startupAttempts: 2,
            shouldReportMismatch: false,
        });
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
            startupAttempts: 3,
            shouldReportMismatch: false,
        });
        await expect(marker.getSuppressedUpdateVersion('1.0.0')).resolves.toBe('2.0.0');
        await marker.markUpdateInstallPending('2.0.0');
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
            startupAttempts: 4,
            shouldReportMismatch: true,
            installRequestedAt: first?.installRequestedAt,
        });
        await marker.markUpdateInstallPending('3.0.0');
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({ startupAttempts: 1, shouldReportMismatch: true });
    });

    it('matching starts do not spend the one-time mismatch report', async () => {
        const marker = await import('@electron/updateHealthMarker');
        await marker.markUpdateInstallPending('2.0.0');
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toMatchObject({ shouldReportMismatch: false });
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toMatchObject({ shouldReportMismatch: false });
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({ startupAttempts: 3, shouldReportMismatch: true });
    });

    it('leaves the standalone marker byte-identical in Store edition', async () => {
        const marker = await import('@electron/updateHealthMarker');
        await marker.markUpdateInstallPending('2.0.0');
        const markerPath = join(mocks.userDataPath, 'update-health.json');
        const before = readFileSync(markerPath, 'utf-8');
        vi.stubGlobal('process', Object.create(process, { windowsStore: { value: true } }));
        try {
            expect(marker.readPendingUpdateMarkerSync(mocks.userDataPath)).toBeNull();
            await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toBeNull();
            await expect(marker.markPendingUpdateHealthy('2.0.0')).resolves.toBe(false);
            await expect(marker.getSuppressedUpdateVersion('3.0.0')).resolves.toBeNull();
            await marker.markUpdateInstallPending('3.0.0');
            expect(readFileSync(markerPath, 'utf-8')).toBe(before);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('ignores a malformed marker without quarantining it', async () => {
        const markerPath = join(mocks.userDataPath, 'update-health.json');
        writeFileSync(markerPath, '{malformed');
        const marker = await import('@electron/updateHealthMarker');

        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toBeNull();
        expect(readFileSync(markerPath, 'utf-8')).toBe('{malformed');
        expect(readdirSync(mocks.userDataPath)).toEqual(['update-health.json']);
    });

    it('counts relaunches of the old version when the installer failed to replace the app', async () => {
        const marker = await import('@electron/updateHealthMarker');

        await marker.markUpdateInstallPending('2.0.0');
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
            installationApplied: false,
            pendingVersion: '2.0.0',
            startupAttempts: 1,
        });
        await marker.recordPendingUpdateStartup('1.0.0');
        await marker.recordPendingUpdateStartup('1.0.0');

        await expect(marker.getSuppressedUpdateVersion('1.0.0')).resolves.toBe('2.0.0');
    });

    it('does not suppress the running pending version when its marker uses a release tag', async () => {
        const marker = await import('@electron/updateHealthMarker');

        await marker.markUpdateInstallPending(`v2.0.0+${'a'.repeat(40)}`);
        await marker.recordPendingUpdateStartup('1.0.0');
        await marker.recordPendingUpdateStartup('1.0.0');
        await marker.recordPendingUpdateStartup('1.0.0');

        await expect(marker.getSuppressedUpdateVersion('2.0.0')).resolves.toBeNull();
    });

    it('preserves failure history when the same downloaded version is retried', async () => {
        const marker = await import('@electron/updateHealthMarker');

        await marker.markUpdateInstallPending('2.0.0');
        await marker.recordPendingUpdateStartup('1.0.0');
        await marker.recordPendingUpdateStartup('1.0.0');
        await marker.markUpdateInstallPending('2.0.0');
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
            pendingVersion: '2.0.0',
            startupAttempts: 3,
        });
        await expect(marker.getSuppressedUpdateVersion('1.0.0')).resolves.toBe('2.0.0');

        await marker.markUpdateInstallPending('3.0.0');
        await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
            pendingVersion: '3.0.0',
            startupAttempts: 1,
        });
    });

    it('serializes startup accounting and renderer readiness without resurrecting a healthy marker', async () => {
        const marker = await import('@electron/updateHealthMarker');

        await marker.markUpdateInstallPending('2.0.0');
        const startup = marker.recordPendingUpdateStartup('2.0.0');
        const healthy = marker.markPendingUpdateHealthy('2.0.0');

        await expect(startup).resolves.toMatchObject({
            installationApplied: true,
            startupAttempts: 1,
        });
        await expect(healthy).resolves.toBe(true);
        await expect(marker.recordPendingUpdateStartup('2.0.0')).resolves.toBeNull();
    });

    it('settles a pending Windows atomicReplace journal on ENOENT instead of silently dropping the update marker', async () => {
        const originalPlatform = process.platform;
        Object.defineProperty(process, 'platform', { configurable: true, value: 'win32' });
        try {
            const markerPath = join(mocks.userDataPath, 'update-health.json');
            const stagedPath = join(mocks.userDataPath, '.staged.tmp');
            const backupPath = `${markerPath}.bak-0123456789abcdef`;
            const journalPath = `${markerPath}.evb-atomic-replace.json`;
            writeFileSync(
                markerPath,
                JSON.stringify({
                    version: 1,
                    pendingVersion: '2.0.0',
                    installRequestedAt: Date.now(),
                    startupAttempts: 2,
                }),
            );
            writeFileSync(
                stagedPath,
                JSON.stringify({
                    version: 1,
                    pendingVersion: '2.0.0',
                    installRequestedAt: Date.now(),
                    startupAttempts: 3,
                }),
            );
            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(markerPath))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(stagedPath))!.getSnapshotForJournal();
            writeFileSync(
                journalPath,
                JSON.stringify({
                    version: 1,
                    sourcePath: stagedPath,
                    destinationPath: markerPath,
                    backupPath,
                    destinationSnapshot,
                    sourceSnapshot,
                }),
            );
            renameSync(markerPath, backupPath);

            const marker = await import('@electron/updateHealthMarker');
            await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toMatchObject({
                pendingVersion: '2.0.0',
                startupAttempts: 3,
                installationApplied: false,
            });
            expect(readdirSync(mocks.userDataPath)).not.toContain('update-health.json.evb-atomic-replace.json');
        } finally {
            Object.defineProperty(process, 'platform', { configurable: true, value: originalPlatform });
        }
    });

    it('settles a leftover Windows journal before deleting a healthy marker so it cannot resurrect', async () => {
        const originalPlatform = process.platform;
        Object.defineProperty(process, 'platform', { configurable: true, value: 'win32' });
        try {
            const markerPath = join(mocks.userDataPath, 'update-health.json');
            const stagedPath = join(mocks.userDataPath, '.staged.tmp');
            const backupPath = `${markerPath}.bak-0123456789abcdef`;
            const journalPath = `${markerPath}.evb-atomic-replace.json`;
            writeFileSync(
                markerPath,
                JSON.stringify({
                    version: 1,
                    pendingVersion: '2.0.0',
                    installRequestedAt: Date.now(),
                    startupAttempts: 1,
                }),
            );
            writeFileSync(
                stagedPath,
                JSON.stringify({
                    version: 1,
                    pendingVersion: '2.0.0',
                    installRequestedAt: Date.now(),
                    startupAttempts: 2,
                }),
            );
            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(markerPath))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(stagedPath))!.getSnapshotForJournal();
            renameSync(markerPath, backupPath);
            renameSync(stagedPath, markerPath);
            writeFileSync(
                journalPath,
                JSON.stringify({
                    version: 1,
                    sourcePath: stagedPath,
                    destinationPath: markerPath,
                    backupPath,
                    destinationSnapshot,
                    sourceSnapshot,
                }),
            );

            const marker = await import('@electron/updateHealthMarker');
            await expect(marker.markPendingUpdateHealthy('2.0.0')).resolves.toBe(true);
            await expect(marker.recordPendingUpdateStartup('1.0.0')).resolves.toBeNull();
            expect(readdirSync(mocks.userDataPath)).not.toContain('update-health.json.evb-atomic-replace.json');
        } finally {
            Object.defineProperty(process, 'platform', { configurable: true, value: originalPlatform });
        }
    });
});
