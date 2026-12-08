import type * as TFsPromisesOriginalModule from 'fs/promises';
import type * as TNodeCryptoOriginalModule from 'node:crypto';
import type * as TViMockOriginalModule from '@electron/file-access/workingCopyMutationCommitSignal';

import {mkdtempSync, readFileSync, readlinkSync, rmSync, symlinkSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {assertDestinationWritable} from '@electron/file-access/documentPublication';

const mocks = vi.hoisted(() => ({
    close: vi.fn(),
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
        mocks.open.mockResolvedValue({
            close: mocks.close,
            sync: mocks.sync,
        });
        mocks.readFile.mockRejectedValue(Object.assign(new Error('not found'), {code: 'ENOENT'}));
        mocks.rename.mockResolvedValue(undefined);
        mocks.stat.mockResolvedValue({isFile: () => true});
        mocks.unlink.mockResolvedValue(undefined);
        mocks.sync.mockResolvedValue(undefined);
    });

    afterEach(() => {
        setPlatform(originalPlatform);
    });

    it('still rejects unexpected temp-file fsync failures', async () => {
        setPlatform('darwin');
        const fsyncError = Object.assign(new Error('operation not permitted, fsync'), {code: 'EPERM'});
        mocks.sync.mockRejectedValueOnce(fsyncError);

        const {atomicReplace} = await import('@electron/utils/atomicReplace');

        await expect(atomicReplace('/out/tmp.pdf', '/out/extract.pdf')).rejects.toThrow('operation not permitted');

        expect(mocks.rename).not.toHaveBeenCalled();
        expect(mocks.close).toHaveBeenCalledTimes(1);
    });

    it('checks a destination witness immediately before the POSIX rename', async () => {
        setPlatform('linux');
        const conflict = new Error('destination changed');
        const assertDestinationCurrent = vi.fn().mockRejectedValue(conflict);
        const {atomicReplace} = await import('@electron/utils/atomicReplace');

        await expect(atomicReplace('/out/tmp.pdf', '/out/extract.pdf', {assertDestinationCurrent})).rejects.toBe(conflict);

        expect(assertDestinationCurrent).toHaveBeenCalledOnce();
        expect(mocks.markMutationCommitStarted).not.toHaveBeenCalled();
        expect(mocks.rename).not.toHaveBeenCalled();
    });

    it('checks a destination witness before the Windows backup rename', async () => {
        setPlatform('win32');
        const conflict = new Error('destination changed');
        const assertDestinationCurrent = vi.fn().mockRejectedValue(conflict);
        const {atomicReplace} = await import('@electron/utils/atomicReplace');

        await expect(atomicReplace('C:\\out\\tmp.pdf', 'C:\\out\\extract.pdf', {assertDestinationCurrent})).rejects.toBe(conflict);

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
            const {atomicReplace} = await import('@electron/utils/atomicReplace');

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
            throw Object.assign(new Error('destination disappeared'), {code: 'ENOENT'});
        });

        try {
            await expect(assertDestinationWritable(destination)).resolves.toBeUndefined();
        } finally {
            rmSync(root, {force: true, recursive: true});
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
                    throw Object.assign(new Error('sharing violation'), {code: 'EBUSY'});
                });
                mocks.rename.mockImplementation(actualFs.rename);
                const admitted = readFileSync(destinationPath, 'utf8');
                const {atomicReplace} = await import('@electron/utils/atomicReplace');

                const assertDestinationCurrent = async () => {
                    if (readFileSync(destinationPath, 'utf8') !== admitted) {
                        throw new Error('Original file changed on disk');
                    }
                };

                await expect(atomicReplace(sourcePath, destinationPath, {assertDestinationCurrent})).rejects.toThrow(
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
    // T3: the no-hard-link fallback must preserve occupied directory entries.
    it.each(['file', 'symlink', 'missing'] as const)('keeps a no-link destination safe: %s', async (kind) => {
        const root = mkdtempSync(join(tmpdir(), 'evb-move-no-link-'));
        const fs = await vi.importActual<typeof TFsPromisesOriginalModule>('fs/promises');
        vi.doMock('fs/promises', () => ({
            ...fs,
            link: async () => {
                throw Object.assign(new Error('No hard links'), {code: 'ENOTSUP'});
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
            const {moveFileToMissingPath} = await import('@electron/utils/atomicReplace');
            if (kind === 'missing') {
                await moveFileToMissingPath(source, destination);
                expect(await fs.readFile(destination, 'utf8')).toBe('export bytes');
            } else {
                await expect(moveFileToMissingPath(source, destination)).rejects.toMatchObject({code: 'EEXIST'});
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
                throw Object.assign(new Error('No hard links'), {code: 'ENOTSUP'});
            },
        }));
        try {
            const destination = join(root, 'original.pdf');
            const staged = join(root, 'staged.pdf');
            const backup = `${destination}.bak-123456789abcdef0`;
            await fs.writeFile(destination, 'original');
            await fs.writeFile(staged, 'accepted-saved-work');
            const {capturePathSaveWitness} = await import('@electron/file-access/originalPathSaveWitness');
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
            const {atomicReplace} = await import('@electron/utils/atomicReplace');
            await atomicReplace(staged, destination, {
                durable: false,
                assertDestinationCurrent: async () => {
                    throw new Error('Stop after recovery');
                },
            }).catch(() => undefined);
            expect(readFileSync(destination, 'utf8')).toBe(
                cut === 'install' ? 'accepted-saved-work' : cut === 'displace' && edited ? 'external' : 'original',
            );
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
