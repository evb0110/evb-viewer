import {getCliErrorMessage} from './lib/cli-error.mjs';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync} from 'node:fs';
import {mkdir, readFile, rename, rm, writeFile} from 'node:fs/promises';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {buildWasmArtifact, createWasmToolBuildPlan} from './build-wasm-tool.mjs';
import {
    copyCargoArtifactVerified,
    discardCargoBuildFromOtherWrapperFlags,
    getCargoArtifactPath,
    resolveCargoTargetDirectory,
} from './cargo-artifacts.mjs';
import {getCargoBuildEnvironment, getCargoConfigurationInputs, getCargoFingerprintEnvironment} from './lib/build-environment.mjs';
import {
    normalizeCacheInputLabel,
    normalizeProjectRootForCache,
    pruneLocalCacheDirectory,
    readLocalCacheFile,
    resolveLocalArtifactCacheDir,
    writeLocalCacheFileAtomic,
} from './lib/local-artifact-cache.mjs';
import {countWasmBulkMemory, lowerWasmBulkMemory} from './lib/lower-wasm-bulk-memory.mjs';
import {computeNativeBuildId} from './native-build-id.mjs';
import {getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, WASM_ARTIFACTS} from './wasm-artifacts.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
// Keyed by artifact id: the build identity each public/wasm file was built from.
// An artifact's id is its crate name unless the crate has several artifacts.
const buildIdsPathFor = (root) => path.join(root, '.tmp', 'wasm-build-ids.json');

/**
 * @param {string} root
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 * @param {NodeJS.ProcessEnv} env
 * @param {{normalizeRoot?: boolean}} [options]
 */
