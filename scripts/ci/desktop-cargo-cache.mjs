#!/usr/bin/env node
/**
 * Fast, deterministic Cargo dependency cache manager for EVB Viewer Next (`desktop/`).
 *
 * Replaces `Swatinem/rust-cache` on desktop CI lanes with:
 * - Cache keys bound ONLY to the active `desktop/` toolchain (`rustc -Vv`),
 *   lockfiles, build env vars, and path-dependency inputs (unrelated runner
 *   toolchains like `1.100.1` never bust the cache).
 * - Preserved path-dep & workspace-helper crates (`gpui_platform_*`,
 *   `gpui_platform`, `evb-updater`, `evb-pointer`) paired with a content-SHA256
 *   mtime manifest (`desktop/target/.evb-cache-mtimes.json`) so unchanged files
 *   restore their exact cached mtimes while any modified byte keeps `mtime = NOW`
 *   and forces recompilation.
 * - Omitted `$CARGO_HOME/registry/src` (45k+ unpacked files; Cargo unpacks
 *   `.crate` archives natively on demand from `registry/cache`).
 * - On Windows, 2-file `.tar` packing/unpacking via native Win32
 *   `C:\Windows\System32\tar.exe` (bsdtar) instead of MSYS2 `tar.exe`, cutting
 *   Windows cache restore from ~80s to ~15s.
 *
 * Zero `node_modules` imports so sparse-checkout desktop CI jobs run it directly.
 */
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export const DESKTOP_CACHE_PREFIX = 'desktop-cargo-v2';
export const DESKTOP_REGISTRY_CACHE_PREFIX = 'desktop-cargo-registry-v1';
export const CACHE_MTIMES_FILENAME = '.evb-cache-mtimes.json';

// Uncompressed target-only payload caps per desktop cache family, calibrated
// from live main runs after splitting `$CARGO_HOME/registry/{cache,index}`
// (~160 MiB) into its own shared per-OS cache (`desktop-cargo-registry-v1`).
// 2.8-3.3x zstd compression puts target caches around 230-670 MiB compressed:
//   desktop-clippy:      live ~980 MiB  -> ~250 MiB compressed
//   desktop-check:       live ~985 MiB  -> ~235 MiB compressed
//   desktop-win-release: live ~1,770 MiB -> ~445 MiB compressed
//   desktop-test:        live ~2,530 MiB -> ~615 MiB compressed
//   desktop-debug:       live ~2,515-2,705 MiB -> ~615-675 MiB compressed
export const MAX_DESKTOP_CACHE_UNCOMPRESSED_BYTES = Object.freeze({
    'desktop-clippy': 1_450 * 1024 * 1024,
    'desktop-check': 1_450 * 1024 * 1024,
    'desktop-win-release': 2_400 * 1024 * 1024,
    'desktop-test': 3_100 * 1024 * 1024,
    'desktop-debug': 3_350 * 1024 * 1024,
    'desktop-registry': 400 * 1024 * 1024,
});
export const DEFAULT_MAX_DESKTOP_CACHE_UNCOMPRESSED_BYTES = 3_350 * 1024 * 1024;

const KEPT_WORKSPACE_BUILD_CRATES = new Set([
    'evb-updater',
    'evb-pointer',
    'gpui_platform_linux',
    'gpui_platform_macos',
    'gpui_platform_windows',
    'gpui_renderer_d3d11',
]);

const LOCK_INPUT_FILES = Object.freeze([
    'desktop/Cargo.lock',
    'desktop/Cargo.toml',
    'desktop/updater/Cargo.toml',
    'desktop/vendor/evb_pointer/Cargo.toml',
    'desktop/.cargo/config.toml',
    'desktop/rust-toolchain.toml',
]);

export const PATH_DEP_INPUT_ROOTS = Object.freeze([
    'desktop/vendor',
    'desktop/updater',
    // `desktop/updater` includes it.
    'build/shipped-names.nsh',
    'desktop/Cargo.toml',
    'desktop/Cargo.lock',
    'desktop/.cargo/config.toml',
]);

const SKIPPED_WALK_DIRS = new Set(['.git', 'node_modules', 'target']);

const CACHE_ENV_PREFIXES = Object.freeze(['CARGO_PROFILE_', 'CARGO_TARGET_', 'EVB_DESKTOP_RELEASE_']);
const CACHE_ENV_EXACT = new Set(['RUSTFLAGS', 'CARGO_INCREMENTAL', 'CARGO_ENCODED_RUSTFLAGS']);

