import { execFileSync, spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
    getCargoBuildEnvironment,
    getCargoConfigurationInputs,
    getCargoFingerprintEnvironment,
    getCargoRustflags,
} from './lib/build-environment.mjs';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import {
    normalizeCacheInputLabel,
    normalizeProjectRootForCache,
    pruneLocalCacheDirectory,
    readLocalCacheFile,
    resolveLocalArtifactCacheDir,
    writeLocalCacheFileAtomic,
} from './lib/local-artifact-cache.mjs';
import { assertWasmBinaryAbi } from './lib/wasm-binary-abi.mjs';
import { WASM_TARGET, WASM_TARGET_RUSTFLAGS } from './wasm-artifacts.mjs';

/**
 * @typedef {{
 *   discardCargoBuildFromOtherWrapperFlags: (options: {env: NodeJS.ProcessEnv, projectRoot: string, rustTarget?: string, targetDirectory: string}) => void,
 *   getCargoArtifactPath: (options: {fileName: string, profile?: string, rustTarget?: string, targetDirectory: string}) => string,
 *   resolveCargoTargetDirectory: (options: {env?: NodeJS.ProcessEnv, manifestPath: string, projectRoot: string}) => string,
 * }} ICargoArtifactsModule
 */
/** @typedef {{computeNativeWasmBuildId: (projectRoot: string, crateName: string) => string}} INativeBuildIdModule */
/**
 * @typedef {{
 *   abi: import('./lib/wasm-binary-abi.mjs').IWasmAbiSpec,
 *   builtFileName: string,
 *   cargoArgs: string[],
 *   crateName: string,
 *   label: string,
 *   receiptPath: string,
 *   stagedPath: string,
 * }} ISimdOracleSpec
 */

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export const SCAN_PRIMITIVES_SIMD_ORACLE_PATH = '.tmp/wasm-tests/scan-primitives-simd-oracle.wasm';
export const SCAN_PRIMITIVES_SIMD_ORACLE_RECEIPT_PATH = '.tmp/wasm-tests/scan-primitives-simd-oracle.json';
export const EVB_ML_SIMD_ORACLE_PATH = '.tmp/wasm-tests/evb-ml-simd-oracle.wasm';
export const EVB_ML_SIMD_ORACLE_RECEIPT_PATH = '.tmp/wasm-tests/evb-ml-simd-oracle.json';

const MANIFEST_PATH = 'native/Cargo.toml';

/** @param {string} packageName @returns {string[]} */
function createOracleCargoArgs(packageName) {
    return [
        'rustc',
        '--locked',
        '--manifest-path',
        MANIFEST_PATH,
        '-p',
        packageName,
        '--release',
        '--target',
        WASM_TARGET,
        '--lib',
        '--features',
        'wasm-simd-oracle',
        '--crate-type',
        'cdylib',
    ];
}

/** @type {ISimdOracleSpec} */
const SCAN_PRIMITIVES_ORACLE_SPEC = {
    abi: {
        exports: {
            memory: { kind: 'memory' },
            evb_scan_simd_distance: { kind: 'func', params: [], results: ['i32'] },
            evb_scan_simd_morphology: { kind: 'func', params: [], results: ['i32'] },
            evb_scan_simd_background: { kind: 'func', params: [], results: ['i32'] },
        },
        imports: [],
        memory: { direction: 'defined', shared: false, memory64: false },
    },
    builtFileName: 'scan_primitives.wasm',
    cargoArgs: createOracleCargoArgs('scan-primitives'),
    crateName: 'scan-primitives',
    label: 'scan-primitives SIMD oracle',
    receiptPath: SCAN_PRIMITIVES_SIMD_ORACLE_RECEIPT_PATH,
    stagedPath: SCAN_PRIMITIVES_SIMD_ORACLE_PATH,
};

/** @type {ISimdOracleSpec} */
const EVB_ML_ORACLE_SPEC = {
    abi: {
        exports: {
            memory: { kind: 'memory' },
            evb_ml_simd_parity: { kind: 'func', params: [], results: ['i32'] },
        },
        imports: [],
        memory: { direction: 'defined', shared: false, memory64: false },
    },
    builtFileName: 'evb_ml.wasm',
    cargoArgs: createOracleCargoArgs('evb-ml'),
    crateName: 'evb-ml',
    label: 'evb-ml SIMD oracle',
    receiptPath: EVB_ML_SIMD_ORACLE_RECEIPT_PATH,
    stagedPath: EVB_ML_SIMD_ORACLE_PATH,
};

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} filePath @param {Uint8Array | string} content */
function writeFileAtomic(filePath, content) {
    mkdirSync(path.dirname(filePath), { recursive: true });
    const partialPath = `${filePath}.${process.pid}.${randomUUID()}.partial`;
    try {
        writeFileSync(partialPath, content);
        renameSync(partialPath, filePath);
    } finally {
        rmSync(partialPath, { force: true });
    }
}

