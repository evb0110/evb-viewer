import { getCliErrorMessage } from './lib/cli-error.mjs';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildWasmArtifact, createWasmToolBuildPlan, runCargo, stageWasmArtifact } from './build-wasm-tool.mjs';
import { discardCargoBuildFromOtherWrapperFlags, getCargoArtifactPath, resolveCargoTargetDirectory } from './cargo-artifacts.mjs';
import { getCargoBuildEnvironment, getCargoConfigurationInputs, getCargoFingerprintEnvironment } from './lib/build-environment.mjs';
import { bookedWorkers, resolveHostResourceBudget } from './lib/host-resource-budget.mjs';
import {
    ArtifactCacheMissError,
    getArtifactCliExitCode,
    normalizeCacheInputLabel,
    normalizeProjectRootForCache,
    pruneLocalCacheDirectory,
    readLocalCacheFile,
    resolveLocalArtifactCacheDir,
    touchLocalCacheFile,
    writeLocalCacheFileAtomic,
} from './lib/local-artifact-cache.mjs';
import { countWasmBulkMemory } from './lib/lower-wasm-bulk-memory.mjs';
import { assertWasmBinaryAbi } from './lib/wasm-binary-abi.mjs';
import { computeNativeWasmBuildId } from './native-build-id.mjs';
import { stageBrowserWasmCohorts } from './stage-browser-wasm.mjs';
import { assertTransferredWasm, VERIFIED_WASM_RECEIPT } from './wasm-transfer.mjs';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, WASM_ARTIFACTS } from './wasm-artifacts.mjs';

import { readWasmStageRecords, wasmStageRecordsPath } from '../packages/node-runtime/wasmStageRecords.mjs';

export { readWasmStageRecords };

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
/**
 * @param {string} root
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 * @param {NodeJS.ProcessEnv} env
 * @param {{normalizeRoot?: boolean, sourceId?: string}} [options]
 */