/** @param {string} value */
function sha256Hex(value) {
    return createHash('sha256').update(value).digest('hex');
}

/** @param {string} filePath */
function hashFileSha256(filePath) {
    return createHash('sha256').update(readFileSync(filePath)).digest('hex');
}

/** @param {string} filePath */
function normalizeRelPath(filePath) {
    return filePath.replaceAll('\\', '/');
}

/**
 * Recursively collects regular files under `roots` relative to `repoRoot`,
 * sorted deterministically by POSIX path.
 * @param {string} repoRoot
 * @param {readonly string[]} roots
 * @returns {string[]}
 */
export function collectTrackedInputFiles(repoRoot, roots = PATH_DEP_INPUT_ROOTS) {
    /** @type {string[]} */
    const collected = [];
    /** @param {string} absPath @param {string} relPath */
    const walk = (absPath, relPath) => {
        const stat = statSync(absPath, { throwIfNoEntry: false });
        if (!stat) {
            return;
        }
        if (stat.isFile()) {
            collected.push(normalizeRelPath(relPath));
            return;
        }
        if (!stat.isDirectory()) {
            return;
        }
        for (const entry of readdirSync(absPath, { withFileTypes: true })) {
            if (entry.isDirectory() && SKIPPED_WALK_DIRS.has(entry.name)) {
                continue;
            }
            walk(path.join(absPath, entry.name), `${relPath}/${entry.name}`);
        }
    };
    for (const root of roots) {
        walk(path.join(repoRoot, root), root);
    }
    return [...new Set(collected)].sort();
}

/**
 * Resolves the active `rustc -Vv` inside `desktopDir` (honoring `desktop/rust-toolchain.toml`).
 * @param {string} desktopDir
 * @returns {string}
 */
export function readDesktopRustcVersion(desktopDir) {
    return execFileSync('rustc', ['-Vv'], {
        cwd: desktopDir,
        encoding: 'utf8',
    }).trim();
}

/**
 * Computes a deterministic fingerprint of build-affecting Cargo env vars.
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {string}
 */
export function computeCargoEnvFingerprint(env = process.env) {
    const entries = Object.entries(env)
        .filter(([key, value]) => {
            if (value === undefined || value === '') {
                return false;
            }
            // A runner starts what is built and does not change it.
            return !key.endsWith('_RUNNER') && (CACHE_ENV_EXACT.has(key) || CACHE_ENV_PREFIXES.some((prefix) => key.startsWith(prefix)));
        })
        .sort(([left], [right]) => left.localeCompare(right));
    return sha256Hex(JSON.stringify(entries));
}

/**
 * Computes the two-tier cache key (`key` including path-dep inputs, `restoreKey`
 * covering toolchain + env + Cargo.lock so external deps hit even when a path dep edits).
 * @param {{
 *   repoRoot?: string,
 *   desktopDir?: string,
 *   cacheName: string,
 *   target: string,
 *   platform?: string,
 *   arch?: string,
 *   rustcVersion?: string,
 *   env?: NodeJS.ProcessEnv,
 * }} options
 * @returns {{key: string, restoreKey: string, registryKey: string, registryRestoreKey: string, lockHash: string, envHash: string, vendorHash: string}}
 */
export function computeDesktopCargoCacheKeys({
    repoRoot = process.cwd(),
    desktopDir = path.join(repoRoot, 'desktop'),
    cacheName,
    target,
    platform = process.env.RUNNER_OS || process.platform,
    arch = process.env.RUNNER_ARCH || process.arch,
    rustcVersion,
    env = process.env,
}) {
    if (!cacheName || !target) {
        throw new Error('Both --cache-name and --target are required');
    }
    const activeRustc = rustcVersion ?? readDesktopRustcVersion(desktopDir);
    const envFingerprint = computeCargoEnvFingerprint(env);
    const toolEnvHash = sha256Hex(`${activeRustc}\n${envFingerprint}`).slice(0, 8);

    const lockHasher = createHash('sha256');
    for (const rel of LOCK_INPUT_FILES) {
        const abs = path.join(repoRoot, rel);
        lockHasher.update(rel);
        lockHasher.update('\0');
        if (existsSync(abs)) {
            lockHasher.update(readFileSync(abs));
        } else {
            lockHasher.update('<missing>');
        }
        lockHasher.update('\0');
    }
    const lockHash = lockHasher.digest('hex').slice(0, 8);

    const vendorHasher = createHash('sha256');
    for (const rel of collectTrackedInputFiles(repoRoot)) {
        vendorHasher.update(rel);
        vendorHasher.update('\0');
        vendorHasher.update(readFileSync(path.join(repoRoot, rel)));
        vendorHasher.update('\0');
    }
    const vendorHash = vendorHasher.digest('hex').slice(0, 8);

    const restoreKey = `${DESKTOP_CACHE_PREFIX}-${cacheName}-${target}-${platform}-${arch}-${toolEnvHash}-${lockHash}`;
    const key = `${restoreKey}-${vendorHash}`;
    const registryRestoreKey = DESKTOP_REGISTRY_CACHE_PREFIX;
    const registryKey = `${registryRestoreKey}-${lockHash}`;
    return {
        key,
        restoreKey,
        registryKey,
        registryRestoreKey,
        lockHash,
        envHash: toolEnvHash,
        vendorHash,
    };
}

