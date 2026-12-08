import {execFileSync, spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync} from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {
    getCargoBuildEnvironment,
    getCargoConfigurationInputs,
    getCargoFingerprintEnvironment,
    getCargoRustflags,
} from './lib/build-environment.mjs';
import {getCliErrorMessage} from './lib/cli-error.mjs';
import {assertWasmBinaryAbi} from './lib/wasm-binary-abi.mjs';
import {WASM_TARGET, WASM_TARGET_RUSTFLAGS} from './wasm-artifacts.mjs';

/**
 * @typedef {{
 *   discardCargoBuildFromOtherWrapperFlags: (options: {env: NodeJS.ProcessEnv, projectRoot: string, rustTarget?: string, targetDirectory: string}) => void,
 *   getCargoArtifactPath: (options: {fileName: string, profile?: string, rustTarget?: string, targetDirectory: string}) => string,
 *   resolveCargoTargetDirectory: (options: {env?: NodeJS.ProcessEnv, manifestPath: string, projectRoot: string}) => string,
 * }} ICargoArtifactsModule
 */
/** @typedef {{computeNativeWasmBuildId: (projectRoot: string, crateName: string) => string}} INativeBuildIdModule */

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export const SCAN_PRIMITIVES_SIMD_ORACLE_PATH = '.tmp/wasm-tests/scan-primitives-simd-oracle.wasm';
export const SCAN_PRIMITIVES_SIMD_ORACLE_RECEIPT_PATH = '.tmp/wasm-tests/scan-primitives-simd-oracle.json';

const BUILT_FILE_NAME = 'scan_primitives.wasm';
const MANIFEST_PATH = 'native/Cargo.toml';
const CARGO_ARGS = [
    'rustc',
    '--locked',
    '--manifest-path',
    MANIFEST_PATH,
    '-p',
    'scan-primitives',
    '--release',
    '--target',
    WASM_TARGET,
    '--lib',
    '--features',
    'wasm-simd-oracle',
    '--crate-type',
    'cdylib',
];