/** @param {string} root @param {NodeJS.ProcessEnv} env */
function readRustcVersion(root, env) {
    return execFileSync(env.RUSTC || 'rustc', ['-vV'], {
        cwd: root,
        encoding: 'utf8',
        env,
    }).trim();
}

/**
 * Binds a staged SIMD oracle sidecar to its crate sources, compiler version,
 * browser wrapper flags, Cargo configuration, and this build recipe.
 * @param {ISimdOracleSpec} spec
 * @param {string} [root]
 * @param {NodeJS.ProcessEnv} [env]
 * @param {{normalizeRoot?: boolean}} [options]
 */
async function computeSimdOracleIdentity(spec, root = projectRoot, env = process.env, { normalizeRoot = false } = {}) {
    const { computeNativeWasmBuildId } = /** @type {INativeBuildIdModule} */ (
        await import(new URL('./native-build-id.mjs', import.meta.url).href)
    );
    const sourceBuildId = computeNativeWasmBuildId(root, spec.crateName);
    const rustc = readRustcVersion(root, env);
    const rustflags = getCargoRustflags({
        env,
        extraRustflags: WASM_TARGET_RUSTFLAGS,
        projectRoot: root,
    });
    const fingerprintEnv = getCargoFingerprintEnvironment(env);
    const hash = createHash('sha256').update(
        JSON.stringify({
            cargoArgs: normalizeRoot ? normalizeProjectRootForCache(spec.cargoArgs, root) : spec.cargoArgs,
            environment: normalizeRoot ? normalizeProjectRootForCache(fingerprintEnv, root) : fingerprintEnv,
            rustc,
            rustflags: normalizeRoot ? normalizeProjectRootForCache(rustflags, root) : rustflags,
            sourceBuildId,
            target: WASM_TARGET,
        }),
    );
    for (const input of [
        ...getCargoConfigurationInputs({ env, projectRoot: root }),
        path.join(root, 'native', 'rust-toolchain.toml'),
        path.join(root, 'scripts', 'build-scan-primitives-simd-oracle.mjs'),
        path.join(root, 'scripts', 'wasm-artifacts.mjs'),
        path.join(root, 'scripts', 'lib', 'build-environment.mjs'),
        path.join(root, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
        path.join(root, 'scripts', 'lib', 'cargo-rustc-wrapper.rs'),
        path.join(root, 'scripts', 'lib', 'cargo-rustc-launcher.mjs'),
    ]) {
        if (!existsSync(input)) {
            continue;
        }
        const label = normalizeRoot ? normalizeCacheInputLabel(root, input) : path.relative(root, input);
        hash.update(`${label}\0`).update(readFileSync(input)).update('\0');
    }
    return {
        buildId: hash.digest('hex'),
        cargoArgs: spec.cargoArgs,
        rustc,
        rustflags,
        sourceBuildId,
        target: WASM_TARGET,
    };
}

/**
 * Reads a local stage receipt if and only if both build identity and staged
 * WASM digest match.
 * @param {ISimdOracleSpec} spec
 * @param {string} [root]
 * @param {{env?: NodeJS.ProcessEnv}} [options]
 */
async function readValidSimdOracleStage(spec, root = projectRoot, { env = process.env } = {}) {
    const wasmPath = path.join(root, spec.stagedPath);
    const receiptPath = path.join(root, spec.receiptPath);
    if (!existsSync(wasmPath) || !existsSync(receiptPath)) {
        return null;
    }
    try {
        const receipt = JSON.parse(readFileSync(receiptPath, 'utf8'));
        const identity = await computeSimdOracleIdentity(spec, root, env);
        if (
            receipt?.schemaVersion !== 1 ||
            receipt.buildId !== identity.buildId ||
            receipt.sourceBuildId !== identity.sourceBuildId ||
            receipt.rustc !== identity.rustc ||
            receipt.target !== identity.target ||
            typeof receipt.sha256 !== 'string' ||
            !Number.isSafeInteger(receipt.bytes)
        ) {
            return null;
        }
        const bytes = readFileSync(wasmPath);
        const actualSha256 = sha256Hex(bytes);
        if (bytes.byteLength !== receipt.bytes || actualSha256 !== receipt.sha256) {
            return null;
        }
        return {
            buildId: identity.buildId,
            bytes: bytes.byteLength,
            path: wasmPath,
            reused: true,
            sha256: actualSha256,
        };
    } catch {
        return null;
    }
}

/**
 * Restores a SIMD oracle from the user-level cross-worktree cache if present and valid.
 * @param {ISimdOracleSpec} spec
 * @param {{env?: NodeJS.ProcessEnv, root?: string}} [options]
 */
async function restoreCachedSimdOracle(spec, { env = process.env, root = projectRoot } = {}) {
    const existing = await readValidSimdOracleStage(spec, root, { env });
    if (existing) {
        console.log(`Reused ${spec.label}: ${spec.stagedPath} (${existing.bytes} bytes, sha256=${existing.sha256.slice(0, 12)})`);
        return existing;
    }
    const localCacheDir = resolveLocalArtifactCacheDir(env);
    if (!localCacheDir) {
        return null;
    }
    const [identity, cacheIdentity] = await Promise.all([
        computeSimdOracleIdentity(spec, root, env),
        computeSimdOracleIdentity(spec, root, env, { normalizeRoot: true }),
    ]);
    const cacheBase = path.join(localCacheDir, 'wasm', 'simd-oracle', spec.crateName, cacheIdentity.buildId);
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
            throw new Error('cached SIMD oracle differs from its recorded digest');
        }
        assertWasmBinaryAbi(new Uint8Array(bytes), spec.abi, `${spec.label} (${spec.stagedPath})`);
    } catch (error) {
        console.warn(`Discarding invalid cached ${spec.label}: ${getCliErrorMessage(error)}`);
        rmSync(cachedPath, { force: true });
        rmSync(digestPath, { force: true });
        return null;
    }
    const stagedPath = path.join(root, spec.stagedPath);
    const receiptPath = path.join(root, spec.receiptPath);
    writeFileAtomic(stagedPath, bytes);
    writeFileAtomic(
        receiptPath,
        `${JSON.stringify(
            {
                schemaVersion: 1,
                buildId: identity.buildId,
                sourceBuildId: identity.sourceBuildId,
                rustc: identity.rustc,
                target: identity.target,
                rustflags: identity.rustflags,
                cargoArgs: identity.cargoArgs,
                bytes: bytes.byteLength,
                sha256,
            },
            null,
            2,
        )}\n`,
    );
    console.log(`Restored cached ${spec.label}: ${spec.stagedPath} (${bytes.byteLength} bytes, sha256=${sha256.slice(0, 12)})`);
    return {
        buildId: identity.buildId,
        bytes: bytes.byteLength,
        path: stagedPath,
        reused: true,
        sha256,
    };
}