/**
 * Writes `desktop/target/.evb-cache-mtimes.json` recording `{ sha256, mtimeMs }`
 * for every tracked path-dep & build-script input.
 * @param {{repoRoot?: string, targetDir?: string, roots?: readonly string[]}} [options]
 * @returns {{manifestPath: string, fileCount: number}}
 */
export function writeCacheMtimesManifest({
    repoRoot = process.cwd(),
    targetDir = path.join(repoRoot, 'desktop', 'target'),
    roots = PATH_DEP_INPUT_ROOTS,
} = {}) {
    mkdirSync(targetDir, { recursive: true });
    /** @type {Record<string, {sha256: string, mtimeMs: number}>} */
    const files = {};
    for (const rel of collectTrackedInputFiles(repoRoot, roots)) {
        const abs = path.join(repoRoot, rel);
        const stat = statSync(abs, { throwIfNoEntry: false });
        if (!stat?.isFile()) {
            continue;
        }
        files[rel] = {
            sha256: hashFileSha256(abs),
            mtimeMs: stat.mtimeMs,
        };
    }
    const manifestPath = path.join(targetDir, CACHE_MTIMES_FILENAME);
    writeFileSync(manifestPath, `${JSON.stringify({ schemaVersion: 1, files }, null, 2)}\n`, 'utf8');
    return { manifestPath, fileCount: Object.keys(files).length };
}

/**
 * Restores cached file mtimes ONLY for files whose current SHA-256 matches
 * the manifest byte-for-byte. Modified files keep their checkout `mtime` (`NOW`)
 * so Cargo always recompiles them.
 * @param {{repoRoot?: string, targetDir?: string}} [options]
 * @returns {{restored: number, changed: number, missing: number, total: number}}
 */
export function restoreCacheMtimes({ repoRoot = process.cwd(), targetDir = path.join(repoRoot, 'desktop', 'target') } = {}) {
    const manifestPath = path.join(targetDir, CACHE_MTIMES_FILENAME);
    if (!existsSync(manifestPath)) {
        return { restored: 0, changed: 0, missing: 0, total: 0 };
    }
    /** @type {{schemaVersion?: number, files?: Record<string, {sha256?: string, mtimeMs?: number}>}} */
    let parsed;
    try {
        parsed = JSON.parse(readFileSync(manifestPath, 'utf8'));
    } catch {
        return { restored: 0, changed: 0, missing: 0, total: 0 };
    }
    if (parsed?.schemaVersion !== 1 || !parsed.files || typeof parsed.files !== 'object') {
        return { restored: 0, changed: 0, missing: 0, total: 0 };
    }
    let restored = 0;
    let changed = 0;
    let missing = 0;
    const entries = Object.entries(parsed.files);
    for (const [rel, meta] of entries) {
        if (!meta || typeof meta.sha256 !== 'string' || typeof meta.mtimeMs !== 'number' || !Number.isFinite(meta.mtimeMs)) {
            continue;
        }
        const abs = path.join(repoRoot, rel);
        if (!existsSync(abs)) {
            missing += 1;
            continue;
        }
        const currentSha = hashFileSha256(abs);
        if (currentSha === meta.sha256) {
            const sec = meta.mtimeMs / 1000;
            utimesSync(abs, sec, sec);
            restored += 1;
        } else {
            changed += 1;
        }
    }
    return { restored, changed, missing, total: entries.length };
}

/**
 * Parses `[[package]]` name/version entries from `desktop/Cargo.lock` so
 * `prepare-save` can prune orphaned `.crate` archives and dropped `build/<crate>`
 * directories across `restore-key` updates.
 * @param {string} lockfilePath
 * @returns {{names: Set<string>, crateFiles: Set<string>}}
 */
