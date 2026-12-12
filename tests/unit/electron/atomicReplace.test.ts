import type * as TFsPromisesOriginalModule from 'fs/promises';
import type * as TNodeCryptoOriginalModule from 'node:crypto';
import type * as TViMockOriginalModule from '@electron/file-access/workingCopyMutationCommitSignal';

import { mkdtempSync, readFileSync, readlinkSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { assertDestinationWritable } from '@electron/file-access/documentPublication';

const mocks = vi.hoisted(() => ({
    close: vi.fn(),
    link: vi.fn(),
    markMutationCommitStarted: vi.fn(),
    open: vi.fn(),
    readFile: vi.fn(),
    rename: vi.fn(),
    stat: vi.fn(),
    sync: vi.fn(),
    unlink: vi.fn(),
}));

const originalPlatform = process.platform;

vi.mock('node:crypto', async (importOriginal) => ({
    ...(await importOriginal<typeof TNodeCryptoOriginalModule>()),
    randomBytes: () => Buffer.from('fixed-id'),
}));

vi.mock('fs/promises', async (importOriginal) => ({
    ...(await importOriginal<typeof TFsPromisesOriginalModule>()),
    link: (...args: unknown[]) => mocks.link(...args),
    open: (...args: unknown[]) => mocks.open(...args),
    readFile: (...args: unknown[]) => mocks.readFile(...args),
    rename: (...args: unknown[]) => mocks.rename(...args),
    stat: (...args: unknown[]) => mocks.stat(...args),
    unlink: (...args: unknown[]) => mocks.unlink(...args),
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
    }),
}));
vi.mock('@electron/file-access/workingCopyMutationCommitSignal', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    markActiveWorkingCopyMutationCommitStarted: mocks.markMutationCommitStarted,
}));

function setPlatform(platform: NodeJS.Platform) {
    Object.defineProperty(process, 'platform', {
        configurable: true,
        value: platform,
    });
}