function hashWasmBuildIdentity(root, artifact, env, { normalizeRoot = false, sourceId } = {}) {
    const plan = createWasmToolBuildPlan({
        artifact,
        env,
        projectRoot: root,
    });
    const fingerprintEnv = getCargoFingerprintEnvironment(env);
    const hash = createHash('sha256').update(
        JSON.stringify({
            buildId: sourceId ?? computeNativeWasmBuildId(root, artifact.crateName),
            cargoArgs: normalizeRoot ? normalizeProjectRootForCache(plan.cargoArgs, root) : plan.cargoArgs,
            environment: normalizeRoot ? normalizeProjectRootForCache(fingerprintEnv, root) : fingerprintEnv,
            lowerBulkMemory: Boolean(artifact.lowerBulkMemory),
            rustflags: normalizeRoot ? normalizeProjectRootForCache(plan.rustflags, root) : plan.rustflags,
        }),
    );
    for (const input of [
        ...getCargoConfigurationInputs({
            env,
            projectRoot: root,
        }),
        path.join(root, 'native', 'rust-toolchain.toml'),
        path.join(root, 'scripts', 'build-wasm-tool.mjs'),
        ...(artifact.id === 'djvu' ? [path.join(root, 'scripts', 'lib', 'wasm-binary-abi.mjs')] : []),
        path.join(root, 'scripts', 'lib', 'build-environment.mjs'),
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
    return hashWasmBuildIdentity(root, artifact, env, { normalizeRoot: false });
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
    return hashWasmBuildIdentity(root, artifact, env, { normalizeRoot: true });
}

/** @param {string} root @param {Record<string, {buildId: string, sha256: string}>} updates */
function mergeWasmStageRecords(root, updates) {
    const merged = {
        ...readWasmStageRecords(root),
        ...updates,
    };
    writeWasmFileAtomic(wasmStageRecordsPath(root), `${JSON.stringify(merged, null, 2)}\n`);
}

/** @param {string} root */
function clearVerifiedWasmTransferReceipt(root) {
    rmSync(path.join(root, VERIFIED_WASM_RECEIPT), { force: true });
}

/**
 * The WASM files that are missing or were built from other inputs,
 * with the build identity each one must carry. Without native/ sources there
 * is no identity to compare, so only presence counts and the build ID is null.
 * `rebuildAll` treats every artifact built from native/ sources as stale.
 * @param {string} [root]
 * @param {{env?: NodeJS.ProcessEnv, rebuildAll?: boolean}} [options]
 * @returns {Array<{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, buildId: string | null}>}
 */
export function findWasmArtifactsToBuild(root = projectRoot, { env = process.env, rebuildAll = false } = {}) {
    if (!existsSync(path.join(root, 'native', 'Cargo.toml'))) {
        return WASM_ARTIFACTS.filter((artifact) => !existsSync(path.join(root, artifact.publicRelativePath))).map((artifact) => ({
            artifact,
            buildId: null,
        }));
    }
    return planNativeWasm(root, env, { rebuildAll }).map(({ artifact, buildId }) => ({ artifact, buildId }));
}

/**
 * The threaded and ordinary engines share sources but have distinct build
 * flags. Read each crate once per pass, never across builds or worktrees.
 * @param {string} root
 * @param {NodeJS.ProcessEnv} env
 * @param {{rebuildAll: boolean, verifyAbi?: boolean, localCacheDir?: string | null}} options
 */
function planNativeWasm(root, env, { rebuildAll, verifyAbi = false, localCacheDir }) {
    const recorded = readWasmStageRecords(root);
    /** @type {Map<string, string>} */
    const sources = new Map();
    const stale = [];
    for (const artifact of WASM_ARTIFACTS) {
        const sourceId = sources.get(artifact.crateName) ?? computeNativeWasmBuildId(root, artifact.crateName);
        sources.set(artifact.crateName, sourceId);
        const buildId = hashWasmBuildIdentity(root, artifact, env, { sourceId });
        const record = recorded[artifact.id];
        const destination = path.join(root, artifact.publicRelativePath);
        if (!rebuildAll && record?.buildId === buildId && existsSync(destination)) {
            const bytes = readFileSync(destination);
            if (sha256Hex(bytes) === record.sha256) {
                if (verifyAbi) {
                    assertWasmBinaryAbi(bytes, artifact.abi, `${artifact.label} (${artifact.publicRelativePath})`);
                }
                continue;
            }
        }
        const cacheKey = localCacheDir ? hashWasmBuildIdentity(root, artifact, env, { sourceId, normalizeRoot: true }) : null;
        stale.push({ artifact, buildId, cacheKey });
    }
    return stale;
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
    const bytes = readLocalCacheFile(filePath);
    if (!bytes) {
        return undefined;
    }
    return bytes.byteLength === file.bytes && sha256Hex(bytes) === file.sha256 ? bytes : undefined;
}

/** @param {string} filePath @param {Uint8Array | string} bytes */
function writeWasmFileAtomic(filePath, bytes) {
    mkdirSync(path.dirname(filePath), { recursive: true });
    const partialPath = `${filePath}.${process.pid}.${randomUUID()}.partial`;
    try {
        writeFileSync(partialPath, bytes);
        renameSync(partialPath, filePath);
    } finally {
        rmSync(partialPath, { force: true });
    }
}

/** @param {import('./wasm-artifacts.mjs').IPrebuiltWasmFile} file */
async function fetchPrebuiltWasmFile(file) {
    // One deadline covers the response headers and the whole body.
    const response = await fetch(file.url, { signal: AbortSignal.timeout(PREBUILT_WASM_DOWNLOAD_TIMEOUT_MS) });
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
export async function ensurePrebuiltWasmFiles(root = projectRoot, { env = process.env } = {}) {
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
                writeWasmFileAtomic(cachePath, bytes);
            }
        }
        if (!bytes) {
            const currentPath = getPrebuiltWasmPublicPaths(file).find((publicPath) => !stale.includes(publicPath));
            bytes = currentPath ? readPinnedWasmBytes(path.join(root, currentPath), file) : undefined;
            bytes ??= await fetchPrebuiltWasmFile(file);
            writeWasmFileAtomic(cachePath, bytes);
        }
        if (sharedCachePath && !sharedCacheHit) {
            writeLocalCacheFileAtomic(sharedCachePath, bytes);
        }
        for (const publicPath of stale) {
            writeWasmFileAtomic(path.join(root, publicPath), bytes);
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
        ...findWasmArtifactsToBuild(root).map(({ artifact }) => artifact.publicRelativePath),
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
 * Builds stale WASM artifacts sharing a target and rustflags in a single
 * workspace Cargo invocation so shared dependencies compile once.
 * @param {Array<{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, buildId: string | null}>} group
 * @param {string} cargoTargetDirectory
 * @param {{jobs?: number | null}} [options]
 */
async function buildWasmArtifactBatch(group, cargoTargetDirectory, { jobs = null } = {}) {
    const first = group[0].artifact;
    const { env } = getCargoBuildEnvironment({
        projectRoot,
        extraRustflags: first.rustflags,
    });
    discardCargoBuildFromOtherWrapperFlags({
        env,
        projectRoot,
        rustTarget: first.rustTarget,
        targetDirectory: cargoTargetDirectory,
    });
    const features = group.flatMap(({ artifact }) => (artifact.cargoFeatures ?? []).map((feature) => `${artifact.packageName}/${feature}`));
    const cargoArgs = [
        'build',
        '--manifest-path',
        'native/Cargo.toml',
        '--release',
        '--locked',
        '--target',
        first.rustTarget,
        '--lib',
        ...group.flatMap(({ artifact }) => ['-p', artifact.packageName]),
        ...(features.length > 0 ? ['--features', features.join(',')] : []),
        ...(jobs !== null ? ['-j', String(jobs)] : []),
    ];
    await runCargo(cargoArgs, {
        cwd: projectRoot,
        env,
    });
    for (const { artifact } of group) {
        const sourcePath = getCargoArtifactPath({
            fileName: artifact.builtFileName,
            rustTarget: artifact.rustTarget,
            targetDirectory: cargoTargetDirectory,
        });
        await stageWasmArtifact(sourcePath, artifact);
    }
}

/**
 * Computes whether WASM build lanes should run concurrently and how many Cargo
 * jobs each lane gets, avoiding 2x CPU/memory oversubscription when two target
 * directories compile side-by-side. A standalone Cargo override is per lane.
 * @param {number} laneCount
 * @param {{env?: NodeJS.ProcessEnv, budget?: {cargoBuildJobs: number | null, cpuCount: number}}} [options]
 * @returns {{parallel: boolean, jobsPerLane: number | null}}
 */
export function resolveWasmLaneConcurrency(laneCount, { env = process.env, budget = resolveHostResourceBudget({ env }) } = {}) {
    if (laneCount <= 1) {
        return { parallel: false, jobsPerLane: env.CARGO_BUILD_JOBS ? null : budget.cargoBuildJobs };
    }
    const slots = bookedWorkers(env, 'CARGO_BUILD_JOBS');
    if (env.CARGO_BUILD_JOBS && slots === null) {
        return { parallel: true, jobsPerLane: null };
    }
    const totalJobs = Math.min(slots ?? budget.cpuCount, budget.cargoBuildJobs ?? budget.cpuCount);
    if (totalJobs < laneCount) {
        return { parallel: false, jobsPerLane: totalJobs };
    }
    return {
        parallel: true,
        jobsPerLane: Math.floor(totalJobs / laneCount),
    };
}

/**
 * Parses CLI flags for `scripts/ensure-wasm-artifacts.mjs`.
 * @param {string[]} [argv]
 */
export function parseEnsureWasmArgs(argv = process.argv.slice(2)) {
    const supported = new Set(['--rebuild-all', '--restore-only', '--part=main', '--part=threads']);
    const unknown = argv.filter((arg) => !supported.has(arg));
    if (unknown.length > 0) {
        throw new Error(`Unsupported ensure-wasm-artifacts option(s): ${unknown.join(', ')}`);
    }
    return {
        rebuildAll: argv.includes('--rebuild-all'),
        restoreOnly: argv.includes('--restore-only'),
        part: argv.find((arg) => arg.startsWith('--part='))?.slice('--part='.length),
    };
}

/**
 * Groups stale artifacts that one Cargo invocation can build together (same
 * target, rustflags, features and target directory), then splits the groups
 * into lanes by resolved Cargo target directory. Cargo locks a target
 * directory, so lanes can build concurrently while groups inside a lane
 * build one after another.
 * @template {{artifact: import('./wasm-artifacts.mjs').IWasmArtifact}} TEntry
 * @param {TEntry[]} entries
 * @param {{defaultTargetDirectory: string | null, root: string}} options
 * @returns {Array<{groups: TEntry[][], targetDirectory: string}>}
 */
export function partitionWasmBuildLanes(entries, { defaultTargetDirectory, root }) {
    /** @type {Map<string, TEntry[]>} */
    const groups = new Map();
    for (const entry of entries) {
        const { artifact } = entry;
        const key = `${artifact.rustTarget}\0${JSON.stringify(artifact.rustflags)}\0${JSON.stringify(artifact.cargoFeatures ?? [])}\0${artifact.cargoTargetDir ?? ''}`;
        const existing = groups.get(key);
        if (existing) {
            existing.push(entry);
        } else {
            groups.set(key, [entry]);
        }
    }
    /** @type {Map<string, TEntry[][]>} */
    const lanes = new Map();
    for (const group of groups.values()) {
        const { cargoTargetDir } = group[0].artifact;
        const targetDirectory = cargoTargetDir ? path.resolve(root, cargoTargetDir) : defaultTargetDirectory;
        if (!targetDirectory) {
            throw new Error(`No Cargo target directory for ${group[0].artifact.label}`);
        }
        const lane = lanes.get(targetDirectory);
        if (lane) {
            lane.push(group);
        } else {
            lanes.set(targetDirectory, [group]);
        }
    }
    return [...lanes].map(([targetDirectory, laneGroups]) => ({
        groups: laneGroups,
        targetDirectory,
    }));
}

/**
 * Restores a built WASM artifact from the user-level cross-worktree cache
 * after validating the codec receipts, cached digest, lowered bulk-memory
 * constraint, and compiled ABI. Returns the staged digest on a hit.
 * @param {{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, cacheDir: string, cacheKey: string, root: string}} options
 * @returns {string | null}
 */
export function restoreCachedWasmArtifact({ artifact, cacheDir, cacheKey, root }) {
    const cacheBase = path.join(cacheDir, 'wasm', 'built', artifact.id, cacheKey);
    const cachedPath = `${cacheBase}.wasm`;
    const digestPath = `${cacheBase}.sha256`;
    const bytes = readLocalCacheFile(cachedPath);
    const digestBytes = readLocalCacheFile(digestPath);
    if (!bytes || !digestBytes) {
        return null;
    }
    const sha256 = sha256Hex(bytes);
    try {
        if (sha256 !== digestBytes.toString('utf8').trim()) {
            throw new Error('cached WASM differs from its recorded digest');
        }
        if (artifact.lowerBulkMemory) {
            const left = countWasmBulkMemory(bytes);
            if (left.copy + left.fill > 0) {
                throw new Error('bulk memory instructions present in cached artifact');
            }
        }
        assertWasmBinaryAbi(bytes, artifact.abi, artifact.label);
    } catch (error) {
        console.warn(`Discarding invalid cached ${artifact.label}: ${getCliErrorMessage(error)}`);
        rmSync(cachedPath, { force: true });
        rmSync(digestPath, { force: true });
        return null;
    }
    try {
        writeWasmFileAtomic(path.join(root, artifact.publicRelativePath), bytes);
        touchLocalCacheFile(cachedPath);
        return sha256;
    } catch (error) {
        console.warn(`Ignoring unusable cached ${artifact.label}: ${getCliErrorMessage(error)}`);
        return null;
    }
}

export const WASM_LOCAL_CACHE_KEEP_COUNT = 16;

/**
 * Stores the artifact and its staged digest in the user-level cache.
 * @param {{artifact: import('./wasm-artifacts.mjs').IWasmArtifact, bytes: Uint8Array, cacheDir: string, cacheKey: string, sha256: string}} options
 */
export function storeCachedWasmArtifact({ artifact, bytes, cacheDir, cacheKey, sha256 }) {
    const artifactCacheDir = path.join(cacheDir, 'wasm', 'built', artifact.id);
    const cacheBase = path.join(artifactCacheDir, cacheKey);
    // Publish the digest before the payload so concurrent readers never observe
    // a newly written `.wasm` without its companion `.sha256` file.
    if (writeLocalCacheFileAtomic(`${cacheBase}.sha256`, `${sha256}\n`) && writeLocalCacheFileAtomic(`${cacheBase}.wasm`, bytes)) {
        pruneLocalCacheDirectory(artifactCacheDir, {
            keepCount: WASM_LOCAL_CACHE_KEEP_COUNT,
            relatedExtensions: ['.sha256'],
            suffix: '.wasm',
        });
    }
}

/**
 * Builds the WASM files that are missing or were built from other
 * native sources, and fetches the prebuilt ones that are missing or differ from
 * their pin. Staged first-party files must pass ABI validation even when no
 * native/ sources are available.
 * `restoreOnly` restores from the local artifact cache without invoking Cargo.
 * `rebuildAll` builds every Cargo WASM artifact without restoring any from
 * the local artifact cache, so CI saves a complete Rust dependency cache.
 * `part` limits the build to the threaded engine or to all others, so CI can
 * compile the two on separate machines and join them through that cache.
 * @param {{rebuildAll?: boolean, restoreOnly?: boolean, part?: string, env?: NodeJS.ProcessEnv, root?: string}} [options]
 */
export async function ensureWasmArtifacts({ rebuildAll = false, restoreOnly = false, part, env = process.env, root = projectRoot } = {}) {
    if (env.EVB_CONSUME_WASM_TRANSFER === '1') {
        assertTransferredWasm(root);
        stageBrowserWasmCohorts(root);
        return;
    }
    await ensureBrowserWasmArtifacts({ env, part, rebuildAll, restoreOnly, root });
    if (!part) {
        stageBrowserWasmCohorts(root);
    }
}

/** @param {{env: NodeJS.ProcessEnv, part?: string, rebuildAll?: boolean, restoreOnly?: boolean, root?: string}} options */
async function ensureBrowserWasmArtifacts({ env, part, rebuildAll = false, restoreOnly = false, root = projectRoot }) {
    if (!existsSync(path.join(root, 'native', 'Cargo.toml'))) {
        assertWasmArtifactsCurrent(root);
        for (const artifact of WASM_ARTIFACTS) {
            const bytes = readFileSync(path.join(root, artifact.publicRelativePath));
            assertWasmBinaryAbi(bytes, artifact.abi, `${artifact.label} (${artifact.publicRelativePath})`);
        }
        return;
    }
    await ensurePrebuiltWasmFiles(root, { env });
    const localCacheDir = resolveLocalArtifactCacheDir(env);
    const stale = planNativeWasm(root, env, { rebuildAll, verifyAbi: true, localCacheDir }).filter(
        ({ artifact }) => !part || (part === 'threads') === (artifact.id === 'evb-engine-threads'),
    );
    if (stale.length === 0) {
        clearVerifiedWasmTransferReceipt(root);
        return;
    }

    /** @type {Record<string, {buildId: string, sha256: string}>} */
    const restoredRecords = {};
    /** @type {typeof stale} */
    const toBuild = [];
    let restoredAny = false;
    for (const entry of stale) {
        const { cacheKey } = entry;
        const sha256 =
            localCacheDir && cacheKey && !rebuildAll
                ? restoreCachedWasmArtifact({
                      artifact: entry.artifact,
                      cacheDir: localCacheDir,
                      cacheKey,
                      root,
                  })
                : null;
        if (sha256 && cacheKey) {
            clearVerifiedWasmTransferReceipt(root);
            restoredRecords[entry.artifact.id] = {
                buildId: entry.buildId,
                sha256,
            };
            restoredAny = true;
            console.log(`Restored cached ${entry.artifact.label} (${cacheKey.slice(0, 12)})`);
            continue;
        }
        toBuild.push(entry);
    }
    if (restoredAny) {
        mergeWasmStageRecords(root, restoredRecords);
    }
    if (toBuild.length === 0) {
        return;
    }
    if (restoreOnly) {
        const missing = toBuild.map(({ artifact }) => artifact.label).join(', ');
        throw new ArtifactCacheMissError(
            `WASM cache miss in --restore-only mode for: ${missing}. Run \`node scripts/ensure-wasm-artifacts.mjs\` to build and populate the cache.`,
        );
    }

    clearVerifiedWasmTransferReceipt(root);

    const defaultTargetDirectory = toBuild.some(({ artifact }) => !artifact.cargoTargetDir)
        ? resolveCargoTargetDirectory({
              manifestPath: 'native/Cargo.toml',
              projectRoot: root,
          })
        : null;
    const lanes = partitionWasmBuildLanes(toBuild, {
        defaultTargetDirectory,
        root,
    });

    const { parallel, jobsPerLane } = resolveWasmLaneConcurrency(lanes.length, { env });
    const runLane = async ({ groups, targetDirectory }) => {
        for (const group of groups) {
            if (group.length === 1) {
                await buildWasmArtifact(group[0].artifact, { jobs: jobsPerLane });
            } else {
                await buildWasmArtifactBatch(group, targetDirectory, { jobs: jobsPerLane });
            }
            /** @type {Record<string, {buildId: string, sha256: string}>} */
            const groupRecords = {};
            for (const { artifact, buildId, cacheKey } of group) {
                const bytes = readFileSync(path.join(root, artifact.publicRelativePath));
                const sha256 = sha256Hex(bytes);
                groupRecords[artifact.id] = {
                    buildId,
                    sha256,
                };
                if (localCacheDir && cacheKey) {
                    storeCachedWasmArtifact({
                        artifact,
                        bytes,
                        cacheDir: localCacheDir,
                        cacheKey,
                        sha256,
                    });
                }
            }
            mergeWasmStageRecords(root, groupRecords);
        }
    };

    if (parallel) {
        // Wait for every lane before reporting a failure, so no Cargo process is
        // left running unobserved.
        const results = await Promise.allSettled(lanes.map(runLane));
        const failure = results.find((result) => result.status === 'rejected');
        if (failure) {
            throw failure.reason;
        }
    } else {
        for (const lane of lanes) {
            await runLane(lane);
        }
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    Promise.resolve()
        .then(() => ensureWasmArtifacts(parseEnsureWasmArgs()))
        .catch((error) => {
            console.error(getCliErrorMessage(error));
            process.exitCode = getArtifactCliExitCode(error);
        });
}
