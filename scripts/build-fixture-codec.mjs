#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
    pruneLocalCacheDirectory,
    readLocalCacheFile,
    resolveLocalArtifactCacheDir,
    touchLocalCacheFile,
    writeLocalCacheFileAtomic,
} from './lib/local-artifact-cache.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const FIXTURE_CODEC_BINARY = process.platform === 'win32' ? 'fixture-codec.exe' : 'fixture-codec';
const FIXTURE_CODEC_INPUTS = [
    'native/evb-raster-io',
    'native/scan-primitives',
    'native/Cargo.toml',
    'native/Cargo.lock',
    'native/rust-toolchain.toml',
    'rust-toolchain.toml',
];

/** @param {string[]} sourcePaths @returns {string[]} */
function collectInputFiles(sourcePaths) {
    /** @type {string[]} */
    const files = [];
    /** @param {string} currentPath */
    const visit = (currentPath) => {
        if (!existsSync(currentPath)) {
            return;
        }
        const stats = statSync(currentPath);
        if (stats.isFile()) {
            files.push(currentPath);
            return;
        }
        if (!stats.isDirectory()) {
            return;
        }
        for (const entry of readdirSync(currentPath, { withFileTypes: true })) {
            if (entry.name === 'target' || entry.name === 'node_modules' || entry.name === '.git') {
                continue;
            }
            visit(path.join(currentPath, entry.name));
        }
    };
    for (const sourcePath of sourcePaths) {
        visit(sourcePath);
    }
    return files;
}

/** @param {string} root @param {NodeJS.ProcessEnv} [env] */
export function resolveFixtureCodecBinaryPath(root = projectRoot, env = process.env) {
    const envTargetDir = env.CARGO_TARGET_DIR?.trim();
    if (envTargetDir) {
        return path.resolve(root, envTargetDir, 'test-fast', 'examples', FIXTURE_CODEC_BINARY);
    }
    return path.join(root, 'native', 'target', 'test-fast', 'examples', FIXTURE_CODEC_BINARY);
}

/** @param {string} root @param {{platform?: string, arch?: string}} [options] */
export async function computeFixtureCodecCacheKey(root = projectRoot, { platform = process.platform, arch = process.arch } = {}) {
    const hash = createHash('sha256');
    hash.update(`fixture-codec-v1:${platform}:${arch}\0`);
    const existingInputs = FIXTURE_CODEC_INPUTS.map((relativePath) => path.join(root, relativePath)).filter((fullPath) =>
        existsSync(fullPath),
    );
    const files = collectInputFiles(existingInputs);
    const normalized = files
        .map((filePath) => ({
            filePath,
            label: path.relative(root, filePath).split(path.sep).join('/'),
        }))
        .sort((left, right) => left.label.localeCompare(right.label, 'en'));
    for (const { filePath, label } of normalized) {
        hash.update(`${label}\0`).update(readFileSync(filePath)).update('\0');
    }
    return hash.digest('hex');
}

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} binaryPath @param {string} expectedKey */
function hasCurrentWorktreeBinary(binaryPath, expectedKey) {
    if (!existsSync(binaryPath)) {
        return false;
    }
    const receiptPath = `${binaryPath}.cache-key`;
    const recorded = readLocalCacheFile(receiptPath);
    return recorded !== null && recorded.toString('utf8').trim() === expectedKey;
}

/** @param {string} binaryPath @param {string} cacheKey */
function writeWorktreeReceipt(binaryPath, cacheKey) {
    writeLocalCacheFileAtomic(`${binaryPath}.cache-key`, `${cacheKey}\n`);
}

/**
 * Restores a cached `fixture-codec` binary from the user-level cross-worktree
 * cache after verifying its SHA-256 digest.
 * @param {{binaryPath: string, cacheDir: string, cacheKey: string, platformArch: string}} options
 */