export function parseCargoLockPackages(lockfilePath) {
    /** @type {Set<string>} */
    const names = new Set();
    /** @type {Set<string>} */
    const crateFiles = new Set();
    if (!existsSync(lockfilePath)) {
        return { names, crateFiles };
    }
    const content = readFileSync(lockfilePath, 'utf8');
    const blocks = content.split(/^\[\[package\]\]\s*$/mu).slice(1);
    for (const block of blocks) {
        const nameMatch = /^name\s*=\s*"([^"]+)"/mu.exec(block);
        const versionMatch = /^version\s*=\s*"([^"]+)"/mu.exec(block);
        if (!nameMatch?.[1]) {
            continue;
        }
        const pkgName = nameMatch[1];
        names.add(pkgName);
        if (versionMatch?.[1]) {
            crateFiles.add(`${pkgName}-${versionMatch[1]}.crate`);
        }
    }
    return { names, crateFiles };
}

/**
 * Recursively computes total file bytes for a file or directory.
 * @param {string} targetPath
 * @returns {number}
 */
export function measurePathBytes(targetPath) {
    const stat = statSync(targetPath, { throwIfNoEntry: false });
    if (!stat) {
        return 0;
    }
    if (stat.isFile()) {
        return stat.size;
    }
    if (!stat.isDirectory()) {
        return 0;
    }
    let total = 0;
    for (const entry of readdirSync(targetPath, { withFileTypes: true })) {
        if (entry.isSymbolicLink()) {
            continue;
        }
        total += measurePathBytes(path.join(targetPath, entry.name));
    }
    return total;
}

/**
 * Resolves the uncompressed size cap for a logical desktop cache family.
 * @param {string | undefined} cacheName
 * @returns {number}
 */
export function resolveMaxDesktopCacheBytes(cacheName) {
    if (cacheName && Object.prototype.hasOwnProperty.call(MAX_DESKTOP_CACHE_UNCOMPRESSED_BYTES, cacheName)) {
        return MAX_DESKTOP_CACHE_UNCOMPRESSED_BYTES[/** @type {keyof typeof MAX_DESKTOP_CACHE_UNCOMPRESSED_BYTES} */ (cacheName)];
    }
    return DEFAULT_MAX_DESKTOP_CACHE_UNCOMPRESSED_BYTES;
}

/**
 * Removes leaf `evb-desktop` build artifacts, incremental caches, unused
 * `$CARGO_HOME/registry/src` / `$CARGO_HOME/git`, orphaned `.crate` files not in
 * `desktop/Cargo.lock`, and dropped `build/<crate>` dirs before saving.
 * Preserves external crates, proc macros, and path-dep crates (`gpui_platform_*`,
 * `gpui_platform`, `evb-updater`, `evb-pointer`).
 * @param {{
 *   repoRoot?: string,
 *   targetDir?: string,
 *   cargoHome?: string,
 *   target: string,
 *   profile: 'debug' | 'release',
 * }} options
 */
