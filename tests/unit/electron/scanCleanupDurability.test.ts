import { access, mkdir, mkdtemp, readFile, rm, symlink, utimes, writeFile } from 'node:fs/promises';
import { spawn } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    SCAN_CLEANUP_PID_ROOT_PREFIX,
    SCAN_CLEANUP_SCRATCH_PREFIX,
    sweepStaleScanCleanupScratchDirs,
} from '@evb/scan-cleanup/core/scratchCleanup';
import {
    getManagedProcessRegistryDirectory,
    registerManagedProcess,
    reapOrphanedManagedProcesses,
    MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX,
    type IManagedProcessRegistryEntry,
} from '@electron/native-tools/managedProcessRegistry';
import { getOwnStartTime, type IProcessIdentity } from '@electron/utils/processIdentity';
import { terminateProcessTree } from '@electron/utils/processTree';
import { createManagedScratchTempDir } from '@electron/utils/managedScratchTemp';

const temporaryDirectories: string[] = [];
const itPosix = process.platform === 'win32' ? it.skip : it;

async function createTemporaryDirectory() {
    const directory = await mkdtemp(join(tmpdir(), 'scan-cleanup-durability-test-'));
    temporaryDirectories.push(directory);
    return directory;
}

afterEach(async () => {
    await Promise.all(
        temporaryDirectories.splice(0).map((directory) =>
            rm(directory, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('scan-cleanup durability', () => {
    it('sweeps stale scan-cleanup directories without following symlinks', async () => {
        const parentPath = await createTemporaryDirectory();
        const outsidePath = await createTemporaryDirectory();
        const now = Date.now();
        const stalePath = join(parentPath, `${SCAN_CLEANUP_SCRATCH_PREFIX}stale`);
        const freshPath = join(parentPath, `${SCAN_CLEANUP_SCRATCH_PREFIX}fresh`);
        const unrelatedPath = join(parentPath, 'unrelated-stale');
        const linkPath = join(parentPath, `${SCAN_CLEANUP_SCRATCH_PREFIX}link`);
        await mkdir(stalePath);
        await mkdir(freshPath);
        await mkdir(unrelatedPath);
        await writeFile(join(outsidePath, 'keep.txt'), 'keep', 'utf8');
        await symlink(outsidePath, linkPath, 'dir');
        const staleTime = new Date(now - 120_000);
        await utimes(stalePath, staleTime, staleTime);
        await utimes(unrelatedPath, staleTime, staleTime);

        const log = vi.fn();
        await expect(
            sweepStaleScanCleanupScratchDirs(parentPath, {
                log,
                maxAgeMs: 60_000,
                now: () => now,
            }),
        ).resolves.toBe(1);

        await expect(readFile(join(outsidePath, 'keep.txt'), 'utf8')).resolves.toBe('keep');
        await expect(access(stalePath)).rejects.toMatchObject({ code: 'ENOENT' });
        await expect(
            rm(freshPath, {
                force: true,
                recursive: true,
            }),
        ).resolves.toBeUndefined();
        await expect(
            rm(unrelatedPath, {
                force: true,
                recursive: true,
            }),
        ).resolves.toBeUndefined();
        await expect(
            rm(linkPath, {
                force: true,
                recursive: true,
            }),
        ).resolves.toBeUndefined();
        expect(log).toHaveBeenCalledWith('debug', `Removed stale scan-cleanup scratch directory "${stalePath}"`);
    });

    it('never removes a pid-suffixed root whose owner is still running', async () => {
        const parentPath = await createTemporaryDirectory();
        const now = Date.now();
        const livePath = join(parentPath, `${SCAN_CLEANUP_PID_ROOT_PREFIX}4242`);
        const deadPath = join(parentPath, `${SCAN_CLEANUP_PID_ROOT_PREFIX}4243`);
        await mkdir(livePath);
        await mkdir(deadPath);
        const staleTime = new Date(now - 120_000);
        await utimes(livePath, staleTime, staleTime);
        await utimes(deadPath, staleTime, staleTime);

        await expect(
            sweepStaleScanCleanupScratchDirs(parentPath, {
                isProcessAlive: (pid) => pid === 4242,
                maxAgeMs: 60_000,
                now: () => now,
            }),
        ).resolves.toBe(1);

        await expect(access(livePath)).resolves.toBeUndefined();
        await expect(access(deadPath)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('reaps only an orphan whose executable, manifest, and process start identity match', async () => {
        const namespacePath = await createTemporaryDirectory();
        const registryDirectory = getManagedProcessRegistryDirectory(namespacePath);
        const scratchPath = await createManagedScratchTempDir('native-command-', namespacePath);
        await mkdir(registryDirectory);
        const entry: IManagedProcessRegistryEntry = {
            version: 1,
            pid: 4242,
            ownerPid: 4241,
            binaryPath: '/native/evb-scan-cleanup',
            manifestPath: '/scratch/manifest.json',
            scratchPath,
            processStartTime: 'child-start',
            ownerStartTime: 'owner-start',
        };
        const entryPath = join(registryDirectory, `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}test.json`);
        await writeFile(entryPath, JSON.stringify(entry), 'utf8');
        const identity = (pid: number): IProcessIdentity => ({
            executablePath: pid === 4242 ? '/native/evb-scan-cleanup' : '/electron',
            arguments: pid === 4242 ? ['evb-scan-cleanup', '--manifest', '/scratch/manifest.json'] : ['electron'],
            startTime: pid === 4242 ? 'child-start' : 'owner-start',
        });
        const terminate = vi.fn(async () => true);
        const readIdentity = vi.fn(async (pid: number) => identity(pid));

        await expect(
            reapOrphanedManagedProcesses(namespacePath, {
                isProcessAlive: (pid) => pid === 4242,
                readProcessIdentity: readIdentity,
                terminateProcessTree: terminate,
                platform: 'linux',
            }),
        ).resolves.toBe(1);

        expect(terminate).toHaveBeenCalledWith(4242, expect.objectContaining({ preferProcessGroup: true }));
        expect(readIdentity).not.toHaveBeenCalledWith(4241);
        await expect(access(entryPath)).rejects.toMatchObject({ code: 'ENOENT' });
        await expect(access(scratchPath)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    itPosix('keeps native scratch while a process group has a live descendant', async () => {
        const namespacePath = await createTemporaryDirectory();
        const registryDirectory = getManagedProcessRegistryDirectory(namespacePath);
        const child = spawn('sh', ['-c', 'sleep 30 & exit 0'], {
            detached: true,
            stdio: 'ignore',
        });
        const pid = child.pid;
        if (typeof pid !== 'number') {
            throw new Error('Expected a process id for the detached group');
        }
        await new Promise<void>((resolve) => child.once('close', () => resolve()));

        const scratchPath = await createManagedScratchTempDir('native-command-', namespacePath);
        const entryPath = join(registryDirectory, `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}descendant.json`);
        const entry: IManagedProcessRegistryEntry = {
            version: 1,
            pid,
            ownerPid: 2_147_483_647,
            binaryPath: '/native/tool',
            processStartTime: 'leader-start',
            scratchPath,
        };
        await mkdir(registryDirectory);
        await writeFile(entryPath, JSON.stringify(entry), 'utf8');
        const options = {
            isProcessAlive: () => false,
            platform: 'linux' as NodeJS.Platform,
        };

        try {
            await expect(reapOrphanedManagedProcesses(namespacePath, options)).resolves.toBe(0);
            await expect(access(scratchPath)).resolves.toBeUndefined();
            await expect(access(entryPath)).resolves.toBeUndefined();

            await expect(
                terminateProcessTree(pid, {
                    graceMs: 1_000,
                    platform: 'linux',
                    preferProcessGroup: true,
                }),
            ).resolves.toBe(true);
            await reapOrphanedManagedProcesses(namespacePath, options);

            await expect(access(scratchPath)).rejects.toMatchObject({ code: 'ENOENT' });
            await expect(access(entryPath)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            try {
                process.kill(-pid, 'SIGKILL');
            } catch {
                // The process group was already reaped.
            }
        }
    });

    it('reaps only finished invocations in the selected profile namespace', async () => {
        const firstNamespace = await createTemporaryDirectory();
        const secondNamespace = await createTemporaryDirectory();
        const finishedScratch = await createManagedScratchTempDir('native-command-', firstNamespace);
        const liveScratch = await createManagedScratchTempDir('native-command-', firstNamespace);
        const otherProfileScratch = await createManagedScratchTempDir('native-command-', secondNamespace);
        const finishedEntryPath = join(
            getManagedProcessRegistryDirectory(firstNamespace),
            `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}finished.json`,
        );
        const liveEntryPath = join(getManagedProcessRegistryDirectory(firstNamespace), `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}live.json`);
        const otherProfileEntryPath = join(
            getManagedProcessRegistryDirectory(secondNamespace),
            `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}other-profile.json`,
        );
        for (const directory of [getManagedProcessRegistryDirectory(firstNamespace), getManagedProcessRegistryDirectory(secondNamespace)]) {
            await mkdir(directory);
        }
        const ownStartTime = await getOwnStartTime();
        const writeEntry = (pid: number, ownerPid: number, scratchPath: string) =>
            writeFile(
                pid === 2_147_483_644 ? liveEntryPath : pid === 2_147_483_643 ? otherProfileEntryPath : finishedEntryPath,
                JSON.stringify({
                    version: 1,
                    pid,
                    ownerPid,
                    binaryPath: '/native/tool',
                    processStartTime: `process-${pid}`,
                    // A live owner records its own creation time.
                    ownerStartTime: ownerPid === process.pid ? ownStartTime! : 'dead-owner',
                    scratchPath,
                } satisfies IManagedProcessRegistryEntry),
                'utf8',
            );
        await writeEntry(2_147_483_645, 2_147_483_647, finishedScratch);
        await writeEntry(2_147_483_644, process.pid, liveScratch);
        await writeEntry(2_147_483_643, 2_147_483_646, otherProfileScratch);
        const options = {
            isProcessAlive: (pid: number) => pid === process.pid,
            readProcessIdentity: async (): Promise<IProcessIdentity> => ({
                executablePath: '/electron',
                arguments: ['electron'],
                startTime: 'live-owner',
            }),
            platform: 'linux' as NodeJS.Platform,
        };

        await reapOrphanedManagedProcesses(firstNamespace, options);

        await expect(access(finishedScratch)).rejects.toMatchObject({ code: 'ENOENT' });
        await expect(access(finishedEntryPath)).rejects.toMatchObject({ code: 'ENOENT' });
        await expect(access(liveScratch)).resolves.toBeUndefined();
        await expect(access(liveEntryPath)).resolves.toBeUndefined();
        await expect(access(otherProfileScratch)).resolves.toBeUndefined();
        await expect(access(otherProfileEntryPath)).resolves.toBeUndefined();

        await reapOrphanedManagedProcesses(secondNamespace, options);
        await expect(access(otherProfileScratch)).rejects.toMatchObject({ code: 'ENOENT' });
        await expect(access(otherProfileEntryPath)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it.each([
        [
            'process start time',
            // This build's exact shape: a different value is another process.
            { processStartTime: '70d4911d-53e3-441e-b385-a64a34cae556:101' },
        ],
        ['binary path', { binaryPath: '/native/other-scan-cleanup' }],
        ['manifest path', { manifestPath: '/scratch/other-manifest.json' }],
    ] as const)('retains an orphan marker when the live process identity mismatches by %s', async (_label, change) => {
        const namespacePath = await createTemporaryDirectory();
        const registryDirectory = getManagedProcessRegistryDirectory(namespacePath);
        await mkdir(registryDirectory);
        const entry: IManagedProcessRegistryEntry = {
            version: 1,
            pid: 4242,
            ownerPid: 4241,
            binaryPath: '/native/evb-scan-cleanup',
            manifestPath: '/scratch/manifest.json',
            processStartTime: '70d4911d-53e3-441e-b385-a64a34cae556:100',
            ownerStartTime: 'owner-start',
            ...change,
        };
        const entryPath = join(registryDirectory, `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}${_label.replaceAll(' ', '-')}.json`);
        await writeFile(entryPath, JSON.stringify(entry), 'utf8');
        const terminate = vi.fn(async () => true);

        await expect(
            reapOrphanedManagedProcesses(namespacePath, {
                isProcessAlive: (pid) => pid === 4242,
                readProcessIdentity: async () => ({
                    executablePath: '/native/evb-scan-cleanup',
                    arguments: ['evb-scan-cleanup', '--manifest', '/scratch/manifest.json'],
                    startTime: '70d4911d-53e3-441e-b385-a64a34cae556:100',
                }),
                terminateProcessTree: terminate,
                platform: 'linux',
            }),
        ).resolves.toBe(0);

        expect(terminate).not.toHaveBeenCalled();
        await expect(access(entryPath)).resolves.toBeUndefined();
    });

    it('registers a process while the time locale is not English', async () => {
        const namespacePath = await createTemporaryDirectory();
        const previousTimeLocale = process.env.LC_TIME;
        process.env.LC_TIME = 'ru_RU.UTF-8';
        try {
            const registration = await registerManagedProcess(namespacePath, {
                pid: process.pid,
                hasExited: () => false,
                binaryPath: process.execPath,
            });
            await expect(access(registration!.entryPath)).resolves.toBeUndefined();
            await registration!.unregister();
        } finally {
            if (previousTimeLocale === undefined) {
                delete process.env.LC_TIME;
            } else {
                process.env.LC_TIME = previousTimeLocale;
            }
        }
    });

    it('leaves a marker for a live owning worker and never signals its sidecar', async () => {
        const namespacePath = await createTemporaryDirectory();
        const registryDirectory = getManagedProcessRegistryDirectory(namespacePath);
        await mkdir(registryDirectory);
        const entry: IManagedProcessRegistryEntry = {
            version: 1,
            pid: 4242,
            ownerPid: 4241,
            binaryPath: '/native/evb-scan-cleanup',
            manifestPath: '/scratch/manifest.json',
            processStartTime: 'child-start',
            ownerStartTime: 'owner-start',
        };
        const entryPath = join(registryDirectory, `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}live.json`);
        await writeFile(entryPath, JSON.stringify(entry), 'utf8');
        const terminate = vi.fn(async () => true);

        await expect(
            reapOrphanedManagedProcesses(namespacePath, {
                isProcessAlive: () => true,
                readProcessIdentity: async () => ({
                    executablePath: '/electron',
                    arguments: ['electron'],
                    startTime: 'owner-start',
                }),
                terminateProcessTree: terminate,
                platform: 'linux',
            }),
        ).resolves.toBe(0);

        expect(terminate).not.toHaveBeenCalled();
        await expect(access(entryPath)).resolves.toBeUndefined();
    });

    it.each(['dead-root', 'failed-taskkill-root-exit'] as const)(
        'retains Windows registry and scratch with unproven descendants: %s',
        async (mode) => {
            const namespace = await createTemporaryDirectory();
            const registry = getManagedProcessRegistryDirectory(namespace);
            await mkdir(registry);
            const scratchPath = await createManagedScratchTempDir('native-command-', namespace);
            const ownedFile = join(scratchPath, 'input.pdf');
            await writeFile(ownedFile, 'still owned by a possible descendant');
            const entryPath = join(registry, `${MANAGED_PROCESS_REGISTRY_ENTRY_PREFIX}windows.json`);
            const entry: IManagedProcessRegistryEntry = {
                version: 1,
                pid: 4242,
                ownerPid: 4241,
                binaryPath: '/native/qpdf.exe',
                processStartTime: '2026-10-01T09:59:59.8123456Z',
                ownerStartTime: 'owner-start',
                scratchPath,
            };
            await writeFile(entryPath, JSON.stringify(entry));
            let rootAlive = mode !== 'dead-root';
            await expect(
                reapOrphanedManagedProcesses(namespace, {
                    platform: 'win32',
                    isProcessAlive: (pid) => pid === entry.pid && rootAlive,
                    readProcessIdentity: async () => ({
                        executablePath: entry.binaryPath,
                        arguments: [entry.binaryPath],
                        startTime: entry.processStartTime!,
                    }),
                    terminateProcessTree: async () => {
                        rootAlive = false;
                        return false;
                    },
                }),
            ).resolves.toBe(0);
            expect(JSON.parse(await readFile(entryPath, 'utf8'))).toEqual(entry);
            expect(await readFile(ownedFile, 'utf8')).toBe('still owned by a possible descendant');
        },
    );
});