describe('atomicReplace', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.close.mockResolvedValue(undefined);
        mocks.link.mockResolvedValue(undefined);
        mocks.open.mockResolvedValue({
            close: mocks.close,
            sync: mocks.sync,
        });
        mocks.readFile.mockRejectedValue(Object.assign(new Error('not found'), { code: 'ENOENT' }));
        mocks.rename.mockResolvedValue(undefined);
        mocks.stat.mockResolvedValue({ isFile: () => true });
        mocks.unlink.mockResolvedValue(undefined);
        mocks.sync.mockResolvedValue(undefined);
    });

    afterEach(() => {
        setPlatform(originalPlatform);
    });

    it('still rejects unexpected temp-file fsync failures', async () => {
        setPlatform('darwin');
        const fsyncError = Object.assign(new Error('operation not permitted, fsync'), { code: 'EPERM' });
        mocks.sync.mockRejectedValueOnce(fsyncError);

        const { atomicReplace } = await import('@electron/utils/atomicReplace');

        await expect(atomicReplace('/out/tmp.pdf', '/out/extract.pdf')).rejects.toThrow('operation not permitted');

        expect(mocks.rename).not.toHaveBeenCalled();
        expect(mocks.close).toHaveBeenCalledTimes(1);
    });

    it('checks a destination witness immediately before the POSIX rename', async () => {
        setPlatform('linux');
        const conflict = new Error('destination changed');
        const assertDestinationCurrent = vi.fn().mockRejectedValue(conflict);
        const { atomicReplace } = await import('@electron/utils/atomicReplace');

        await expect(atomicReplace('/out/tmp.pdf', '/out/extract.pdf', { assertDestinationCurrent })).rejects.toBe(conflict);

        expect(assertDestinationCurrent).toHaveBeenCalledOnce();
        expect(mocks.markMutationCommitStarted).not.toHaveBeenCalled();
        expect(mocks.rename).not.toHaveBeenCalled();
    });

    it('checks a destination witness before the Windows backup rename', async () => {
        setPlatform('win32');
        const conflict = new Error('destination changed');
        const assertDestinationCurrent = vi.fn().mockRejectedValue(conflict);
        const { atomicReplace } = await import('@electron/utils/atomicReplace');

        await expect(atomicReplace('C:\\out\\tmp.pdf', 'C:\\out\\extract.pdf', { assertDestinationCurrent })).rejects.toBe(conflict);

        expect(assertDestinationCurrent).toHaveBeenCalledOnce();
        expect(mocks.markMutationCommitStarted).not.toHaveBeenCalled();
        expect(mocks.rename).not.toHaveBeenCalled();
    });

    it('rejects a symlink destination before replacing its leaf', async () => {
        setPlatform('darwin');
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-atomic-replace-symlink-'));
        const sourcePath = join(tempRoot, 'source.pdf');
        const referentPath = join(tempRoot, 'referent.pdf');
        const destinationPath = join(tempRoot, 'destination.pdf');
        writeFileSync(sourcePath, 'new bytes');
        writeFileSync(referentPath, 'referent bytes');
        symlinkSync(referentPath, destinationPath);

        try {
            const { atomicReplace } = await import('@electron/utils/atomicReplace');

            await expect(atomicReplace(sourcePath, destinationPath)).rejects.toThrow(
                `Invalid file path: symlink path segment is not allowed (${destinationPath})`,
            );

            expect(mocks.rename).not.toHaveBeenCalled();
            expect(readlinkSync(destinationPath)).toBe(referentPath);
            expect(readFileSync(referentPath, 'utf8')).toBe('referent bytes');
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('accepts a destination that disappears before the write-permission probe opens it', async () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-publication-writable-'));
        const destination = join(root, 'report.pdf');
        writeFileSync(destination, 'original');
        mocks.open.mockImplementationOnce(async () => {
            rmSync(destination);
            throw Object.assign(new Error('destination disappeared'), { code: 'ENOENT' });
        });

        try {
            await expect(assertDestinationWritable(destination)).resolves.toBeUndefined();
        } finally {
            rmSync(root, { force: true, recursive: true });
        }
    });

    it.each(['extract.pdf', 'extract.txt'])(
        'refuses to move aside a %s that changed after the first replacement was refused',
        async (name) => {
            setPlatform('win32');
            const root = mkdtempSync(join(tmpdir(), 'evb-atomic-replace-fallback-'));
            try {
                const destinationPath = join(root, name);
                const sourcePath = join(root, 'staged.tmp');
                writeFileSync(destinationPath, 'OPENED-REVISION');
                writeFileSync(sourcePath, 'EVB-REVISION');
                const actualFs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
                mocks.open.mockImplementation(actualFs.open);
                mocks.rename.mockImplementationOnce(async () => {
                    // Another editor writes its revision while the first attempt is refused.
                    writeFileSync(destinationPath, 'OTHER-EDITOR-REVISION');
                    throw Object.assign(new Error('sharing violation'), { code: 'EBUSY' });
                });
                mocks.rename.mockImplementation(actualFs.rename);
                const admitted = readFileSync(destinationPath, 'utf8');
                const { atomicReplace } = await import('@electron/utils/atomicReplace');

                const assertDestinationCurrent = async () => {
                    if (readFileSync(destinationPath, 'utf8') !== admitted) {
                        throw new Error('Original file changed on disk');
                    }
                };

                await expect(atomicReplace(sourcePath, destinationPath, { assertDestinationCurrent })).rejects.toThrow(
                    'Original file changed on disk',
                );

                expect(readFileSync(destinationPath, 'utf8')).toBe('OTHER-EDITOR-REVISION');
                expect(readFileSync(sourcePath, 'utf8')).toBe('EVB-REVISION');
            } finally {
                rmSync(root, {
                    force: true,
                    recursive: true,
                });
            }
        },
    );

    it.each(['EBUSY', 'EPERM', 'EACCES'] as const)(
        'retries transient Windows %s lock on same-name rename using bounded backoff and succeeds before fallback',
        async (code) => {
            const sleeps: number[] = [];
            mocks.rename
                .mockRejectedValueOnce(Object.assign(new Error(`transient ${code} #1`), { code }))
                .mockRejectedValueOnce(Object.assign(new Error(`transient ${code} #2`), { code }))
                .mockResolvedValueOnce(undefined);

            const { atomicReplace } = await import('@electron/utils/atomicReplace');
            await atomicReplace('C:\\out\\tmp.pdf', 'C:\\out\\extract.pdf', {
                durable: false,
                windowsRetry: {
                    platform: 'win32',
                    sleep: async (ms) => {
                        sleeps.push(ms);
                    },
                },
            });

            expect(mocks.rename).toHaveBeenCalledTimes(3);
            expect(sleeps).toEqual([10, 25]);
        },
    );

    it('exhausts Windows retry budget [10, 25, 50, 100, 200] ms and fails cleanly when destination is missing', async () => {
        const sleeps: number[] = [];
        const busy = Object.assign(new Error('sharing violation'), { code: 'EBUSY' });
        mocks.rename.mockRejectedValue(busy);
        mocks.stat.mockImplementation(async (target: unknown) => {
            if (target === 'C:\\out\\extract.pdf') {
                throw Object.assign(new Error('missing'), { code: 'ENOENT' });
            }
            return { isFile: () => true };
        });

        const { atomicReplace } = await import('@electron/utils/atomicReplace');
        await expect(
            atomicReplace('C:\\out\\tmp.pdf', 'C:\\out\\extract.pdf', {
                durable: false,
                windowsRetry: {
                    platform: 'win32',
                    sleep: async (ms) => {
                        sleeps.push(ms);
                    },
                },
            }),
        ).rejects.toBe(busy);

        expect(mocks.rename).toHaveBeenCalledTimes(6);
        expect(sleeps).toEqual([10, 25, 50, 100, 200]);
    });

    it.each([
        { platform: 'win32' as const, code: 'EXDEV' },
        { platform: 'win32' as const, code: 'ENOTEMPTY' },
        { platform: 'darwin' as const, code: 'EBUSY' },
        { platform: 'linux' as const, code: 'EACCES' },
    ])('does not retry $code on $platform', async ({ platform, code }) => {
        const sleeps: number[] = [];
        const err = Object.assign(new Error(`fail ${code}`), { code });
        mocks.rename.mockRejectedValueOnce(err);
        mocks.stat.mockImplementation(async (target: unknown) => {
            if (target === '/out/extract.pdf') {
                throw Object.assign(new Error('missing'), { code: 'ENOENT' });
            }
            return { isFile: () => true };
        });

        const { atomicReplace } = await import('@electron/utils/atomicReplace');
        await expect(
            atomicReplace('/out/tmp.pdf', '/out/extract.pdf', {
                durable: false,
                windowsRetry: {
                    platform,
                    sleep: async (ms) => {
                        sleeps.push(ms);
                    },
                },
            }),
        ).rejects.toBe(err);

        expect(mocks.rename).toHaveBeenCalledTimes(1);
        expect(sleeps).toEqual([]);
    });

    it.each(['EPERM', 'EBUSY'] as const)(
        'preserves the recovery journal when backup stat returns %s after failed promotion',
        async (statErrorCode) => {
            const root = mkdtempSync(join(tmpdir(), 'evb-atomic-journal-preserve-'));
            try {
                const destination = join(root, 'settings.json');
                const staged = join(root, '.staged.tmp');
                const journal = `${destination}.evb-atomic-replace.json`;
                writeFileSync(destination, '{"theme":"dark"}\n');
                writeFileSync(staged, '{"theme":"light"}\n');
                const actualFs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');

                mocks.open.mockImplementation(actualFs.open);
                mocks.readFile.mockImplementation(actualFs.readFile);
                mocks.unlink.mockImplementation(actualFs.unlink);

                const promotionFailure = Object.assign(new Error('promotion blocked'), { code: 'EACCES' });
                let observedBackupPath = '';
                mocks.rename.mockImplementation(async (from: unknown, to: unknown) => {
                    const src = String(from);
                    const dst = String(to);
                    if (src === staged && dst === destination) {
                        throw Object.assign(new Error('same-name replace refused'), { code: 'ENOTEMPTY' });
                    }
                    if (src === destination && dst.startsWith(`${destination}.bak-`)) {
                        observedBackupPath = dst;
                        return actualFs.rename(src, dst);
                    }
                    return actualFs.rename(src, dst);
                });
                mocks.link.mockImplementation(async (from: unknown, to: unknown) => {
                    if (String(from) === staged && String(to) === destination) {
                        throw promotionFailure;
                    }
                    return actualFs.link(String(from), String(to));
                });
                mocks.stat.mockImplementation(async (target: unknown) => {
                    if (observedBackupPath && String(target) === observedBackupPath) {
                        throw Object.assign(new Error(`stat failed ${statErrorCode}`), { code: statErrorCode });
                    }
                    return actualFs.stat(String(target));
                });

                const { atomicReplace } = await import('@electron/utils/atomicReplace');
                await expect(
                    atomicReplace(staged, destination, {
                        durable: false,
                        windowsRetry: {
                            platform: 'win32',
                            sleep: async () => undefined,
                        },
                    }),
                ).rejects.toBe(promotionFailure);

                // Journal and displaced backup must both remain intact for subsequent recovery.
                expect((JSON.parse(readFileSync(journal, 'utf8')) as { backupPath?: string }).backupPath).toBe(observedBackupPath);
                expect(readFileSync(observedBackupPath, 'utf8')).toBe('{"theme":"dark"}\n');
            } finally {
                rmSync(root, { force: true, recursive: true });
            }
        },
    );

    it('shares one pre-displacement retry budget across staged open and Windows renames', async () => {
        const sleepDelays: number[] = [];
        let openCalls = 0;
        let renameCalls = 0;
        mocks.open.mockImplementation(async (target: unknown) => {
            if (String(target) === '/out/.staged.tmp') {
                openCalls += 1;
                if (openCalls <= 2) {
                    throw Object.assign(new Error('av scanning staged file'), { code: 'EBUSY' });
                }
            }
            return { close: mocks.close, sync: mocks.sync };
        });
        mocks.rename.mockImplementation(async () => {
            renameCalls += 1;
            if (renameCalls <= 2) {
                throw Object.assign(new Error('destination locked'), { code: 'EPERM' });
            }
            return undefined;
        });

        const { atomicReplace } = await import('@electron/utils/atomicReplace');
        await atomicReplace('/out/.staged.tmp', '/out/doc.pdf', {
            durable: true,
            windowsRetry: {
                platform: 'win32',
                delaysMs: [10, 25, 50, 100, 200],
                sleep: async (ms) => {
                    sleepDelays.push(ms);
                },
            },
        });

        expect(openCalls).toBe(3);
        expect(renameCalls).toBe(3);
        expect(sleepDelays).toEqual([10, 25, 50, 100]);
    });

    it('accepts a FAT32-renumbered installed destination during Windows journal replay', async () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-atomic-fat32-replay-'));
        try {
            const actualFs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
            mocks.link.mockImplementation(actualFs.link);
            mocks.open.mockImplementation(actualFs.open);
            mocks.readFile.mockImplementation(actualFs.readFile);
            mocks.rename.mockImplementation(actualFs.rename);
            mocks.stat.mockImplementation(actualFs.stat);
            mocks.unlink.mockImplementation(actualFs.unlink);

            const destination = join(root, 'doc.pdf');
            const staged = join(root, '.staged.tmp');
            const backup = `${destination}.bak-0123456789abcdef`;
            const journal = `${destination}.evb-atomic-replace.json`;
            writeFileSync(destination, 'old-bytes');
            writeFileSync(staged, 'new-bytes');

            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(destination))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(staged))!.getSnapshotForJournal();
            const renumberedSourceSnapshot = {
                ...sourceSnapshot,
                inode: (BigInt(sourceSnapshot.inode) + 999n).toString(),
            };
            await actualFs.rename(destination, backup);
            await actualFs.rename(staged, destination);
            writeFileSync(
                journal,
                JSON.stringify({
                    version: 1,
                    sourcePath: staged,
                    destinationPath: destination,
                    backupPath: backup,
                    destinationSnapshot,
                    sourceSnapshot: renumberedSourceSnapshot,
                }),
            );

            const { recoverWindowsAtomicReplace } = await import('@electron/utils/atomicReplace');
            await expect(recoverWindowsAtomicReplace(destination, { windowsRetry: { platform: 'win32' } })).resolves.toBe(true);
            expect(readFileSync(destination, 'utf8')).toBe('new-bytes');
            expect(() => readFileSync(journal, 'utf8')).toThrow();
            expect(() => readFileSync(backup, 'utf8')).toThrow();
        } finally {
            rmSync(root, { force: true, recursive: true });
        }
    });

    it('refuses to delete backup during replay when a foreign recreation shares size and sampled edges', async () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-atomic-foreign-edge-'));
        try {
            const actualFs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
            mocks.link.mockImplementation(actualFs.link);
            mocks.open.mockImplementation(actualFs.open);
            mocks.readFile.mockImplementation(actualFs.readFile);
            mocks.rename.mockImplementation(actualFs.rename);
            mocks.stat.mockImplementation(actualFs.stat);
            mocks.unlink.mockImplementation(actualFs.unlink);

            const destination = join(root, 'doc.pdf');
            const staged = join(root, '.staged.tmp');
            const backup = `${destination}.bak-0123456789abcdef`;
            const journal = `${destination}.evb-atomic-replace.json`;
            const original = Buffer.alloc(1024 * 1024, 0x41);
            const foreign = Buffer.from(original);
            foreign[128 * 1024] = 0x5a;
            writeFileSync(destination, original);
            writeFileSync(staged, Buffer.alloc(1024 * 1024, 0x42));

            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(destination))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(staged))!.getSnapshotForJournal();
            await actualFs.rename(destination, backup);
            writeFileSync(destination, foreign);
            writeFileSync(
                journal,
                JSON.stringify({
                    version: 1,
                    sourcePath: staged,
                    destinationPath: destination,
                    backupPath: backup,
                    destinationSnapshot,
                    sourceSnapshot,
                }),
            );

            const { recoverWindowsAtomicReplace } = await import('@electron/utils/atomicReplace');
            await expect(recoverWindowsAtomicReplace(destination, { windowsRetry: { platform: 'win32' } })).rejects.toThrow(
                'refused to overwrite destination',
            );
            expect((JSON.parse(readFileSync(journal, 'utf8')) as { backupPath?: string }).backupPath).toBe(backup);
            expect(readFileSync(backup)[128 * 1024]).toBe(0x41);
        } finally {
            rmSync(root, { force: true, recursive: true });
        }
    });

    it('succeeds when fallback link commits new bytes and staging unlink hits EBUSY', async () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-atomic-unlink-ebusy-'));
        try {
            const actualFs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
            const destination = join(root, 'doc.pdf');
            const staged = join(root, '.staged.tmp');
            writeFileSync(destination, 'old-bytes');
            writeFileSync(staged, 'new-bytes');

            mocks.link.mockImplementation(actualFs.link);
            mocks.open.mockImplementation(actualFs.open);
            mocks.readFile.mockImplementation(actualFs.readFile);
            mocks.stat.mockImplementation(actualFs.stat);
            mocks.rename.mockImplementation(async (from: unknown, to: unknown) => {
                if (String(from) === staged && String(to) === destination) {
                    throw Object.assign(new Error('same-name replace refused'), { code: 'ENOTEMPTY' });
                }
                return actualFs.rename(String(from), String(to));
            });
            mocks.unlink.mockImplementation(async (target: unknown) => {
                if (String(target) === staged) {
                    throw Object.assign(new Error('staged file still scanned'), { code: 'EBUSY' });
                }
                return actualFs.unlink(String(target));
            });

            const { atomicReplace } = await import('@electron/utils/atomicReplace');
            await expect(
                atomicReplace(staged, destination, {
                    durable: false,
                    windowsRetry: { platform: 'win32', sleep: async () => undefined },
                }),
            ).resolves.toBeUndefined();
            expect(readFileSync(destination, 'utf8')).toBe('new-bytes');
        } finally {
            rmSync(root, { force: true, recursive: true });
        }
    });

    // T3: the no-hard-link fallback must preserve occupied directory entries.
    it.each(['file', 'symlink', 'missing'] as const)('keeps a no-link destination safe: %s', async (kind) => {
        const root = mkdtempSync(join(tmpdir(), 'evb-move-no-link-'));
        const fs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
        vi.doMock('fs/promises', () => ({
            ...fs,
            link: async () => {
                throw Object.assign(new Error('No hard links'), { code: 'ENOTSUP' });
            },
        }));
        try {
            const source = join(root, 'staged.tmp');
            const destination = join(root, 'export.png');
            await fs.writeFile(source, 'export bytes');
            if (kind === 'file') {
                await fs.writeFile(destination, 'earlier bytes');
            }
            if (kind === 'symlink') {
                await fs.symlink(join(root, 'absent'), destination);
            }
            const { moveFileToMissingPath } = await import('@electron/utils/atomicReplace');
            if (kind === 'missing') {
                await moveFileToMissingPath(source, destination);
                expect(await fs.readFile(destination, 'utf8')).toBe('export bytes');
            } else {
                await expect(moveFileToMissingPath(source, destination)).rejects.toMatchObject({ code: 'EEXIST' });
                expect(await fs.readFile(source, 'utf8')).toBe('export bytes');
                if (kind === 'file') {
                    expect(await fs.readFile(destination, 'utf8')).toBe('earlier bytes');
                } else {
                    expect(await fs.readlink(destination)).toBe(join(root, 'absent'));
                }
            }
        } finally {
            vi.doUnmock('fs/promises');
            rmSync(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it.each([
        ['journal', false],
        ['journal', true],
        ['displace', false],
        ['displace', true],
        ['install', false],
        ['install', true],
    ] as const)('restores a no-link Windows crash at %s, edited=%s', async (cut, edited) => {
        setPlatform('win32');
        const root = mkdtempSync(join(tmpdir(), 'evb-atomic-no-link-crash-'));
        const fs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
        vi.doMock('fs/promises', () => ({
            ...fs,
            link: async () => {
                throw Object.assign(new Error('No hard links'), { code: 'ENOTSUP' });
            },
        }));
        try {
            const destination = join(root, 'original.pdf');
            const staged = join(root, 'staged.pdf');
            const backup = `${destination}.bak-123456789abcdef0`;
            await fs.writeFile(destination, 'original');
            await fs.writeFile(staged, 'accepted-saved-work');
            const { capturePathSaveWitness } = await import('@electron/file-access/originalPathSaveWitness');
            const destinationSnapshot = (await capturePathSaveWitness(destination))!.getSnapshotForJournal();
            const sourceSnapshot = (await capturePathSaveWitness(staged))!.getSnapshotForJournal();
            await fs.writeFile(
                `${destination}.evb-atomic-replace.json`,
                JSON.stringify({
                    version: 1,
                    sourcePath: staged,
                    destinationPath: destination,
                    backupPath: backup,
                    destinationSnapshot,
                    sourceSnapshot,
                }),
            );
            if (cut !== 'journal') {
                if (edited) {
                    await fs.writeFile(destination, 'external');
                }
                await fs.rename(destination, backup);
                if (cut === 'install') {
                    await fs.rename(staged, destination);
                }
            }
            const { atomicReplace } = await import('@electron/utils/atomicReplace');
            await atomicReplace(staged, destination, {
                durable: false,
                assertDestinationCurrent: async () => {
                    throw new Error('Stop after recovery');
                },
            }).catch(() => undefined);
            if (cut === 'displace' && edited) {
                // Witness mismatch on backup is caught BEFORE restoring into the missing destination.
                expect(() => readFileSync(destination, 'utf8')).toThrow();
                expect(readFileSync(backup, 'utf8')).toBe('external');
                expect(
                    (JSON.parse(readFileSync(`${destination}.evb-atomic-replace.json`, 'utf8')) as { backupPath?: string }).backupPath,
                ).toBe(backup);
            } else {
                expect(readFileSync(destination, 'utf8')).toBe(cut === 'install' ? 'accepted-saved-work' : 'original');
            }
            if (cut === 'install' && edited) {
                expect(readFileSync(backup, 'utf8')).toBe('external');
            }
        } finally {
            vi.doUnmock('fs/promises');
            rmSync(root, {
                force: true,
                recursive: true,
            });
        }
    });
});