/**
 * Builds and atomically stages a test-only wasm32+simd128 oracle cdylib,
 * reusing the existing stage or local cross-worktree cache when identity and digest match.
 * @param {ISimdOracleSpec} spec
 * @param {{env?: NodeJS.ProcessEnv, root?: string}} [options]
 */
async function buildSimdOracle(spec, { env = process.env, root = projectRoot } = {}) {
    const restored = await restoreCachedSimdOracle(spec, { env, root });
    if (restored) {
        return restored;
    }

    const { discardCargoBuildFromOtherWrapperFlags, getCargoArtifactPath, resolveCargoTargetDirectory } =
        /** @type {ICargoArtifactsModule} */ (await import(new URL('./cargo-artifacts.mjs', import.meta.url).href));
    const identity = await computeSimdOracleIdentity(spec, root, env);
    const targetDirectory = resolveCargoTargetDirectory({
        env,
        manifestPath: MANIFEST_PATH,
        projectRoot: root,
    });
    const { env: buildEnv } = getCargoBuildEnvironment({
        env,
        extraRustflags: WASM_TARGET_RUSTFLAGS,
        projectRoot: root,
    });
    discardCargoBuildFromOtherWrapperFlags({
        env: buildEnv,
        projectRoot: root,
        rustTarget: WASM_TARGET,
        targetDirectory,
    });

    const result = spawnSync('cargo', spec.cargoArgs, {
        cwd: root,
        env: buildEnv,
        stdio: 'inherit',
    });
    if (result.status !== 0) {
        throw new Error(`cargo ${spec.cargoArgs.join(' ')} failed with status ${result.status ?? 'unknown'}`);
    }

    const builtPath = getCargoArtifactPath({
        fileName: spec.builtFileName,
        rustTarget: WASM_TARGET,
        targetDirectory,
    });
    const bytes = readFileSync(builtPath);
    assertWasmBinaryAbi(bytes, spec.abi, `${spec.label} (${spec.stagedPath})`);
    const sha256 = sha256Hex(bytes);
    const stagedPath = path.join(root, spec.stagedPath);
    const receiptPath = path.join(root, spec.receiptPath);
    writeFileAtomic(stagedPath, bytes);
    writeFileAtomic(
        receiptPath,
        `${JSON.stringify(
            {
                schemaVersion: 1,
                buildId: identity.buildId,
                sourceBuildId: identity.sourceBuildId,
                rustc: identity.rustc,
                target: identity.target,
                rustflags: identity.rustflags,
                cargoArgs: identity.cargoArgs,
                bytes: bytes.byteLength,
                sha256,
            },
            null,
            2,
        )}\n`,
    );
    const localCacheDir = resolveLocalArtifactCacheDir(env);
    if (localCacheDir) {
        const cacheIdentity = await computeSimdOracleIdentity(spec, root, env, { normalizeRoot: true });
        const oracleCacheDir = path.join(localCacheDir, 'wasm', 'simd-oracle', spec.crateName);
        const cacheBase = path.join(oracleCacheDir, cacheIdentity.buildId);
        // Publish the digest before the payload so concurrent readers never
        // observe a newly written `.wasm` without its companion `.sha256` file.
        if (writeLocalCacheFileAtomic(`${cacheBase}.sha256`, `${sha256}\n`) && writeLocalCacheFileAtomic(`${cacheBase}.wasm`, bytes)) {
            pruneLocalCacheDirectory(oracleCacheDir, {
                keepCount: 32,
                relatedExtensions: ['.sha256'],
                suffix: '.wasm',
            });
        }
    }
    console.log(`Staged ${spec.label}: ${spec.stagedPath} (${bytes.byteLength} bytes, sha256=${sha256.slice(0, 12)})`);
    return {
        buildId: identity.buildId,
        bytes: bytes.byteLength,
        path: stagedPath,
        reused: false,
        sha256,
    };
}

