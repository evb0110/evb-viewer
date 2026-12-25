import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { shareWorktreeFiles } from '@scripts/share-worktree-files.mjs';

const MODEL = 'resources/tesseract/tessdata/eng.traineddata';
const SMALL = 'resources/tesseract/tessdata/notes.txt';
const ELECTRON = 'node_modules/electron/dist/electron';
const megabytes = (fill: string) => fill.repeat(2 * 1024 * 1024);

let host: string;

function write(filePath: string, content: string, mode = 0o644) {
    mkdirSync(path.dirname(filePath), { recursive: true });
    writeFileSync(filePath, content);
    chmodSync(filePath, mode);
}

function createWorktree(name: string, model = megabytes('m')) {
    const root = path.join(host, name);
    write(path.join(root, MODEL), model);
    write(path.join(root, SMALL), 'small');
    write(path.join(root, ELECTRON), megabytes('e'), 0o755);
    return root;
}

const inode = (root: string, file: string) => statSync(path.join(root, file)).ino;
const share = (root: string, platform: NodeJS.Platform = 'linux') =>
    shareWorktreeFiles({ cacheDirectory: path.join(host, 'cache'), platform, root });
const poolFiles = () => readdirSync(path.join(host, 'cache/shared-files'));

// Windows never runs this step and has no POSIX modes to keep.
describe.skipIf(process.platform === 'win32')('shareWorktreeFiles', () => {
    beforeEach(() => {
        host = mkdtempSync(path.join(os.tmpdir(), 'evb-share-'));
    });
    afterEach(() => {
        rmSync(host, { recursive: true, force: true });
    });

    it('stores large identical files once and leaves small ones alone', async () => {
        const first = createWorktree('first');
        const second = createWorktree('second');
        expect(await share(first)).toBe(0);
        expect(await share(second)).toBe(4 * 1024 * 1024);

        expect(inode(second, MODEL)).toBe(inode(first, MODEL));
        expect(inode(second, ELECTRON)).toBe(inode(first, ELECTRON));
        expect(statSync(path.join(second, ELECTRON)).mode & 0o777).toBe(0o755);
        expect(inode(second, SMALL)).not.toBe(inode(first, SMALL));
        expect(readdirSync(path.join(second, path.dirname(MODEL))).sort()).toEqual(['eng.traineddata', 'notes.txt']);
        expect(await share(second)).toBe(0);
    });

    it('keeps different versions apart and drops entries no worktree uses', async () => {
        const first = createWorktree('first');
        const second = createWorktree('second', megabytes('n'));
        await share(first);
        await share(second);
        expect(readFileSync(path.join(first, MODEL), 'utf8')).toBe(megabytes('m'));
        expect(readFileSync(path.join(second, MODEL), 'utf8')).toBe(megabytes('n'));
        expect(poolFiles()).toHaveLength(3);

        rmSync(first, { recursive: true });
        await share(second);
        expect(poolFiles()).toHaveLength(2);
    });

    it('does not spread a shared file that was edited in place', async () => {
        const first = createWorktree('first');
        await share(first);
        writeFileSync(path.join(first, MODEL), megabytes('x'));

        const second = createWorktree('second');
        await share(second);
        expect(readFileSync(path.join(second, MODEL), 'utf8')).toBe(megabytes('m'));
        expect(inode(second, MODEL)).not.toBe(inode(first, MODEL));
    });

    it('keeps the worktree copy when the pool is unusable', async () => {
        const root = createWorktree('first');
        write(path.join(host, 'cache/shared-files'), 'not a directory');
        await expect(share(root)).rejects.toThrow();
        expect(readFileSync(path.join(root, MODEL), 'utf8')).toBe(megabytes('m'));
    });

    it('does nothing outside Linux', async () => {
        const root = createWorktree('first');
        expect(await share(root, 'darwin')).toBe(0);
        expect(existsSync(path.join(host, 'cache'))).toBe(false);
    });
});