export function pruneDesktopCargoCache({
    repoRoot = process.cwd(),
    targetDir = path.join(repoRoot, 'desktop', 'target'),
    cargoHome = process.env.CARGO_HOME || path.join(os.homedir(), '.cargo'),
    target,
    profile,
}) {
    const profileDir = path.join(targetDir, target, profile);
    const hostProfileDir = path.join(targetDir, profile);
    const pathsToRemove = [
        path.join(profileDir, 'build', 'evb-desktop'),
        path.join(profileDir, 'incremental'),
        path.join(profileDir, 'examples'),
        path.join(hostProfileDir, 'build', 'evb-desktop'),
        path.join(hostProfileDir, 'incremental'),
        path.join(targetDir, 'incremental'),
        path.join(targetDir, 'tmp'),
        path.join(cargoHome, 'registry', 'src'),
        path.join(cargoHome, 'git'),
    ];
    for (const candidate of pathsToRemove) {
        rmSync(candidate, { recursive: true, force: true });
    }
    if (existsSync(profileDir)) {
        for (const entry of readdirSync(profileDir)) {
            if (entry.startsWith('evb-viewer-next')) {
                rmSync(path.join(profileDir, entry), { recursive: true, force: true });
            }
        }
    }
    // Lockfile-driven pruning of orphaned .crate files and dropped build/<crate> dirs.
    const lockInfo = parseCargoLockPackages(path.join(repoRoot, 'desktop', 'Cargo.lock'));
    let prunedOrphanCrates = 0;
    let prunedDroppedBuilds = 0;
    if (lockInfo.names.size > 0) {
        const registryCacheDir = path.join(cargoHome, 'registry', 'cache');
        if (existsSync(registryCacheDir)) {
            for (const regEntry of readdirSync(registryCacheDir, { withFileTypes: true })) {
                if (!regEntry.isDirectory()) {
                    continue;
                }
                const regPath = path.join(registryCacheDir, regEntry.name);
                for (const fileEntry of readdirSync(regPath, { withFileTypes: true })) {
                    if (fileEntry.isFile() && fileEntry.name.endsWith('.crate') && !lockInfo.crateFiles.has(fileEntry.name)) {
                        rmSync(path.join(regPath, fileEntry.name), { force: true });
                        prunedOrphanCrates += 1;
                    }
                }
            }
        }
        for (const buildDir of [path.join(profileDir, 'build'), path.join(hostProfileDir, 'build')]) {
            if (!existsSync(buildDir)) {
                continue;
            }
            for (const entry of readdirSync(buildDir, { withFileTypes: true })) {
                if (!entry.isDirectory()) {
                    continue;
                }
                if (entry.name === 'evb-desktop' || (!lockInfo.names.has(entry.name) && !KEPT_WORKSPACE_BUILD_CRATES.has(entry.name))) {
                    rmSync(path.join(buildDir, entry.name), { recursive: true, force: true });
                    prunedDroppedBuilds += 1;
                }
            }
        }
    }
    // Also clean legacy Cargo layout directories if present.
    const legacyDeps = path.join(profileDir, 'deps');
    if (existsSync(legacyDeps)) {
        for (const entry of readdirSync(legacyDeps)) {
            if (entry.includes('evb_desktop') || entry.includes('evb_viewer_next')) {
                rmSync(path.join(legacyDeps, entry), { recursive: true, force: true });
            }
        }
    }
    const legacyFingerprint = path.join(profileDir, '.fingerprint');
    if (existsSync(legacyFingerprint)) {
        for (const entry of readdirSync(legacyFingerprint)) {
            if (entry.startsWith('evb-desktop-')) {
                rmSync(path.join(legacyFingerprint, entry), { recursive: true, force: true });
            }
        }
    }
    const manifest = writeCacheMtimesManifest({ repoRoot, targetDir });
    return { ...manifest, prunedOrphanCrates, prunedDroppedBuilds };
}

/**
 * Evaluates total uncompressed target cache size against the per-family quota cap.
 * @param {{
 *   targetDir: string,
 *   cargoHome?: string | undefined,
 *   target: string,
 *   profile: 'debug' | 'release',
 *   tarDir?: string | undefined,
 *   cacheName?: string | undefined,
 *   maxBytes?: number | undefined,
 * }} options
 * @returns {{totalBytes: number, maxBytes: number, withinCap: boolean}}
 */
export function checkDesktopCacheSizeCap({ targetDir, target, profile, tarDir, cacheName, maxBytes }) {
    const cap = maxBytes ?? resolveMaxDesktopCacheBytes(cacheName);
    const paths = tarDir
        ? [path.join(tarDir, 'desktop-target.tar')]
        : [path.join(targetDir, target, profile), path.join(targetDir, profile), path.join(targetDir, CACHE_MTIMES_FILENAME)];
    const totalBytes = paths.reduce((sum, item) => sum + measurePathBytes(item), 0);
    return {
        totalBytes,
        maxBytes: cap,
        withinCap: totalBytes <= cap,
    };
}

/**
 * Evaluates total uncompressed shared registry cache size against its quota cap.
 * @param {{
 *   cargoHome: string,
 *   registryTarDir?: string | undefined,
 *   maxBytes?: number | undefined,
 * }} options
 * @returns {{totalBytes: number, maxBytes: number, withinCap: boolean}}
 */
export function checkDesktopRegistryCacheSizeCap({ cargoHome, registryTarDir, maxBytes }) {
    const cap = maxBytes ?? resolveMaxDesktopCacheBytes('desktop-registry');
    const paths = registryTarDir
        ? [path.join(registryTarDir, 'cargo-registry.tar')]
        : [path.join(cargoHome, 'registry', 'cache'), path.join(cargoHome, 'registry', 'index')];
    const totalBytes = paths.reduce((sum, item) => sum + measurePathBytes(item), 0);
    return {
        totalBytes,
        maxBytes: cap,
        withinCap: totalBytes <= cap,
    };
}

/**
 * Resolves native Win32 bsdtar (`C:\Windows\System32\tar.exe`) on Windows to
 * bypass MSYS2/Cygwin `tar.exe` POSIX-emulation overhead, or `tar` on Unix.
 * @param {string} [platform]
 * @returns {string}
 */