/** @param {string} [root] @param {NodeJS.ProcessEnv} [env] */
export async function computeScanPrimitivesSimdOracleIdentity(root = projectRoot, env = process.env) {
    return computeSimdOracleIdentity(SCAN_PRIMITIVES_ORACLE_SPEC, root, env);
}

/** @param {string} [root] @param {{env?: NodeJS.ProcessEnv}} [options] */
export async function readValidScanPrimitivesSimdOracleStage(root = projectRoot, options = {}) {
    return readValidSimdOracleStage(SCAN_PRIMITIVES_ORACLE_SPEC, root, options);
}

/** @param {{env?: NodeJS.ProcessEnv, root?: string}} [options] */
export async function buildScanPrimitivesSimdOracle(options = {}) {
    return buildSimdOracle(SCAN_PRIMITIVES_ORACLE_SPEC, options);
}

/** @param {string} [root] @param {{env?: NodeJS.ProcessEnv}} [options] */
export async function readValidEvbMlSimdOracleStage(root = projectRoot, options = {}) {
    return readValidSimdOracleStage(EVB_ML_ORACLE_SPEC, root, options);
}

/** @param {{env?: NodeJS.ProcessEnv, root?: string}} [options] */
export async function buildEvbMlSimdOracle(options = {}) {
    return buildSimdOracle(EVB_ML_ORACLE_SPEC, options);
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    try {
        if (process.argv.includes('--check')) {
            const [scanValid, mlValid] = await Promise.all([
                readValidScanPrimitivesSimdOracleStage(projectRoot),
                readValidEvbMlSimdOracleStage(projectRoot),
            ]);
            if (!scanValid || !mlValid) {
                process.exitCode = 1;
            }
        } else if (process.argv.includes('--restore-only')) {
            for (const spec of [SCAN_PRIMITIVES_ORACLE_SPEC, EVB_ML_ORACLE_SPEC]) {
                const restored = await restoreCachedSimdOracle(spec);
                if (!restored) {
                    console.log(`Skipped ${spec.label}: not in local cache (--restore-only).`);
                }
            }
        } else {
            await buildScanPrimitivesSimdOracle();
            await buildEvbMlSimdOracle();
        }
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
