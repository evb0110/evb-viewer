import { access, mkdir, mkdtemp, readdir, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { copyNewFile } from '@document-store/nodeStorePort';
import { copyFileAtomic } from '@electron/file-access/documentFileWriteAtomic';

describe('publication of a saved PDF', () => {
    let root = '';
    let source = '';

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-native-pdf-publication-'));
        source = join(root, 'source.pdf');
        await writeFile(source, '%PDF-1.7 saved');
    });

    afterEach(() => rm(root, { recursive: true, force: true }));

    it('publishes atomically and keeps the last good file when a later source is missing', async () => {
        const published = join(root, 'published.pdf');
        await copyFileAtomic(source, published);
        await expect(copyFileAtomic(join(root, 'missing.pdf'), published, { durable: true })).rejects.toBeTruthy();
        await expect(access(join(root, 'missing.pdf'))).rejects.toMatchObject({ code: 'ENOENT' });
        expect(await readFile(published, 'utf8')).toBe('%PDF-1.7 saved');

        // An existing staging file belongs to someone else and must survive.
        const temporaryPath = join(root, 'preexisting.tmp');
        await writeFile(temporaryPath, 'do-not-clobber');
        await expect(copyFileAtomic(source, published, { temporaryPath })).rejects.toMatchObject({ code: 'EEXIST' });
        expect(await readFile(temporaryPath, 'utf8')).toBe('do-not-clobber');
        expect(await readFile(published, 'utf8')).toBe('%PDF-1.7 saved');
    });

    it('refuses a directory, or a link to one, in place of the new file', async () => {
        const directory = join(root, 'directory');
        await mkdir(directory);
        await expect(copyNewFile(source, directory)).rejects.toMatchObject({
            code: process.platform === 'win32' ? expect.stringMatching(/^(?:EEXIST|EPERM)$/u) : 'EEXIST',
        });
        if (process.platform !== 'win32') {
            const link = join(root, 'link');
            await symlink(directory, link);
            await expect(copyNewFile(source, link)).rejects.toMatchObject({ code: 'EEXIST' });
        }
        expect(await readdir(directory)).toEqual([]);
    });
});