export function resolveNativeTarExecutable(platform = process.platform) {
    if (platform === 'win32') {
        const systemRoot = process.env.SystemRoot || 'C:\\Windows';
        const win32Tar = path.join(systemRoot, 'System32', 'tar.exe');
        if (existsSync(win32Tar)) {
            return win32Tar;
        }
    }
    return 'tar';
}

/** @param {string} exe @param {string[]} args */
function runTarAsync(exe, args) {
    return new Promise((resolvePromise, rejectPromise) => {
        const child = spawn(exe, args, { stdio: 'inherit' });
        child.once('error', rejectPromise);
        child.once('close', (code) => {
            if (code === 0) {
                resolvePromise(undefined);
            } else {
                rejectPromise(new Error(`${exe} ${args.join(' ')} exited with code ${String(code)}`));
            }
        });
    });
}

/**
 * Packs pruned `desktop/target` and/or `$CARGO_HOME/registry/{cache,index}` into
 * single `.tar` files so `actions/cache` never unpacks 20k+ files via MSYS2 tar.
 * @param {{
 *   targetDir: string,
 *   cargoHome: string,
 *   target: string,
 *   profile: 'debug' | 'release',
 *   tarDir: string,
 *   registryTarDir?: string | undefined,
 *   packTarget?: boolean | undefined,
 *   packRegistry?: boolean | undefined,
 * }} options
 */
export async function packWindowsCargoTars({
    targetDir,
    cargoHome,
    target,
    profile,
    tarDir,
    registryTarDir = tarDir,
    packTarget = true,
    packRegistry = true,
}) {
    const tarExe = resolveNativeTarExecutable();
    /** @type {Promise<unknown>[]} */
    const tasks = [];

    if (packTarget) {
        mkdirSync(tarDir, { recursive: true });
        const targetTar = path.join(tarDir, 'desktop-target.tar');
        rmSync(targetTar, { force: true });
        const targetEntries = [`${target}/${profile}`, profile, CACHE_MTIMES_FILENAME].filter((rel) =>
            existsSync(path.join(targetDir, rel)),
        );
        if (targetEntries.length > 0) {
            tasks.push(runTarAsync(tarExe, ['-cf', targetTar, '-C', targetDir, ...targetEntries]));
        }
    }

    if (packRegistry) {
        mkdirSync(registryTarDir, { recursive: true });
        const registryTar = path.join(registryTarDir, 'cargo-registry.tar');
        rmSync(registryTar, { force: true });
        const registryEntries = ['registry/cache', 'registry/index'].filter((rel) => existsSync(path.join(cargoHome, rel)));
        if (registryEntries.length > 0) {
            tasks.push(runTarAsync(tarExe, ['-cf', registryTar, '-C', cargoHome, ...registryEntries]));
        }
    }
    await Promise.all(tasks);
}

/**
 * Unpacks the Windows `.tar` archives in parallel via native Win32 bsdtar,
 * deletes the staging `.tar` files to free disk space, and restores verified mtimes.
 * @param {{
 *   repoRoot?: string,
 *   targetDir?: string,
 *   cargoHome?: string,
 *   tarDir: string,
 *   registryTarDir?: string | undefined,
 * }} options
 */
export async function unpackWindowsCargoTars({
    repoRoot = process.cwd(),
    targetDir = path.join(repoRoot, 'desktop', 'target'),
    cargoHome = process.env.CARGO_HOME || path.join(os.homedir(), '.cargo'),
    tarDir,
    registryTarDir = tarDir,
}) {
    const tarExe = resolveNativeTarExecutable();
    const targetTar = path.join(tarDir, 'desktop-target.tar');
    const registryTar = path.join(registryTarDir, 'cargo-registry.tar');

    /** @type {Promise<unknown>[]} */
    const tasks = [];
    if (existsSync(targetTar)) {
        mkdirSync(targetDir, { recursive: true });
        tasks.push(runTarAsync(tarExe, ['-xf', targetTar, '-C', targetDir]));
    }
    if (existsSync(registryTar)) {
        mkdirSync(cargoHome, { recursive: true });
        tasks.push(runTarAsync(tarExe, ['-xf', registryTar, '-C', cargoHome]));
    }
    await Promise.all(tasks);
    rmSync(targetTar, { force: true });
    rmSync(registryTar, { force: true });
    return restoreCacheMtimes({ repoRoot, targetDir });
}