/** @param {Uint8Array} bytes */
function sha256Hex(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} filePath @param {Uint8Array | string} content */
function writeFileAtomic(filePath, content) {
    mkdirSync(path.dirname(filePath), {recursive: true});
    const partialPath = `${filePath}.${process.pid}.partial`;
    try {
        writeFileSync(partialPath, content);
        renameSync(partialPath, filePath);
    } finally {
        rmSync(partialPath, {force: true});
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

/** @type {import('./lib/wasm-binary-abi.mjs').IWasmAbiSpec} */
const SIMD_ORACLE_ABI = {
    exports: {
        memory: {kind: 'memory'},
        evb_scan_simd_distance: {kind: 'func', params: [], results: ['i32']},
        evb_scan_simd_morphology: {kind: 'func', params: [], results: ['i32']},
        evb_scan_simd_background: {kind: 'func', params: [], results: ['i32']},
    },
    imports: [],
    memory: {direction: 'defined', shared: false, memory64: false},
};

/** @param {Uint8Array<ArrayBuffer>} bytes */
function assertSimdOracleModule(bytes) {
    assertWasmBinaryAbi(bytes, SIMD_ORACLE_ABI, `scan-primitives SIMD oracle (${SCAN_PRIMITIVES_SIMD_ORACLE_PATH})`);
}

/**
 * Binds the staged sidecar to `scan-primitives` sources, compiler version,
 * browser wrapper flags, Cargo configuration, and this build recipe.
 * @param {string} [root]
 * @param {NodeJS.ProcessEnv} [env]
 */
export async function computeScanPrimitivesSimdOracleIdentity(root = projectRoot, env = process.env) {
    const {computeNativeWasmBuildId} = /** @type {INativeBuildIdModule} */ (
        await import(new URL('./native-build-id.mjs', import.meta.url).href)
    );
    const sourceBuildId = computeNativeWasmBuildId(root, 'scan-primitives');
    const rustc = readRustcVersion(root, env);
    const rustflags = getCargoRustflags({
        env,
        extraRustflags: WASM_TARGET_RUSTFLAGS,
        projectRoot: root,
    });
    const fingerprintEnv = getCargoFingerprintEnvironment(env);
    const hash = createHash('sha256').update(
        JSON.stringify({
            cargoArgs: CARGO_ARGS,
            environment: fingerprintEnv,
            rustc,
            rustflags,
            sourceBuildId,
            target: WASM_TARGET,
        }),
    );
    for (const input of [
        ...getCargoConfigurationInputs({env, projectRoot: root}),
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
        hash.update(`${path.relative(root, input)}\0`)
            .update(readFileSync(input))
            .update('\0');
    }
    return {
        buildId: hash.digest('hex'),
        cargoArgs: CARGO_ARGS,
        rustc,
        rustflags,
        sourceBuildId,
        target: WASM_TARGET,
    };
}

/**
 * Reads the local stage receipt if and only if both build identity and staged
 * WASM digest match.
 * @param {string} [root]
 * @param {{env?: NodeJS.ProcessEnv}} [options]
 */
export async function readValidScanPrimitivesSimdOracleStage(root = projectRoot, {env = process.env} = {}) {
    const wasmPath = path.join(root, SCAN_PRIMITIVES_SIMD_ORACLE_PATH);
    const receiptPath = path.join(root, SCAN_PRIMITIVES_SIMD_ORACLE_RECEIPT_PATH);
    if (!existsSync(wasmPath) || !existsSync(receiptPath)) {
        return null;
    }
    try {
        const receipt = JSON.parse(readFileSync(receiptPath, 'utf8'));
        const identity = await computeScanPrimitivesSimdOracleIdentity(root, env);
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
 * Builds and atomically stages the test-only `scan-primitives` wasm32+simd128
 * oracle cdylib, reusing the existing stage when identity and digest match.
 * @param {{env?: NodeJS.ProcessEnv, root?: string}} [options]
 */
export async function buildScanPrimitivesSimdOracle({env = process.env, root = projectRoot} = {}) {
    const existing = await readValidScanPrimitivesSimdOracleStage(root, {env});
    if (existing) {
        console.log(
            `Reused scan-primitives SIMD oracle: ${SCAN_PRIMITIVES_SIMD_ORACLE_PATH} (${existing.bytes} bytes, sha256=${existing.sha256.slice(0, 12)})`,
        );
        return existing;
    }

    const {discardCargoBuildFromOtherWrapperFlags, getCargoArtifactPath, resolveCargoTargetDirectory} =
        /** @type {ICargoArtifactsModule} */ (await import(new URL('./cargo-artifacts.mjs', import.meta.url).href));
    const identity = await computeScanPrimitivesSimdOracleIdentity(root, env);
    const targetDirectory = resolveCargoTargetDirectory({
        env,
        manifestPath: MANIFEST_PATH,
        projectRoot: root,
    });
    const {env: buildEnv} = getCargoBuildEnvironment({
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

    const result = spawnSync('cargo', CARGO_ARGS, {
        cwd: root,
        env: buildEnv,
        stdio: 'inherit',
    });
    if (result.status !== 0) {
        throw new Error(`cargo ${CARGO_ARGS.join(' ')} failed with status ${result.status ?? 'unknown'}`);
    }

    const builtPath = getCargoArtifactPath({
        fileName: BUILT_FILE_NAME,
        rustTarget: WASM_TARGET,
        targetDirectory,
    });
    const bytes = readFileSync(builtPath);
    assertSimdOracleModule(bytes);
    const sha256 = sha256Hex(bytes);
    const stagedPath = path.join(root, SCAN_PRIMITIVES_SIMD_ORACLE_PATH);
    const receiptPath = path.join(root, SCAN_PRIMITIVES_SIMD_ORACLE_RECEIPT_PATH);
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
    console.log(
        `Staged scan-primitives SIMD oracle: ${SCAN_PRIMITIVES_SIMD_ORACLE_PATH} (${bytes.byteLength} bytes, sha256=${sha256.slice(0, 12)})`,
    );
    return {
        buildId: identity.buildId,
        bytes: bytes.byteLength,
        path: stagedPath,
        reused: false,
        sha256,
    };
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    try {
        if (process.argv.includes('--check')) {
            const valid = await readValidScanPrimitivesSimdOracleStage(projectRoot);
            if (!valid) {
                process.exitCode = 1;
            }
        } else {
            await buildScanPrimitivesSimdOracle();
        }
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
