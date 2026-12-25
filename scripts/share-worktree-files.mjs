import { createHash, randomUUID } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { link, mkdir, readdir, rename, rm, stat, unlink } from 'node:fs/promises';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import { resolveLocalArtifactCacheDir } from './lib/local-artifact-cache.mjs';

const projectRoot = path.resolve(import.meta.dirname, '..');

/** Unpacked by install steps, so pnpm cannot share them. Both are replaced on reinstall, never edited in place. */
const SHARED_DIRECTORIES = ['node_modules/electron/dist', 'resources/tesseract/tessdata'];
const MINIMUM_SHARED_BYTES = 1024 * 1024;

/** @param {string} filePath */
async function hashFile(filePath) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(filePath, { highWaterMark: 1024 * 1024 })) {
        hash.update(chunk);
    }
    return hash.digest('hex');
}

/** @param {string} filePath */
async function statOrNull(filePath) {
    try {
        return await stat(filePath);
    } catch {
        return null;
    }
}

/**
 * Hardlinks one file to its content-addressed pool entry.
 * @param {string} filePath
 * @param {string} poolDirectory
 * @returns {Promise<number>} bytes no longer stored twice
 */
async function shareFile(filePath, poolDirectory) {
    const file = await stat(filePath);
    const digest = await hashFile(filePath);
    const pooledPath = path.join(poolDirectory, `${digest}-${(file.mode & 0o777).toString(8)}`);
    const pooled = await statOrNull(pooledPath);
    if (pooled?.ino === file.ino) {
        return 0;
    }
    // An entry edited in place no longer matches its name and must not spread.
    if (!pooled || (await hashFile(pooledPath)) !== digest) {
        await rm(pooledPath, { force: true });
        await link(filePath, pooledPath);
        return 0;
    }
    const stagedPath = `${filePath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        await link(pooledPath, stagedPath);
        await rename(stagedPath, filePath);
    } finally {
        await rm(stagedPath, { force: true });
    }
    return file.size;
}

/** @param {string} poolDirectory */
async function pruneUnusedPoolFiles(poolDirectory) {
    for (const name of await readdir(poolDirectory)) {
        const pooledPath = path.join(poolDirectory, name);
        if ((await statOrNull(pooledPath))?.nlink === 1) {
            await unlink(pooledPath).catch(() => undefined);
        }
    }
}

/**
 * Shares large identical install outputs between the worktrees of one host. macOS clones such files
 * already; ext4 cannot, so Linux uses hardlinks. Any failure leaves the worktree's own copy in place.
 * @param {{cacheDirectory?: string | null, platform?: NodeJS.Platform, root?: string}} [options]
 */
export async function shareWorktreeFiles({
    cacheDirectory = resolveLocalArtifactCacheDir(),
    platform = process.platform,
    root = projectRoot,
} = {}) {
    let savedBytes = 0;
    if (platform !== 'linux' || !cacheDirectory) {
        return savedBytes;
    }
    const poolDirectory = path.join(cacheDirectory, 'shared-files');
    await mkdir(poolDirectory, { recursive: true });
    for (const directory of SHARED_DIRECTORIES) {
        const absoluteDirectory = path.join(root, directory);
        const entries = await readdir(absoluteDirectory, { withFileTypes: true }).catch(() => []);
        for (const entry of entries) {
            const filePath = path.join(absoluteDirectory, entry.name);
            try {
                if (entry.isFile() && (await stat(filePath)).size >= MINIMUM_SHARED_BYTES) {
                    savedBytes += await shareFile(filePath, poolDirectory);
                }
            } catch (error) {
                console.warn(`Kept an unshared copy of ${path.join(directory, entry.name)}: ${getCliErrorMessage(error)}`);
            }
        }
    }
    await pruneUnusedPoolFiles(poolDirectory);
    return savedBytes;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    try {
        const savedBytes = await shareWorktreeFiles();
        if (savedBytes > 0) {
            console.log(`Shared ${Math.round(savedBytes / 1024 / 1024)} MiB of install files with other worktrees.`);
        }
    } catch (error) {
        console.warn(`Install files stay unshared: ${getCliErrorMessage(error)}`);
    }
}