/** @param {string[]} argv @param {string} flag */
function readFlag(argv, flag) {
    const idx = argv.indexOf(flag);
    if (idx !== -1 && idx + 1 < argv.length) {
        return argv[idx + 1];
    }
    const prefix = `${flag}=`;
    const found = argv.find((arg) => arg.startsWith(prefix));
    return found ? found.slice(prefix.length) : undefined;
}

async function runCli() {
    const [command, ...rest] = process.argv.slice(2);
    const repoRoot = path.resolve(readFlag(rest, '--repo-root') || process.cwd());
    const desktopDir = path.resolve(repoRoot, readFlag(rest, '--desktop-dir') || 'desktop');
    const targetDir = path.join(desktopDir, 'target');
    const cargoHome = path.resolve(readFlag(rest, '--cargo-home') || process.env.CARGO_HOME || path.join(os.homedir(), '.cargo'));

    if (command === 'key') {
        const cacheName = readFlag(rest, '--cache-name') || '';
        const target = readFlag(rest, '--target') || '';
        const outputFile = readFlag(rest, '--output') || process.env.GITHUB_OUTPUT || '';
        const result = computeDesktopCargoCacheKeys({ repoRoot, desktopDir, cacheName, target });
        if (outputFile) {
            appendFileSync(
                outputFile,
                `key=${result.key}\nrestore-key=${result.restoreKey}\nregistry-key=${result.registryKey}\nregistry-restore-key=${result.registryRestoreKey}\n`,
            );
        }
        process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
        return;
    }

    if (command === 'restore-mtimes') {
        const stats = restoreCacheMtimes({ repoRoot, targetDir });
        process.stdout.write(
            `Restored mtimes for ${stats.restored}/${stats.total} unchanged desktop path-dep inputs (${stats.changed} changed, ${stats.missing} missing).\n`,
        );
        return;
    }

    if (command === 'prepare-save') {
        const target = readFlag(rest, '--target') || '';
        const profile = /** @type {'debug' | 'release'} */ (readFlag(rest, '--profile') || 'debug');
        const tarDir = readFlag(rest, '--pack-tar-dir');
        const registryTarDir = readFlag(rest, '--pack-registry-tar-dir');
        const saveTargetFlag = readFlag(rest, '--save-target');
        const saveRegistryFlag = readFlag(rest, '--save-registry');
        const saveTarget = saveTargetFlag === undefined ? true : saveTargetFlag === 'true';
        const saveRegistry = saveRegistryFlag === undefined ? true : saveRegistryFlag === 'true';
        const cacheNameArg = readFlag(rest, '--cache-name');
        const cacheKeyArg = readFlag(rest, '--cache-key') || '';
        const inferredCacheName = /^desktop-cargo-v[12]-(desktop-[a-z-]+)-/u.exec(cacheKeyArg)?.[1];
        const cacheName = cacheNameArg || inferredCacheName;
        const maxBytesFlag = readFlag(rest, '--max-bytes');
        const maxBytes = maxBytesFlag ? Number(maxBytesFlag) : undefined;
        const outputFile = readFlag(rest, '--output') || process.env.GITHUB_OUTPUT || '';
        if (!target || (profile !== 'debug' && profile !== 'release')) {
            throw new Error('prepare-save requires --target <triple> and --profile debug|release');
        }
        const manifest = pruneDesktopCargoCache({ repoRoot, targetDir, cargoHome, target, profile });
        process.stdout.write(
            `Pruned leaf evb-desktop, registry/src, ${manifest.prunedOrphanCrates} orphan .crate(s), and ${manifest.prunedDroppedBuilds} dropped build dir(s); recorded ${manifest.fileCount} path-dep mtimes.\n`,
        );
        const resolvedTarDir = tarDir ? path.resolve(repoRoot, tarDir) : undefined;
        const resolvedRegistryTarDir = registryTarDir ? path.resolve(repoRoot, registryTarDir) : resolvedTarDir;
        if (resolvedTarDir || resolvedRegistryTarDir) {
            const startedAt = Date.now();
            await packWindowsCargoTars({
                targetDir,
                cargoHome,
                target,
                profile,
                tarDir: resolvedTarDir ?? /** @type {string} */ (resolvedRegistryTarDir),
                registryTarDir: resolvedRegistryTarDir,
                packTarget: saveTarget && Boolean(resolvedTarDir),
                packRegistry: saveRegistry && Boolean(resolvedRegistryTarDir),
            });
            process.stdout.write(
                `Packed native tar archive(s) (target=${saveTarget && Boolean(resolvedTarDir)}, registry=${saveRegistry && Boolean(resolvedRegistryTarDir)}) in ${((Date.now() - startedAt) / 1000).toFixed(1)}s.\n`,
            );
        }
        const capResult = saveTarget
            ? checkDesktopCacheSizeCap({
                  targetDir,
                  target,
                  profile,
                  tarDir: resolvedTarDir,
                  cacheName,
                  maxBytes: Number.isFinite(maxBytes) && (maxBytes ?? 0) > 0 ? maxBytes : undefined,
              })
            : { totalBytes: 0, maxBytes: resolveMaxDesktopCacheBytes(cacheName), withinCap: false };
        const regCapResult = saveRegistry
            ? checkDesktopRegistryCacheSizeCap({
                  cargoHome,
                  registryTarDir: resolvedRegistryTarDir,
              })
            : { totalBytes: 0, maxBytes: resolveMaxDesktopCacheBytes('desktop-registry'), withinCap: false };
        const sizeMib = (capResult.totalBytes / 1_048_576).toFixed(1);
        const capMib = (capResult.maxBytes / 1_048_576).toFixed(0);
        const regSizeMib = (regCapResult.totalBytes / 1_048_576).toFixed(1);
        const regCapMib = (regCapResult.maxBytes / 1_048_576).toFixed(0);
        if (outputFile) {
            appendFileSync(
                outputFile,
                `within-cap=${capResult.withinCap}\nsize-mib=${sizeMib}\nregistry-within-cap=${regCapResult.withinCap}\nregistry-size-mib=${regSizeMib}\n`,
            );
        }
        if (saveTarget) {
            if (capResult.withinCap) {
                process.stdout.write(
                    `Desktop target cache (${cacheName || 'default'}): ${sizeMib} MiB uncompressed (cap ${capMib} MiB).\n`,
                );
            } else {
                if (resolvedTarDir) {
                    rmSync(path.join(resolvedTarDir, 'desktop-target.tar'), { force: true });
                }
                process.stdout.write(
                    `::warning::Skipping desktop target cache save for ${cacheName || 'default'}: ${sizeMib} MiB uncompressed exceeds ${capMib} MiB quota cap.\n`,
                );
            }
        }
        if (saveRegistry) {
            if (regCapResult.withinCap) {
                process.stdout.write(`Desktop registry cache: ${regSizeMib} MiB uncompressed (cap ${regCapMib} MiB).\n`);
            } else {
                if (resolvedRegistryTarDir) {
                    rmSync(path.join(resolvedRegistryTarDir, 'cargo-registry.tar'), { force: true });
                }
                process.stdout.write(
                    `::warning::Skipping desktop registry cache save: ${regSizeMib} MiB uncompressed exceeds ${regCapMib} MiB quota cap.\n`,
                );
            }
        }
        return;
    }

    if (command === 'unpack-registry') {
        const registryTarDir = readFlag(rest, '--registry-tar-dir');
        if (!registryTarDir) {
            throw new Error('unpack-registry requires --registry-tar-dir <dir>');
        }
        const startedAt = Date.now();
        const tarExe = resolveNativeTarExecutable();
        const registryTar = path.join(path.resolve(repoRoot, registryTarDir), 'cargo-registry.tar');
        if (existsSync(registryTar)) {
            mkdirSync(cargoHome, { recursive: true });
            await runTarAsync(tarExe, ['-xf', registryTar, '-C', cargoHome]);
            rmSync(registryTar, { force: true });
            process.stdout.write(`Unpacked shared desktop Cargo registry in ${((Date.now() - startedAt) / 1000).toFixed(1)}s.\n`);
        }
        return;
    }

    if (command === 'unpack-windows') {
        const tarDir = readFlag(rest, '--tar-dir');
        const registryTarDir = readFlag(rest, '--registry-tar-dir');
        if (!tarDir) {
            throw new Error('unpack-windows requires --tar-dir <dir>');
        }
        const startedAt = Date.now();
        const stats = await unpackWindowsCargoTars({
            repoRoot,
            targetDir,
            cargoHome,
            tarDir: path.resolve(repoRoot, tarDir),
            registryTarDir: registryTarDir ? path.resolve(repoRoot, registryTarDir) : undefined,
        });
        process.stdout.write(
            `Unpacked Windows desktop cache in ${((Date.now() - startedAt) / 1000).toFixed(1)}s; restored mtimes for ${stats.restored}/${stats.total} inputs (${stats.changed} changed).\n`,
        );
        return;
    }

    throw new Error(`Unknown command "${command ?? ''}". Expected key | restore-mtimes | prepare-save | unpack-registry | unpack-windows.`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    await runCli();
}