function hashWasmBuildIdentity(root, artifact, env, {normalizeRoot = false} = {}) {
    const plan = createWasmToolBuildPlan({
        artifact,
        env,
        projectRoot: root,
    });
    const fingerprintEnv = getCargoFingerprintEnvironment(env);
    const hash = createHash('sha256').update(
        JSON.stringify({
            buildId: computeNativeBuildId(root, artifact.crateName),
            cargoArgs: normalizeRoot ? normalizeProjectRootForCache(plan.cargoArgs, root) : plan.cargoArgs,
            environment: normalizeRoot ? normalizeProjectRootForCache(fingerprintEnv, root) : fingerprintEnv,
            rustflags: normalizeRoot ? normalizeProjectRootForCache(plan.rustflags, root) : plan.rustflags,
        }),
    );
    for (const input of [
        ...getCargoConfigurationInputs({
            env,
            projectRoot: root,
        }),
        path.join(root, 'native', 'rust-toolchain.toml'),
        path.join(root, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
        path.join(root, 'scripts', 'lib', 'cargo-rustc-wrapper.rs'),
        path.join(root, 'scripts', 'lib', 'cargo-rustc-launcher.mjs'),
        ...(artifact.lowerBulkMemory ? [path.join(root, 'scripts', 'lib', 'lower-wasm-bulk-memory.mjs')] : []),
    ]) {
        if (!existsSync(input)) {
            continue;
        }
        const label = normalizeRoot ? normalizeCacheInputLabel(root, input) : path.relative(root, input);
        hash.update(`${label}\0`).update(readFileSync(input)).update('\0');
    }
    return hash.digest('hex');
}

/**
 * Everything a browser WASM build is made from: its native sources, and the
 * Cargo arguments, effective Rust flags, Cargo and toolchain configuration
 * files and compiler environment. A toolchain pin or flag change makes the
 * build stale as surely as a source change. CI keys its WASM cache on it too.
 * @param {string} root
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 * @param {NodeJS.ProcessEnv} [env]
 */
export function computeWasmBuildIdentity(root, artifact, env = process.env) {
    return hashWasmBuildIdentity(root, artifact, env, {normalizeRoot: false});
}

/**
 * Worktree-independent content-addressed cache key for the user-level local
 * WASM cache. Mirrors `computeWasmBuildIdentity` with checkout-specific paths
 * normalized so sibling git worktrees reuse identical compiled WASM outputs.
 * @param {string} root
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 * @param {NodeJS.ProcessEnv} [env]
 */
export function computeWasmCacheKey(root, artifact, env = process.env) {
    return hashWasmBuildIdentity(root, artifact, env, {normalizeRoot: true});
}

/** @param {string} root @returns {Record<string, string>} */
function readRecordedBuildIds(root) {
    try {
        return JSON.parse(readFileSync(buildIdsPathFor(root), 'utf8'));
    } catch {
        return {};
    }
}

/**
 * The WASM files that are missing or were built from other inputs,
 * with the build identity each one must carry. Without native/ sources there
 * is no identity to compare, so only presence counts and the build ID is null.
 * Desktop copies follow their browser file (`syncDesktopWasmCopies`).
 * @param {string} [root]
 * @param {{env?: NodeJS.ProcessEnv}} [options]
 * @returns {Array<{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, buildId: string | null}>}
 */
export function findWasmArtifactsToBuild(root = projectRoot, {env = process.env} = {}) {
    const isPresent = (artifact) => existsSync(path.join(root, artifact.publicRelativePath));
    if (!existsSync(path.join(root, 'native', 'Cargo.toml'))) {
        return WASM_ARTIFACTS.filter((artifact) => !isPresent(artifact)).map((artifact) => ({
            artifact,
            buildId: null,
        }));
    }
    const recorded = readRecordedBuildIds(root);
    return WASM_ARTIFACTS.map((artifact) => ({
        artifact,
        buildId: computeWasmBuildIdentity(root, artifact, env),
    })).filter(({artifact, buildId}) => !isPresent(artifact) || recorded[artifact.id] !== buildId);
}

const PREBUILT_WASM_DOWNLOAD_TIMEOUT_MS = 5 * 60 * 1000;

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/**
 * The public paths of a prebuilt browser file that are missing or differ from its pinned digest.
 * @param {string} root
 * @param {import('./wasm-artifacts.mjs').IPrebuiltWasmFile} file
 */
function findStalePrebuiltWasmPaths(root, file) {
    return getPrebuiltWasmPublicPaths(file).filter((publicRelativePath) => !readPinnedWasmBytes(path.join(root, publicRelativePath), file));
}

/**
 * The prebuilt browser files that are missing or differ from their pinned
 * digest at any of their public paths.
 * @param {string} [root]
 */
export function findPrebuiltWasmFilesToFetch(root = projectRoot) {
    return PREBUILT_WASM_FILES.filter((file) => findStalePrebuiltWasmPaths(root, file).length > 0);
}

/** @param {string} filePath @param {import('./wasm-artifacts.mjs').IPrebuiltWasmFile} file */
function readPinnedWasmBytes(filePath, file) {
    if (!existsSync(filePath)) {
        return undefined;
    }
    const bytes = readFileSync(filePath);
    return bytes.byteLength === file.bytes && sha256Hex(bytes) === file.sha256 ? bytes : undefined;
}

/** @param {string} filePath @param {Uint8Array} bytes */
function writePrebuiltWasmBytes(filePath, bytes) {
    mkdirSync(path.dirname(filePath), {recursive: true});
    const partialPath = `${filePath}.${process.pid}.partial`;
    writeFileSync(partialPath, bytes);
    renameSync(partialPath, filePath);
}

/** @param {import('./wasm-artifacts.mjs').IPrebuiltWasmFile} file */
async function fetchPrebuiltWasmFile(file) {
    // One deadline covers the response headers and the whole body.
    const response = await fetch(file.url, {signal: AbortSignal.timeout(PREBUILT_WASM_DOWNLOAD_TIMEOUT_MS)});
    if (!response.ok) {
        throw new Error(`Downloading ${file.label} failed: HTTP ${response.status} from ${file.url}`);
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (bytes.byteLength !== file.bytes || sha256Hex(bytes) !== file.sha256) {
        throw new Error(`${file.label} from ${file.url} does not match its pinned size and SHA-256`);
    }
    return bytes;
}

/** @param {string} [root] @param {{env?: NodeJS.ProcessEnv}} [options] */
export async function ensurePrebuiltWasmFiles(root = projectRoot, {env = process.env} = {}) {
    const localCacheDir = resolveLocalArtifactCacheDir(env);
    for (const file of PREBUILT_WASM_FILES) {
        const stale = findStalePrebuiltWasmPaths(root, file);
        const cachePath = path.join(root, '.cache', 'prebuilt-wasm', file.sha256);
        const sharedCachePath = localCacheDir ? path.join(localCacheDir, 'wasm', 'prebuilt', file.sha256) : null;
        if (stale.length === 0 && existsSync(cachePath)) {
            if (sharedCachePath && !existsSync(sharedCachePath)) {
                const pinned = readPinnedWasmBytes(cachePath, file);
                if (pinned) {
                    writeLocalCacheFileAtomic(sharedCachePath, pinned);
                }
            }
            continue;
        }

        let bytes = readPinnedWasmBytes(cachePath, file);
        let sharedCacheHit = false;
        if (!bytes && sharedCachePath) {
            bytes = readPinnedWasmBytes(sharedCachePath, file);
            if (bytes) {
                sharedCacheHit = true;
                writePrebuiltWasmBytes(cachePath, bytes);
            }
        }
        if (!bytes) {
            const currentPath = getPrebuiltWasmPublicPaths(file).find((publicPath) => !stale.includes(publicPath));
            bytes = currentPath ? readPinnedWasmBytes(path.join(root, currentPath), file) : undefined;
            bytes ??= await fetchPrebuiltWasmFile(file);
            writePrebuiltWasmBytes(cachePath, bytes);
        }
        if (sharedCachePath && !sharedCacheHit) {
            writeLocalCacheFileAtomic(sharedCachePath, bytes);
        }
        for (const publicPath of stale) {
            writePrebuiltWasmBytes(path.join(root, publicPath), bytes);
        }
    }
}

/**
 * A web deploy uploads the local browser WASM. Its remote build has no native/
 * sources to check, so the local build identities must be current first.
 * @param {string} root
 */
export function assertWasmArtifactsCurrent(root) {
    const stale = [
        ...findWasmArtifactsToBuild(root).map(({artifact}) => artifact.publicRelativePath),
        ...PREBUILT_WASM_FILES.flatMap((file) => findStalePrebuiltWasmPaths(root, file)),
    ];
    if (stale.length > 0) {
        throw new Error(
            `Browser WASM is missing, built from other native sources, or not the pinned download: ${stale.join(', ')}. ` +
                'Run node scripts/ensure-wasm-artifacts.mjs before deploying.',
        );
    }
}

/**
 * @param {Uint8Array} wasmBytes
 * @param {{label: string, requiredExports: string[]}} plan
 */
function assertWasmExports(wasmBytes, plan) {
    const wasmModule = new WebAssembly.Module(wasmBytes);
    const exportNames = new Set(WebAssembly.Module.exports(wasmModule).map((entry) => entry.name));
    const missingExports = plan.requiredExports.filter((name) => !exportNames.has(name));
    if (missingExports.length > 0) {
        throw new Error(`${plan.label} is missing exports: ${missingExports.join(', ')}`);
    }
}

/**
 * Stages a freshly built WASM artifact, lowering bulk memory if configured and
 * validating required exports.
 * @param {string} sourcePath
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 */
async function stageWasmArtifact(sourcePath, artifact) {
    const destinationPath = path.join(projectRoot, artifact.publicRelativePath);
    await mkdir(path.dirname(destinationPath), {recursive: true});
    if (artifact.lowerBulkMemory) {
        const {bytes, lowered} = lowerWasmBulkMemory(await readFile(sourcePath));
        const left = countWasmBulkMemory(bytes);
        if (left.copy + left.fill > 0) {
            throw new Error(`${artifact.label} still has ${left.copy} memory.copy and ${left.fill} memory.fill after lowering`);
        }
        assertWasmExports(bytes, artifact);
        const partialPath = `${destinationPath}.${process.pid}.partial`;
        try {
            await writeFile(partialPath, bytes);
            await rename(partialPath, destinationPath);
        } finally {
            await rm(partialPath, {force: true});
        }
        console.log(`Lowered ${lowered.copy} memory.copy and ${lowered.fill} memory.fill in ${artifact.label}`);
    } else {
        await copyCargoArtifactVerified(sourcePath, destinationPath);
    }
    const wasmBytes = await readFile(destinationPath);
    assertWasmExports(wasmBytes, artifact);
    console.log(`Staged ${artifact.label}: ${path.relative(projectRoot, destinationPath)} ` + `(${wasmBytes.byteLength} bytes)`);
}

/**
 * Builds stale WASM artifacts sharing a target and rustflags in a single
 * workspace Cargo invocation so shared dependencies compile once.
 * @param {Array<{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, buildId: string | null}>} group
 * @param {string} cargoTargetDirectory
 */
async function buildWasmArtifactBatch(group, cargoTargetDirectory) {
    const first = group[0].artifact;
    const {env} = getCargoBuildEnvironment({
        projectRoot,
        extraRustflags: first.rustflags,
    });
    discardCargoBuildFromOtherWrapperFlags({
        env,
        projectRoot,
        rustTarget: first.rustTarget,
        targetDirectory: cargoTargetDirectory,
    });
    const cargoArgs = [
        'build',
        '--manifest-path',
        'native/Cargo.toml',
        '--release',
        '--locked',
        '--target',
        first.rustTarget,
        '--lib',
        ...group.flatMap(({artifact}) => ['-p', artifact.packageName]),
    ];
    const result = spawnSync('cargo', cargoArgs, {
        cwd: projectRoot,
        env,
        stdio: 'inherit',
    });
    if (result.status !== 0) {
        throw new Error(`cargo ${cargoArgs.join(' ')} failed with status ${result.status ?? 'unknown'}`);
    }
    for (const {artifact} of group) {
        const sourcePath = getCargoArtifactPath({
            fileName: artifact.builtFileName,
            rustTarget: artifact.rustTarget,
            targetDirectory: cargoTargetDirectory,
        });
        await stageWasmArtifact(sourcePath, artifact);
    }
}

/**
 * Restores a built WASM artifact from the user-level cross-worktree cache
 * after validating its lowered bulk-memory constraint and WebAssembly exports.
 * Evicts any corrupt cache entry and returns `false` on miss.
 * @param {{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, cacheDir: string, cacheKey: string, root: string}} options
 * @returns {boolean}
 */
export function restoreCachedWasmArtifact({artifact, cacheDir, cacheKey, root}) {
    const cachedPath = path.join(cacheDir, 'wasm', 'built', artifact.id, `${cacheKey}.wasm`);
    const bytes = readLocalCacheFile(cachedPath);
    if (!bytes) {
        return false;
    }
    try {
        if (artifact.lowerBulkMemory) {
            const left = countWasmBulkMemory(bytes);
            if (left.copy + left.fill > 0) {
                throw new Error('bulk memory instructions present in cached artifact');
            }
        }
        assertWasmExports(bytes, artifact);
    } catch {
        rmSync(cachedPath, {force: true});
        return false;
    }
    try {
        writePrebuiltWasmBytes(path.join(root, artifact.publicRelativePath), bytes);
        return true;
    } catch (error) {
        console.warn(`Ignoring unusable cached ${artifact.label}: ${getCliErrorMessage(error)}`);
        return false;
    }
}

/**
 * Stores a freshly staged WASM artifact into the user-level cross-worktree
 * cache and prunes older revisions for that artifact ID.
 * @param {{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, cacheDir: string, cacheKey: string, root: string}} options
 */
export function storeCachedWasmArtifact({artifact, cacheDir, cacheKey, root}) {
    const artifactCacheDir = path.join(cacheDir, 'wasm', 'built', artifact.id);
    const cachedPath = path.join(artifactCacheDir, `${cacheKey}.wasm`);
    const stagedBytes = readLocalCacheFile(path.join(root, artifact.publicRelativePath));
    if (!stagedBytes) {
        return;
    }
    if (writeLocalCacheFileAtomic(cachedPath, stagedBytes)) {
        pruneLocalCacheDirectory(artifactCacheDir, {
            keepCount: 3,
            suffix: '.wasm',
        });
    }
}

/**
 * Copies each artifact's browser build to its desktop path (`desktopRelativePath`) where that copy is missing or
 * differs, so the file Electron packages is always the one the browser deploys.
 * @param {string} [root]
 */
export function syncDesktopWasmCopies(root = projectRoot) {
    for (const artifact of WASM_ARTIFACTS) {
        if (!artifact.desktopRelativePath) {
            continue;
        }
        const bytes = readLocalCacheFile(path.join(root, artifact.publicRelativePath));
        if (!bytes) {
            continue;
        }
        const desktopPath = path.join(root, artifact.desktopRelativePath);
        const current = readLocalCacheFile(desktopPath);
        if (current && Buffer.compare(current, bytes) === 0) {
            continue;
        }
        writePrebuiltWasmBytes(desktopPath, bytes);
        console.log(`Staged ${artifact.label} for desktop: ${artifact.desktopRelativePath}`);
    }
}

/**
 * Builds the WASM files that are missing or were built from other
 * native sources, and fetches the prebuilt ones that are missing or differ from
 * their pin. A web deploy uploads prebuilt files without native/, so there
 * they only have to exist. `browserOnly` leaves the desktop copies alone.
 * @param {{browserOnly?: boolean, env?: NodeJS.ProcessEnv}} [options]
 */
export async function ensureWasmArtifacts({browserOnly = false, env = process.env} = {}) {
    await ensureBrowserWasmArtifacts({env});
    if (!browserOnly) {
        syncDesktopWasmCopies(projectRoot);
    }
}

/** @param {{env: NodeJS.ProcessEnv}} options */
async function ensureBrowserWasmArtifacts({env}) {
    await ensurePrebuiltWasmFiles(projectRoot, {env});
    const stale = findWasmArtifactsToBuild(projectRoot, {env});
    if (!existsSync(path.join(projectRoot, 'native', 'Cargo.toml'))) {
        if (stale.length > 0) {
            throw new Error(
                `Missing ${stale.map(({artifact}) => artifact.publicRelativePath).join(', ')} and no native/ sources to build them from.`,
            );
        }
        return;
    }
    if (stale.length === 0) {
        return;
    }

    const localCacheDir = resolveLocalArtifactCacheDir(env);
    const recorded = readRecordedBuildIds(projectRoot);
    /** @type {Array<{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, buildId: string | null, cacheKey: string | null}>} */
    const toBuild = [];
    let restoredAny = false;
    for (const entry of stale) {
        const cacheKey = localCacheDir && entry.buildId ? computeWasmCacheKey(projectRoot, entry.artifact, env) : null;
        if (
            localCacheDir &&
            cacheKey &&
            entry.buildId &&
            restoreCachedWasmArtifact({
                artifact: entry.artifact,
                cacheDir: localCacheDir,
                cacheKey,
                root: projectRoot,
            })
        ) {
            recorded[entry.artifact.id] = entry.buildId;
            restoredAny = true;
            console.log(`Restored cached ${entry.artifact.label} (${cacheKey.slice(0, 12)})`);
            continue;
        }
        toBuild.push({
            ...entry,
            cacheKey,
        });
    }
    if (restoredAny) {
        mkdirSync(path.dirname(buildIdsPathFor(projectRoot)), {recursive: true});
        writeFileSync(buildIdsPathFor(projectRoot), `${JSON.stringify(recorded, null, 2)}\n`);
    }
    if (toBuild.length === 0) {
        return;
    }

    /** @type {Map<string, typeof toBuild>} */
    const groups = new Map();
    for (const entry of toBuild) {
        const key = `${entry.artifact.rustTarget}\0${JSON.stringify(entry.artifact.rustflags)}\0${JSON.stringify(entry.artifact.cargoFeatures ?? [])}\0${entry.artifact.cargoTargetDir ?? ''}`;
        const existing = groups.get(key);
        if (existing) {
            existing.push(entry);
        } else {
            groups.set(key, [entry]);
        }
    }

    const cargoTargetDirectory = [...groups.values()].some((group) => group.length > 1)
        ? resolveCargoTargetDirectory({
              manifestPath: 'native/Cargo.toml',
              projectRoot,
          })
        : null;

    for (const group of groups.values()) {
        if (group.length === 1) {
            await buildWasmArtifact(group[0].artifact);
        } else {
            await buildWasmArtifactBatch(group, /** @type {string} */ (cargoTargetDirectory));
        }
        for (const {artifact, buildId, cacheKey} of group) {
            recorded[artifact.id] = buildId;
            if (localCacheDir && cacheKey) {
                storeCachedWasmArtifact({
                    artifact,
                    cacheDir: localCacheDir,
                    cacheKey,
                    root: projectRoot,
                });
            }
        }
        mkdirSync(path.dirname(buildIdsPathFor(projectRoot)), {recursive: true});
        writeFileSync(buildIdsPathFor(projectRoot), `${JSON.stringify(recorded, null, 2)}\n`);
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    await ensureWasmArtifacts({browserOnly: process.argv.includes('--browser-only')}).catch((error) => {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    });
}