export function restoreCachedFixtureCodec({ binaryPath, cacheDir, cacheKey, platformArch }) {
    const codecCacheDir = path.join(cacheDir, 'fixture-codec', platformArch);
    const binPath = path.join(codecCacheDir, `${cacheKey}.bin`);
    const shaPath = path.join(codecCacheDir, `${cacheKey}.sha256`);
    const bytes = readLocalCacheFile(binPath);
    const expectedShaRaw = readLocalCacheFile(shaPath);
    if (!bytes || !expectedShaRaw) {
        return false;
    }
    const expectedSha = expectedShaRaw.toString('utf8').trim();
    if (!expectedSha || sha256Hex(bytes) !== expectedSha) {
        rmSync(binPath, { force: true });
        rmSync(shaPath, { force: true });
        return false;
    }
    mkdirSync(path.dirname(binaryPath), { recursive: true });
    if (!writeLocalCacheFileAtomic(binaryPath, bytes)) {
        return false;
    }
    if (process.platform !== 'win32') {
        chmodSync(binaryPath, 0o755);
    }
    touchLocalCacheFile(binPath);
    writeWorktreeReceipt(binaryPath, cacheKey);
    return true;
}

/**
 * Stores a built `fixture-codec` binary in the user-level cross-worktree cache.
 * @param {{binaryPath: string, cacheDir: string, cacheKey: string, platformArch: string}} options
 */
export function storeCachedFixtureCodec({ binaryPath, cacheDir, cacheKey, platformArch }) {
    const bytes = readLocalCacheFile(binaryPath);
    if (!bytes) {
        return;
    }
    const codecCacheDir = path.join(cacheDir, 'fixture-codec', platformArch);
    const binPath = path.join(codecCacheDir, `${cacheKey}.bin`);
    const shaPath = path.join(codecCacheDir, `${cacheKey}.sha256`);
    const digest = sha256Hex(bytes);
    if (writeLocalCacheFileAtomic(shaPath, `${digest}\n`) && writeLocalCacheFileAtomic(binPath, bytes)) {
        pruneLocalCacheDirectory(codecCacheDir, {
            keepCount: 32,
            relatedExtensions: ['.sha256'],
            suffix: '.bin',
        });
    }
}

/**
 * Ensures `fixture-codec` is staged at `native/target/test-fast/examples/`,
 * reusing a worktree receipt or the cross-worktree local cache before invoking Cargo.
 * @param {{root?: string, env?: NodeJS.ProcessEnv, runCommand?: typeof spawnSync}} [options]
 */
export async function buildFixtureCodec({ root = projectRoot, env = process.env, runCommand = spawnSync } = {}) {
    const binaryPath = resolveFixtureCodecBinaryPath(root, env);
    const platformArch = `${process.platform}-${process.arch}`;
    const cacheKey = await computeFixtureCodecCacheKey(root);
    if (hasCurrentWorktreeBinary(binaryPath, cacheKey)) {
        return { status: 'reused-worktree', binaryPath, cacheKey };
    }
    const cacheDir = resolveLocalArtifactCacheDir(env);
    if (cacheDir && restoreCachedFixtureCodec({ binaryPath, cacheDir, cacheKey, platformArch })) {
        console.log(`Restored cached fixture-codec (${cacheKey.slice(0, 12)}).`);
        return { status: 'restored-cache', binaryPath, cacheKey };
    }

    const args = [
        'build',
        '--locked',
        '--profile',
        'test-fast',
        '--manifest-path',
        'native/Cargo.toml',
        '-p',
        'evb-raster-io',
        '--example',
        'fixture-codec',
    ];
    const result = runCommand('cargo', args, {
        cwd: root,
        env,
        stdio: 'inherit',
    });
    if (result.error) {
        throw result.error;
    }
    if ((result.status ?? 1) !== 0) {
        process.exitCode = result.status ?? 1;
        return { status: 'failed', binaryPath, cacheKey, exitCode: result.status ?? 1 };
    }
    const defaultBuiltPath = path.join(root, 'native', 'target', 'test-fast', 'examples', FIXTURE_CODEC_BINARY);
    if (!existsSync(binaryPath) && existsSync(defaultBuiltPath)) {
        mkdirSync(path.dirname(binaryPath), { recursive: true });
        copyFileSync(defaultBuiltPath, binaryPath);
    }
    if (existsSync(binaryPath)) {
        writeWorktreeReceipt(binaryPath, cacheKey);
        if (cacheDir) {
            storeCachedFixtureCodec({ binaryPath, cacheDir, cacheKey, platformArch });
        }
    }
    return { status: 'built', binaryPath, cacheKey };
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    await buildFixtureCodec();
}
