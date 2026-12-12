import { constants } from 'node:fs';
import { copyFile, link, mkdtemp, chmod, readFile, readdir, rename, rm, writeFile, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import type { IStoreFile } from '@document-store/storePort';
import { createDesktopPublication } from '@electron/file-access/documentPublication';
import { capturePathSaveWitness } from '@electron/file-access/originalPathSaveWitness';
import { resolveNativeProcessSupervisorPath } from '@electron/native-tools/resolveNativeToolsBase';
import { atomicReplace, recoverWindowsAtomicReplace } from '@electron/utils/atomicReplace';

vi.mock('fs/promises', { spy: true });
vi.mock('@electron/native-tools/resolveNativeToolsBase', { spy: true });

const execExchange = vi.hoisted(() => vi.fn<(command: string, args: string[]) => Promise<{ stdout: string }>>());
vi.mock('node:child_process', async (importOriginal) => {
    const original = await importOriginal<typeof import('node:child_process')>();
    const { promisify } = await import('node:util');
    const execFile = (command: string, _args: string[], callback: (error: Error) => void) => {
        if (command !== '/bin/df') {
            throw new Error(`Unexpected executable: ${command}`);
        }
        // Use the ordinary exclusive copy path and keep subprocesses out of the fixture.
        callback(new Error('Fixture volume does not support APFS clones'));
    };
    return { ...original, execFile: Object.assign(execFile, { [promisify.custom]: execExchange }) };
});

describe('atomicReplace real filesystem policy', () => {
    let root = '';

    afterEach(async () => {
        vi.restoreAllMocks();
        await rm(root, {
            force: true,
            recursive: true,
        });
    });

    it('finishes a published Windows replacement whose cleanup removed the backup but not the journal', async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-journal-'));
        const destination = join(root, 'manifest.json');
        const source = join(root, '.next.tmp');
        await writeFile(destination, 'old manifest');
        await writeFile(source, 'new manifest');
        const [destinationWitness, sourceWitness] = await Promise.all([
            capturePathSaveWitness(destination),
            capturePathSaveWitness(source),
        ]);
        const journal = `${destination}.evb-atomic-replace.json`;
        const writeJournal = () =>
            writeFile(
                journal,
                JSON.stringify({
                    version: 1,
                    sourcePath: source,
                    destinationPath: destination,
                    backupPath: `${destination}.bak-0123456789abcdef`,
                    destinationSnapshot: destinationWitness!.getSnapshotForJournal(),
                    sourceSnapshot: sourceWitness!.getSnapshotForJournal(),
                }),
            );
        // The new file was published and its backup removed; only the journal remains.
        await rm(destination);
        await rename(source, destination);
        await writeJournal();

        await recoverWindowsAtomicReplace(destination);

        expect(await readFile(destination, 'utf8')).toBe('new manifest');
        expect(await readdir(root)).toEqual(['manifest.json']);

        // A destination that is neither recorded file is still not overwritten.
        await writeFile(destination, 'someone else');
        await writeJournal();
        await expect(recoverWindowsAtomicReplace(destination)).rejects.toThrow('refused to overwrite');
        expect(await readFile(destination, 'utf8')).toBe('someone else');
    });

    it('verifies backup witness before restoring a missing destination and handles replay after partial link or install cleanup', async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-replay-'));
        const destination = join(root, 'state.json');
        const source = join(root, '.next.tmp');
        const backup = `${destination}.bak-0123456789abcdef`;
        const journal = `${destination}.evb-atomic-replace.json`;
        await writeFile(destination, 'original-state');
        await writeFile(source, 'updated-state');
        const [destinationWitness, sourceWitness] = await Promise.all([
            capturePathSaveWitness(destination),
            capturePathSaveWitness(source),
        ]);
        const writeJournal = () =>
            writeFile(
                journal,
                JSON.stringify({
                    version: 1,
                    sourcePath: source,
                    destinationPath: destination,
                    backupPath: backup,
                    destinationSnapshot: destinationWitness!.getSnapshotForJournal(),
                    sourceSnapshot: sourceWitness!.getSnapshotForJournal(),
                }),
            );

        // 1. Missing destination with tampered backup: witness must fail BEFORE moving backup into destination.
        await rm(destination);
        await writeFile(backup, 'tampered-backup-bytes');
        await writeJournal();
        await expect(recoverWindowsAtomicReplace(destination)).rejects.toThrow();
        await expect(stat(destination)).rejects.toMatchObject({ code: 'ENOENT' });
        expect(await readFile(backup, 'utf8')).toBe('tampered-backup-bytes');
        expect((JSON.parse(await readFile(journal, 'utf8')) as { backupPath?: string }).backupPath).toBe(backup);

        // 2. Replay after link + failed backup unlink (nlink=2, destination and backup are the same original file).
        await rm(backup);
        await writeFile(backup, 'original-state');
        await link(backup, destination);
        await writeJournal();
        await expect(recoverWindowsAtomicReplace(destination)).resolves.toBe(true);
        expect(await readFile(destination, 'utf8')).toBe('original-state');
        expect((await readdir(root)).sort()).toEqual(['.next.tmp', 'state.json']);

        // 3. Replay after install + failed backup unlink (destination has new file, backup still has old file).
        await writeFile(backup, 'original-state');
        await rename(source, destination);
        await writeJournal();
        await expect(recoverWindowsAtomicReplace(destination)).resolves.toBe(true);
        expect(await readFile(destination, 'utf8')).toBe('updated-state');
        expect(await readdir(root)).toEqual(['state.json']);
    });

    it.skipIf(process.platform === 'win32')('publishes a read-only copy-on-write Save As staging file', async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-readonly-'));
        const sourcePath = join(root, 'source.pdf');
        const stagingPath = join(root, 'staging.pdf');
        const destinationPath = join(root, 'saved.pdf');
        await writeFile(sourcePath, '%PDF-1.7\nsource bytes\n%%EOF');
        await chmod(sourcePath, 0o444);
        await copyFile(sourcePath, stagingPath, constants.COPYFILE_FICLONE);
        await atomicReplace(stagingPath, destinationPath);
        await expect(readFile(destinationPath, 'utf8')).resolves.toBe('%PDF-1.7\nsource bytes\n%%EOF');
        expect((await stat(sourcePath)).mode & 0o777).toBe(0o444);
    });

    it.skipIf(process.platform === 'win32')('keeps a private destination private and leaves a linked source alone', async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-mode-'));
        const destinationPath = join(root, 'private.pdf');
        const stagingPath = join(root, 'staging.pdf');
        await writeFile(destinationPath, 'old bytes', { mode: 0o600 });
        await chmod(destinationPath, 0o600);
        await writeFile(stagingPath, 'new bytes');
        await chmod(stagingPath, 0o644);

        await atomicReplace(stagingPath, destinationPath);

        await expect(readFile(destinationPath, 'utf8')).resolves.toBe('new bytes');
        expect((await stat(destinationPath)).mode & 0o777).toBe(0o600);

        // A staged hard link shares the source's inode; the source keeps its mode.
        const sourcePath = join(root, 'source.pdf');
        const linkedPath = join(root, 'linked.pdf');
        await writeFile(sourcePath, 'source bytes');
        await chmod(sourcePath, 0o644);
        await link(sourcePath, linkedPath);
        await atomicReplace(linkedPath, destinationPath);
        expect((await stat(sourcePath)).mode & 0o777).toBe(0o644);
        // ...while the destination still keeps its own.
        expect((await stat(destinationPath)).mode & 0o777).toBe(0o600);
        await expect(readFile(destinationPath, 'utf8')).resolves.toBe('source bytes');
    });

    it.skipIf(process.platform === 'win32').each([false, true])(
        'keeps old private bytes when chmod is refused (durable=%s)',
        async (durable) => {
            root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-mode-refused-'));
            const destinationPath = join(root, 'private.pdf');
            const stagingPath = join(root, 'staging.pdf');
            await writeFile(destinationPath, 'old bytes');
            await chmod(destinationPath, 0o600);
            await writeFile(stagingPath, 'new bytes');
            await chmod(stagingPath, 0o644);
            const { chmod: productChmod } = await import('fs/promises');
            vi.mocked(productChmod).mockRejectedValueOnce(Object.assign(new Error('Operation not permitted'), { code: 'EPERM' }));

            await expect(atomicReplace(stagingPath, destinationPath, { durable })).rejects.toMatchObject({ code: 'EPERM' });

            await expect(readFile(destinationPath, 'utf8')).resolves.toBe('old bytes');
            expect((await stat(destinationPath)).mode & 0o777).toBe(0o600);
            await expect(readFile(stagingPath, 'utf8')).resolves.toBe('new bytes');
        },
    );

    // POSIX read permission is enforced on macOS/Linux for nonroot users.
    // Windows uses r+ for fsync and does not apply POSIX destination modes.
    it.skipIf(process.platform === 'win32' || process.getuid?.() === 0).each([
        {
            mode: 0o000,
            linked: false,
        },
        {
            mode: 0o200,
            linked: true,
        },
    ])('durably replaces an unreadable destination (%j)', async ({ mode, linked }) => {
        root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-unreadable-'));
        const destinationPath = join(root, 'destination.pdf');
        const stagingPath = join(root, 'staging.pdf');
        const sourcePath = join(root, 'source.pdf');
        await writeFile(destinationPath, 'old bytes');
        await chmod(destinationPath, mode);
        await writeFile(sourcePath, 'new bytes');
        await chmod(sourcePath, 0o644);
        if (linked) {
            await link(sourcePath, stagingPath);
        } else {
            await writeFile(stagingPath, 'new bytes', { mode: 0o644 });
        }

        await atomicReplace(stagingPath, destinationPath);

        expect((await stat(destinationPath)).mode & 0o777).toBe(mode);
        await chmod(destinationPath, 0o600);
        await expect(readFile(destinationPath, 'utf8')).resolves.toBe('new bytes');
        expect((await stat(sourcePath)).mode & 0o777).toBe(0o644);
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe('new bytes');
        await expect(stat(stagingPath)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it.skipIf(process.platform === 'win32').each(['copy', 'rename'])('removes the detached copy after failed %s', async (failure) => {
        root = await mkdtemp(join(tmpdir(), 'evb-atomic-replace-detach-failure-'));
        const sourcePath = join(root, 'source.pdf');
        const stagingPath = join(root, 'staging.pdf');
        const destinationPath = join(root, 'destination.pdf');
        await writeFile(sourcePath, 'private new document');
        await chmod(sourcePath, 0o644);
        await link(sourcePath, stagingPath);
        await writeFile(destinationPath, 'old bytes');
        await chmod(destinationPath, 0o600);
        const fs = await import('fs/promises');
        const refused = Object.assign(new Error('detach refused'), { code: 'EPERM' });
        if (failure === 'copy') {
            vi.mocked(fs.copyFile).mockImplementationOnce(async (_source, destination) => {
                await writeFile(destination, 'partial private document');
                throw refused;
            });
        } else {
            vi.mocked(fs.rename).mockRejectedValueOnce(refused);
        }

        await expect(atomicReplace(stagingPath, destinationPath)).rejects.toBe(refused);

        await expect(readFile(destinationPath, 'utf8')).resolves.toBe('old bytes');
        expect((await stat(destinationPath)).mode & 0o777).toBe(0o600);
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe('private new document');
        expect((await stat(sourcePath)).mode & 0o777).toBe(0o644);
        await expect(readFile(stagingPath, 'utf8')).resolves.toBe('private new document');
        expect((await readdir(root)).sort()).toEqual(['destination.pdf', 'source.pdf', 'staging.pdf']);
    });
});

describe('desktop document publication', () => {
    const launcher = '/tools/evb-process-supervisor';
    const recordStage = async () => undefined;
    let root: string;
    let destination: string;
    let revision: IStoreFile;
    let publication: ReturnType<typeof createDesktopPublication>;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-publication-'));
        destination = join(root, 'report.pdf');
        const revisionPath = join(root, 'revision.pdf');
        await Promise.all([writeFile(destination, 'original'), writeFile(revisionPath, 'new text')]);
        const port = createNodeStorePort(root);
        revision = await port.open('revision.pdf');
        publication = createDesktopPublication((path) => join(root, path));
        vi.mocked(resolveNativeProcessSupervisorPath).mockReturnValue(null);
    });

    afterEach(async () => {
        vi.mocked(resolveNativeProcessSupervisorPath).mockReset();
        execExchange.mockReset();
        vi.restoreAllMocks();
        await revision.close();
        await rm(root, { recursive: true, force: true });
    });

    const source = (length = 8) => ({ path: 'revision.pdf', length, file: revision });

    it.skipIf(process.platform === 'win32').each(['error after exchange', 'success without exchange'] as const)(
        'publishes according to the exchange on disk when the helper reports %s',
        async (outcome) => {
            vi.mocked(resolveNativeProcessSupervisorPath).mockReturnValue(launcher);
            const expected = await publication.witness(destination);
            let stagedPath = '';
            execExchange.mockImplementationOnce(async (_command, [_exchange, staged, target]) => {
                if (outcome === 'error after exchange') {
                    // Model the resulting filesystem state without executing the native helper.
                    const old = join(root, 'exchanging');
                    await rename(target!, old);
                    await rename(staged!, target!);
                    await rename(old, staged!);
                    throw new Error('exchange response lost');
                }
                return { stdout: 'exchanged' };
            });

            const result = await publication.publish(destination, source(), expected, recordStage, async (temp) => {
                stagedPath = temp;
            });

            expect(result).toEqual({ status: 'published', witness: await publication.witness(destination) });
            expect(execExchange).toHaveBeenCalledExactlyOnceWith(
                launcher,
                ['--exchange-paths', stagedPath, destination],
                expect.objectContaining({ maxBuffer: 4096, timeout: 30_000 }),
            );
            await expect(readFile(destination, 'utf8')).resolves.toBe('new text');
            expect((await readdir(root)).sort()).toEqual(['report.pdf', 'revision.pdf']);
        },
    );

    it('publishes only the committed bytes of a revision and stages its witness before replacing the destination', async () => {
        let staged: string | undefined;
        const result = await publication.publish(destination, source(3), null, async (witness) => {
            await expect(readFile(destination, 'utf8')).resolves.toBe('original');
            staged = witness;
        });

        expect(result).toEqual({ status: 'published', witness: staged });
        await expect(readFile(destination, 'utf8')).resolves.toBe('new');
        await expect(readFile(join(root, 'revision.pdf'), 'utf8')).resolves.toBe('new text');
        expect((await readdir(root)).sort()).toEqual(['report.pdf', 'revision.pdf']);
    });

    it('returns a conflict and removes its staged copy if the destination changes after staging', async () => {
        const expected = await publication.witness(destination);
        const result = await publication.publish(destination, source(), expected, async () => {
            await writeFile(destination, 'outside edit');
        });

        expect(result).toEqual({ status: 'conflict' });
        await expect(readFile(destination, 'utf8')).resolves.toBe('outside edit');
        expect((await readdir(root)).sort()).toEqual(['report.pdf', 'revision.pdf']);
    });

    it('propagates a fallback install error and restores the displaced bytes on settlement', async () => {
        const expected = await publication.witness(destination);
        const denied = Object.assign(new Error('install denied'), { code: 'EACCES' });
        let blockInstallLink = true;
        const actualFs = await vi.importActual<typeof import('node:fs/promises')>('node:fs/promises');
        vi.mocked(link).mockImplementation(async (src, dst) => {
            if (blockInstallLink && String(dst) === destination) {
                throw denied;
            }
            return actualFs.link(src, dst);
        });
        let temp: string | undefined;
        let witness: string | undefined;
        const publish = publication.publish(
            destination,
            source(),
            expected,
            async (staged) => {
                witness = staged;
            },
            async (reserved) => {
                temp = reserved;
                await expect(stat(reserved)).rejects.toMatchObject({ code: 'ENOENT' });
            },
        );

        await expect(publish).rejects.toBe(denied);
        blockInstallLink = false;
        expect((await readdir(root)).sort()).toEqual(['.report.pdf.evb-replaced', 'revision.pdf']);
        await expect(publication.settle!({ destination, witness, temp }, expected)).resolves.toBe(expected);
        await expect(readFile(destination, 'utf8')).resolves.toBe('original');
        expect((await readdir(root)).sort()).toEqual(['report.pdf', 'revision.pdf']);
    });

    it('keeps a foreign recreation intact when settleDisplacedOriginal races with a recreated destination', async () => {
        const expected = await publication.witness(destination);
        const displaced = join(root, '.report.pdf.evb-replaced');
        await rename(destination, displaced);
        const fsPromises = await import('fs/promises');
        vi.mocked(fsPromises.link).mockImplementationOnce(async (_src, dst) => {
            // Another process recreates `destination` right after `statOrNull(destination)` saw it missing.
            await writeFile(String(dst), 'foreign-recreation');
            throw Object.assign(new Error('file exists'), { code: 'EEXIST' });
        });

        await publication.settle!({ destination, witness: undefined, temp: undefined }, expected);

        expect(await readFile(destination, 'utf8')).toBe('foreign-recreation');
        expect(await readFile(join(root, 'report (original).pdf'), 'utf8')).toBe('original');
    });

    it('retries transient Windows lock errors while settling a displaced original', async () => {
        const sleeps: number[] = [];
        const winPub = createDesktopPublication((path) => join(root, path), {
            windowsRetry: {
                platform: 'win32',
                sleep: async (ms) => {
                    sleeps.push(ms);
                },
            },
        });
        const expected = await winPub.witness(destination);
        const displaced = join(root, '.report.pdf.evb-replaced');
        await rename(destination, displaced);
        const fsPromises = await import('fs/promises');
        vi.mocked(fsPromises.link)
            .mockRejectedValueOnce(Object.assign(new Error('transient lock'), { code: 'EBUSY' }))
            .mockRejectedValueOnce(Object.assign(new Error('transient lock'), { code: 'EACCES' }));

        await expect(winPub.settle!({ destination, witness: undefined, temp: undefined }, expected)).resolves.toBe(expected);

        expect(sleeps).toEqual([10, 25]);
        expect(await readFile(destination, 'utf8')).toBe('original');
        expect((await readdir(root)).sort()).toEqual(['report.pdf', 'revision.pdf']);
    });
});
