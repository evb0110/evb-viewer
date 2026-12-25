import { getCliErrorMessage } from './lib/cli-error.mjs';
import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, readFileSync, rmSync } from 'node:fs';
import { chmod, mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { tsImport } from 'tsx/esm/api';
import {
    collectFiles,
    copyCargoArtifactVerified,
    collectCargoSourceInputs,
    computeCargoInputFingerprint,
    discardCargoBuildFromOtherWrapperFlags,
    getCargoArtifactPath,
    parseCargoTargetDirectory,
    readValidCargoBuildReceipt,
    writeCargoBuildReceipt,
} from './cargo-artifacts.mjs';
import { computeNativeBuildId, getNativeExternalBuildInputs } from './native-build-id.mjs';
import { getRequestedNativeRustTarget } from './native-rust-targets.mjs';
import {
    getCargoBuildEnvironment,
    getCargoConfigurationInputs,
    getCargoFingerprintEnvironment,
    readBuildEnvironment,
} from './lib/build-environment.mjs';
import {
    ArtifactCacheMissError,
    getArtifactCliExitCode,
    normalizeCacheInputLabel,
    normalizeProjectRootForCache,
    pruneLocalCacheDirectory,
    readLocalCacheFile,
    resolveLocalArtifactCacheDir,
    writeLocalCacheFileAtomic,
} from './lib/local-artifact-cache.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const usage = `Usage: node scripts/build-native-tool.mjs <tool...>|--all [--dry-run|--restore-only]

Builds one or more generated native tools from the canonical native resource manifest.
Use --dry-run to resolve and print the build plan without invoking Cargo.
Use --restore-only to restore from the local artifact cache and fail instead of compiling.`;

export function createNativeToolBuildPlan({ projectRoot: root, staticLinuxCrt = false, target, tool }) {
    const manifestPath = `native/${tool.crateName}/Cargo.toml`;
    const binaryName = `${tool.binaryName}${target.binaryExtension}`;
    return {
        binaryName,
        cargoArgs: [
            staticLinuxCrt ? 'rustc' : 'build',
            '--manifest-path',
            manifestPath,
            '--release',
            '--locked',
            ...target.cargoTargetArgs,
            '--bin',
            tool.binaryName,
            ...(staticLinuxCrt ? ['--', '-C', 'target-feature=+crt-static'] : []),
        ],
        destinationPath: path.join(root, '.tmp', tool.stagingName, target.platformArch, 'bin', binaryName),
        manifestPath,
        platform: target.platform,
        platformArch: target.platformArch,
        rustTarget: target.rustTarget,
    };
}

export function parseNativeToolBuildRequest(argv) {
    if (argv.includes('--help') || argv.includes('-h')) {
        return {
            dryRun: false,
            help: true,
            restoreOnly: false,
            toolIds: [],
        };
    }
    const dryRun = argv.includes('--dry-run');
    const restoreOnly = argv.includes('--restore-only');
    const all = argv.includes('--all');
    const unsupportedOptions = argv.filter(
        (argument) => argument.startsWith('-') && !['--all', '--dry-run', '--restore-only'].includes(argument),
    );
    const toolIds = argv.filter((argument) => !argument.startsWith('-'));
    if (unsupportedOptions.length > 0 || (all && toolIds.length > 0) || (!all && toolIds.length === 0)) {
        throw new Error(usage);
    }
    return {
        all,
        dryRun,
        help: false,
        restoreOnly,
        toolIds: [...new Set(toolIds)],
    };
}

async function resolveTools(request) {
    const { GENERATED_NATIVE_TOOL_RESOURCES, getGeneratedNativeToolResource } = await tsImport(
        './nativeResourceManifest.ts',
        import.meta.url,
    );
    return request.all ? [...GENERATED_NATIVE_TOOL_RESOURCES] : request.toolIds.map((toolId) => getGeneratedNativeToolResource(toolId));
}

function commandVersion(command) {
    const result = spawnSync(command, ['--version'], {
        cwd: projectRoot,
        encoding: 'utf8',
    });
    if (result.status !== 0) {
        throw new Error(`${command} --version failed with status ${result.status ?? 'unknown'}`);
    }
    return String(result.stdout).trim();
}

export { getCargoBuildEnvironment } from './lib/build-environment.mjs';

export { getCargoFingerprintEnvironment } from './lib/build-environment.mjs';

/**
 * Worktree-independent cache key for a native tool binary. Normalizes checkout
 * root paths in environment variables and external host config labels so
 * sibling worktrees share identical native binaries without recompiling.
 * @param {{
 *   cargoArgs: string[];
 *   environment: Record<string, string | undefined>;
 *   nativeBuildId: string;
 *   projectRoot: string;
 *   sourcePaths: string[];
 *   toolchain: {cargo: string; rustc: string; target: string};
 * }} options
 */
export async function computeNativeToolCacheKey({ cargoArgs, environment, nativeBuildId, projectRoot: root, sourcePaths, toolchain }) {
    const hash = createHash('sha256');
    hash.update(
        JSON.stringify({
            cargoArgs: normalizeProjectRootForCache(cargoArgs, root),
            environment: normalizeProjectRootForCache(environment, root),
            nativeBuildId,
            toolchain,
        }),
    );
    const files = await collectFiles(sourcePaths);
    const labeled = files
        .map((filePath) => ({
            filePath,
            label: normalizeCacheInputLabel(root, filePath),
        }))
        .sort((left, right) => left.label.localeCompare(right.label, 'en'));
    for (const { filePath, label } of labeled) {
        hash.update(label);
        hash.update('\0');
        hash.update(await readFile(filePath));
        hash.update('\0');
    }
    return hash.digest('hex');
}

/**
 * Restores a fingerprinted native binary from the user-level cross-worktree
 * cache after verifying its SHA-256 digest. Evicts corrupt entries and returns
 * `false` on miss.
 * @param {{
 *   cacheDir: string;
 *   cacheKey: string;
 *   plan: {
 *     binaryName: string;
 *     destinationPath: string;
 *     input: {fileCount: number; fingerprint: string};
 *     platform: string;
 *     platformArch: string;
 *     receiptPath: string;
 *     tool: {familyId: string};
 *   };
 *   toolchain: {cargo: string; rustc: string; target: string};
 * }} options
 */
export async function restoreCachedNativeTool({ cacheDir, cacheKey, plan, toolchain }) {
    const toolCacheDir = path.join(cacheDir, 'native', plan.platformArch, plan.tool.familyId);
    const binPath = path.join(toolCacheDir, `${cacheKey}.bin`);
    const shaPath = path.join(toolCacheDir, `${cacheKey}.sha256`);
    const bytes = readLocalCacheFile(binPath);
    const expectedShaRaw = readLocalCacheFile(shaPath);
    if (!bytes || !expectedShaRaw) {
        return false;
    }
    const expectedSha = expectedShaRaw.toString('utf8').trim();
    const actualSha = createHash('sha256').update(bytes).digest('hex');
    if (!expectedSha || actualSha !== expectedSha) {
        rmSync(binPath, { force: true });
        rmSync(shaPath, { force: true });
        return false;
    }
    const stageDir = path.dirname(plan.destinationPath);
    try {
        await mkdir(stageDir, { recursive: true });
        const temporaryPath = `${plan.destinationPath}.${process.pid}.${randomUUID()}.tmp`;
        try {
            await writeFile(temporaryPath, bytes);
            if (plan.platform !== 'win32') {
                await chmod(temporaryPath, 0o755);
            }
            await rename(temporaryPath, plan.destinationPath);
        } finally {
            await rm(temporaryPath, { force: true });
        }
        await writeCargoBuildReceipt({
            artifact: {
                byteLength: bytes.byteLength,
                sha256: actualSha,
            },
            binaryPath: plan.destinationPath,
            fileCount: plan.input.fileCount,
            fingerprint: plan.input.fingerprint,
            receiptPath: plan.receiptPath,
            toolchain,
        });
        return true;
    } catch (error) {
        console.warn(`Ignoring unusable cached ${plan.binaryName}: ${getCliErrorMessage(error)}`);
        return false;
    }
}

/**
 * Stores a freshly built native tool binary and its SHA-256 digest in the
 * user-level cross-worktree cache and prunes older revisions.
 * @param {{
 *   cacheDir: string;
 *   cacheKey: string;
 *   plan: {destinationPath: string; platformArch: string; tool: {familyId: string}};
 *   sha256Hex: string;
 * }} options
 */
export function storeCachedNativeTool({ cacheDir, cacheKey, plan, sha256Hex }) {
    const toolCacheDir = path.join(cacheDir, 'native', plan.platformArch, plan.tool.familyId);
    const binPath = path.join(toolCacheDir, `${cacheKey}.bin`);
    const shaPath = path.join(toolCacheDir, `${cacheKey}.sha256`);
    const bytes = readLocalCacheFile(plan.destinationPath);
    if (!bytes) {
        return;
    }
    // Publish the digest before the payload so concurrent readers never observe
    // a newly written `.bin` without its companion `.sha256` file.
    if (writeLocalCacheFileAtomic(shaPath, `${sha256Hex}\n`) && writeLocalCacheFileAtomic(binPath, bytes)) {
        pruneLocalCacheDirectory(toolCacheDir, {
            keepCount: 8,
            relatedExtensions: ['.sha256'],
            suffix: '.bin',
        });
    }
}

async function writeNativeBuildManifest(plans, target) {
    const manifestPath = path.join(projectRoot, '.tmp', 'native-build-manifest', `${target.platformArch}.json`);
    const manifest = {
        platformArch: target.platformArch,
        schemaVersion: 1,
        stagingRoots: plans.map((plan) =>
            path
                .relative(projectRoot, path.dirname(path.dirname(plan.destinationPath)))
                .split(path.sep)
                .join('/'),
        ),
        tools: plans.map((plan) => ({
            binaryPath: path.relative(projectRoot, plan.destinationPath).split(path.sep).join('/'),
            inputFingerprint: plan.input.fingerprint,
            toolId: plan.tool.familyId,
        })),
    };
    await mkdir(path.dirname(manifestPath), { recursive: true });
    const temporaryPath = `${manifestPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        await writeFile(temporaryPath, `${JSON.stringify(manifest, null, 2)}\n`);
        await rename(temporaryPath, manifestPath);
    } finally {
        await rm(temporaryPath, { force: true });
    }
}

function readPinnedToolchainChannel(root) {
    const channels = [];
    for (const candidate of [path.join(root, 'rust-toolchain.toml'), path.join(root, 'native', 'rust-toolchain.toml')]) {
        if (!existsSync(candidate)) {
            continue;
        }
        const match = /^\s*channel\s*=\s*"([^"]+)"/mu.exec(readFileSync(candidate, 'utf8'));
        if (!match?.[1]) {
            return null;
        }
        channels.push(match[1]);
    }
    if (channels.length === 0 || new Set(channels).size !== 1) {
        return null;
    }
    return channels[0];
}

function collectStaticCargoSourceInputs(root, manifestRelativePath) {
    const workspaceRoot = path.join(root, 'native');
    const workspaceManifestPath = path.join(workspaceRoot, 'Cargo.toml');
    const workspaceLockPath = path.join(workspaceRoot, 'Cargo.lock');
    if (!existsSync(workspaceManifestPath) || !existsSync(workspaceLockPath)) {
        return null;
    }
    const workspaceToml = readFileSync(workspaceManifestPath, 'utf8');
    const workspacePathDeps = new Map();
    for (const match of workspaceToml.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=\s*\{[^}\n]*\bpath\s*=\s*"([^"]+)"/gmu)) {
        if (match[1] && match[2]) {
            workspacePathDeps.set(match[1], path.resolve(workspaceRoot, match[2]));
        }
    }

    const sourceInputs = [workspaceManifestPath, workspaceLockPath];
    const workspaceToolchain = path.join(workspaceRoot, 'rust-toolchain.toml');
    if (existsSync(workspaceToolchain)) {
        sourceInputs.push(workspaceToolchain);
    }
    const pendingRoots = [path.resolve(root, path.dirname(manifestRelativePath))];
    const visitedRoots = new Set();
    while (pendingRoots.length > 0) {
        const packageRoot = pendingRoots.pop();
        if (!packageRoot || visitedRoots.has(packageRoot)) {
            continue;
        }
        visitedRoots.add(packageRoot);
        const manifestPath = path.join(packageRoot, 'Cargo.toml');
        const srcDir = path.join(packageRoot, 'src');
        if (!existsSync(manifestPath) || !existsSync(srcDir)) {
            return null;
        }
        sourceInputs.push(manifestPath, srcDir);
        const buildScript = path.join(packageRoot, 'build.rs');
        if (existsSync(buildScript)) {
            sourceInputs.push(buildScript);
        }
        const manifestText = readFileSync(manifestPath, 'utf8');
        for (const match of manifestText.matchAll(/\bpath\s*=\s*"([^"]+)"/gu)) {
            if (match[1]) {
                pendingRoots.push(path.resolve(packageRoot, match[1]));
            }
        }
        for (const match of manifestText.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=\s*\{[^}\n]*\bworkspace\s*=\s*true/gmu)) {
            const depRoot = match[1] ? workspacePathDeps.get(match[1]) : undefined;
            if (depRoot) {
                pendingRoots.push(depRoot);
            }
        }
    }
    for (const configPath of [path.join(workspaceRoot, '.cargo', 'config'), path.join(workspaceRoot, '.cargo', 'config.toml')]) {
        if (existsSync(configPath)) {
            sourceInputs.push(configPath);
        }
    }
    return [...new Set(sourceInputs)];
}

/**
 * Verifies staged cached native tool receipts against `rust-toolchain.toml`
 * and exact source/flag fingerprints without invoking `cargo` or `rustc`,
 * avoiding a cold `rustup` toolchain download on CI cache hits.
 * Falls back to `null` on any miss or mismatch.
 */
async function tryReuseFingerprintedNativeToolsWithoutCargo({ cargoEnvironment, plans, projectRoot: root, target }) {
    const pinnedChannel = readPinnedToolchainChannel(root);
    if (!pinnedChannel) {
        return null;
    }
    const expectedTarget = target.rustTarget ?? `${process.platform}-${process.arch}`;
    const environment = getCargoFingerprintEnvironment(cargoEnvironment.env);
    const verifiedPlans = [];
    for (const plan of plans) {
        const receiptPath = path.join(path.dirname(plan.destinationPath), '..', 'build-receipt.json');
        let rawReceipt;
        try {
            rawReceipt = JSON.parse(await readFile(receiptPath, 'utf8'));
        } catch {
            return null;
        }
        const toolchain = rawReceipt?.toolchain;
        if (
            !toolchain ||
            typeof toolchain.cargo !== 'string' ||
            typeof toolchain.rustc !== 'string' ||
            toolchain.target !== expectedTarget ||
            !toolchain.cargo.startsWith(`cargo ${pinnedChannel} `) ||
            !toolchain.rustc.startsWith(`rustc ${pinnedChannel} `)
        ) {
            return null;
        }
        const sourcePaths = collectStaticCargoSourceInputs(root, plan.manifestPath);
        if (!sourcePaths) {
            return null;
        }
        sourcePaths.push(...getNativeExternalBuildInputs(plan.tool.crateName).map((input) => path.join(root, input)));
        sourcePaths.push(
            ...['cargo-rustc-wrapper.mjs', 'cargo-rustc-wrapper.rs', 'cargo-rustc-launcher.mjs'].map((file) =>
                path.join(root, 'scripts', 'lib', file),
            ),
        );
        sourcePaths.push(
            ...getCargoConfigurationInputs({
                env: cargoEnvironment.env,
                projectRoot: root,
            }),
        );
        const input = await computeCargoInputFingerprint({
            cargoArgs: plan.cargoArgs,
            environment,
            projectRoot: root,
            sourcePaths: [...new Set(sourcePaths)],
            toolchain,
        });
        const receipt = await readValidCargoBuildReceipt({
            binaryPath: plan.destinationPath,
            fingerprint: input.fingerprint,
            receiptPath,
        });
        if (!receipt || receipt.inputFileCount !== input.fileCount) {
            return null;
        }
        verifiedPlans.push({
            ...plan,
            input,
            receipt,
            receiptPath,
        });
    }
    return verifiedPlans;
}

export async function runNativeToolBuilder(argv = process.argv.slice(2)) {
    const request = parseNativeToolBuildRequest(argv);
    if (request.help) {
        console.log(usage);
        return;
    }

    const target = getRequestedNativeRustTarget();
    if (!request.all && !request.toolIds.includes('windows-job-launcher')) {
        request.toolIds.push('windows-job-launcher');
    }
    const tools = await resolveTools(request);
    const staticLinuxCrt = target.platform === 'linux' && readBuildEnvironment(process.env).EVB_NATIVE_TARGET_PLATFORM !== undefined;
    const plans = tools.map((tool) => ({
        ...createNativeToolBuildPlan({
            projectRoot,
            staticLinuxCrt,
            target,
            tool,
        }),
        cargoTargetArgs: target.cargoTargetArgs,
        tool,
    }));
    if (request.dryRun) {
        console.log(
            JSON.stringify(
                {
                    cargoCommands: plans.map((plan) => plan.cargoArgs),
                    plans,
                },
                null,
                2,
            ),
        );
        return;
    }

    const cargoEnvironment = getCargoBuildEnvironment({ projectRoot });
    const fastReusedPlans = await tryReuseFingerprintedNativeToolsWithoutCargo({
        cargoEnvironment,
        plans,
        projectRoot,
        target,
    });
    if (fastReusedPlans) {
        for (const plan of fastReusedPlans) {
            console.log(`Reusing fingerprinted ${plan.binaryName} (${plan.input.fingerprint.slice(0, 12)}).`);
        }
        if (request.all) {
            await writeNativeBuildManifest(fastReusedPlans, target);
        }
        return;
    }

    // The engine links local path dependencies outside the workspace, including OCR inference.
    const metadataArgs = ['metadata', '--manifest-path', 'native/Cargo.toml', '--format-version', '1', '--locked'];
    const metadataResult = spawnSync('cargo', metadataArgs, {
        cwd: projectRoot,
        maxBuffer: 16 * 1024 * 1024,
        encoding: 'utf8',
        env: cargoEnvironment.env,
    });
    if (metadataResult.status !== 0) {
        throw new Error(`cargo ${metadataArgs.join(' ')} failed with status ${metadataResult.status ?? 'unknown'}`);
    }
    const metadata = JSON.parse(metadataResult.stdout);
    const cargoTargetDirectory = parseCargoTargetDirectory(metadataResult.stdout);
    const toolchain = {
        cargo: commandVersion('cargo'),
        rustc: commandVersion('rustc'),
        target: target.rustTarget ?? `${process.platform}-${process.arch}`,
    };
    const localCacheDir = resolveLocalArtifactCacheDir(process.env);
    const preparedPlans = await Promise.all(
        plans.map(async (plan) => {
            const sourcePaths = collectCargoSourceInputs(metadata, path.join(projectRoot, plan.manifestPath));
            sourcePaths.push(...getNativeExternalBuildInputs(plan.tool.crateName).map((input) => path.join(projectRoot, input)));
            sourcePaths.push(
                ...['cargo-rustc-wrapper.mjs', 'cargo-rustc-wrapper.rs', 'cargo-rustc-launcher.mjs'].map((file) =>
                    path.join(projectRoot, 'scripts', 'lib', file),
                ),
            );
            sourcePaths.push(
                ...getCargoConfigurationInputs({
                    env: cargoEnvironment.env,
                    projectRoot,
                }),
            );
            const environment = getCargoFingerprintEnvironment(cargoEnvironment.env);
            const input = await computeCargoInputFingerprint({
                cargoArgs: plan.cargoArgs,
                environment,
                projectRoot,
                sourcePaths,
                toolchain,
            });
            const receiptPath = path.join(path.dirname(plan.destinationPath), '..', 'build-receipt.json');
            const receipt = await readValidCargoBuildReceipt({
                binaryPath: plan.destinationPath,
                fingerprint: input.fingerprint,
                receiptPath,
            });
            const cacheKey =
                !receipt && localCacheDir
                    ? await computeNativeToolCacheKey({
                          cargoArgs: plan.cargoArgs,
                          environment,
                          nativeBuildId: computeNativeBuildId(projectRoot, plan.tool.crateName),
                          projectRoot,
                          sourcePaths,
                          toolchain,
                      })
                    : null;
            return {
                ...plan,
                cacheKey,
                input,
                receipt,
                receiptPath,
            };
        }),
    );
    for (const plan of preparedPlans.filter((candidate) => candidate.receipt)) {
        console.log(`Reusing fingerprinted ${plan.binaryName} (${plan.input.fingerprint.slice(0, 12)}).`);
    }
    const missingPlans = [];
    for (const plan of preparedPlans.filter((candidate) => !candidate.receipt)) {
        if (
            localCacheDir &&
            plan.cacheKey &&
            (await restoreCachedNativeTool({
                cacheDir: localCacheDir,
                cacheKey: plan.cacheKey,
                plan,
                toolchain,
            }))
        ) {
            console.log(`Restored cached ${plan.binaryName} for ${plan.platformArch} (${plan.cacheKey.slice(0, 12)}).`);
            continue;
        }
        missingPlans.push(plan);
    }
    if (missingPlans.length === 0) {
        if (request.all) {
            await writeNativeBuildManifest(preparedPlans, target);
        }
        return;
    }

    if (request.restoreOnly) {
        throw new ArtifactCacheMissError(
            `Native tool cache miss in --restore-only mode for: ${missingPlans.map((plan) => plan.binaryName).join(', ')}. ` +
                'Run `pnpm run build:native` to build and populate the cache.',
        );
    }

    console.log(`Building ${missingPlans.length} native tool(s) with shared metadata preparation; sccache ${cargoEnvironment.sccache}.`);
    for (const rustTarget of new Set(missingPlans.map((plan) => plan.rustTarget))) {
        discardCargoBuildFromOtherWrapperFlags({
            env: cargoEnvironment.env,
            projectRoot,
            rustTarget,
            targetDirectory: cargoTargetDirectory,
        });
    }
    const packageNameByManifest = new Map(
        metadata.packages
            .filter((pkg) => typeof pkg?.manifest_path === 'string' && typeof pkg?.name === 'string')
            .map((pkg) => [path.resolve(pkg.manifest_path), pkg.name]),
    );
    const buildIdEnvKey = (crateName) => `EVB_NATIVE_BUILD_ID_${crateName.toUpperCase().replace(/-/gu, '_')}`;

    // Batch plain `cargo build` plans sharing a target into one workspace
    // invocation so Cargo compiles shared crates and independent binaries in
    // parallel. `cargo rustc` plans (e.g. Linux static CRT) run individually.
    const batchedByTarget = new Map();
    const individualPlans = [];
    for (const plan of missingPlans) {
        const packageName = packageNameByManifest.get(path.resolve(projectRoot, plan.manifestPath));
        if (plan.cargoArgs[0] === 'build' && packageName) {
            const key = plan.rustTarget ?? '';
            const existing = batchedByTarget.get(key);
            if (existing) {
                existing.push({
                    packageName,
                    plan,
                });
            } else {
                batchedByTarget.set(key, [
                    {
                        packageName,
                        plan,
                    },
                ]);
            }
        } else {
            individualPlans.push(plan);
        }
    }

    for (const entries of batchedByTarget.values()) {
        if (entries.length === 1) {
            individualPlans.push(entries[0].plan);
            continue;
        }
        const first = entries[0].plan;
        const batchArgs = [
            'build',
            '--manifest-path',
            'native/Cargo.toml',
            '--release',
            '--locked',
            ...first.cargoTargetArgs,
            '--bins',
            ...entries.flatMap(({ packageName }) => ['-p', packageName]),
        ];
        const batchEnv = { ...cargoEnvironment.env };
        for (const { plan } of entries) {
            const buildId = computeNativeBuildId(projectRoot, plan.tool.crateName);
            batchEnv[buildIdEnvKey(plan.tool.crateName)] = buildId;
            if (plan.tool.crateName === 'pdf-search') {
                batchEnv.EVB_NATIVE_BUILD_ID = buildId;
            }
        }
        const result = spawnSync('cargo', batchArgs, {
            cwd: projectRoot,
            env: batchEnv,
            stdio: 'inherit',
        });
        if (result.status !== 0) {
            throw new Error(`cargo ${batchArgs.join(' ')} failed with status ${result.status ?? 'unknown'}`);
        }
    }

    for (const plan of individualPlans) {
        const buildId = computeNativeBuildId(projectRoot, plan.tool.crateName);
        const result = spawnSync('cargo', plan.cargoArgs, {
            cwd: projectRoot,
            env: {
                ...cargoEnvironment.env,
                EVB_NATIVE_BUILD_ID: buildId,
                [buildIdEnvKey(plan.tool.crateName)]: buildId,
            },
            stdio: 'inherit',
        });
        if (result.status !== 0) {
            throw new Error(`cargo ${plan.cargoArgs.join(' ')} failed with status ${result.status ?? 'unknown'}`);
        }
    }

    for (const plan of missingPlans) {
        const sourcePath = getCargoArtifactPath({
            fileName: plan.binaryName,
            rustTarget: plan.rustTarget,
            targetDirectory: cargoTargetDirectory,
        });
        const stageDir = path.dirname(plan.destinationPath);
        await mkdir(stageDir, { recursive: true });
        const stagedArtifact = await copyCargoArtifactVerified(sourcePath, plan.destinationPath, {
            ...(plan.platform !== 'win32' ? { mode: 0o755 } : {}),
        });
        await writeCargoBuildReceipt({
            artifact: stagedArtifact,
            binaryPath: plan.destinationPath,
            fileCount: plan.input.fileCount,
            fingerprint: plan.input.fingerprint,
            receiptPath: plan.receiptPath,
            toolchain,
        });
        if (localCacheDir && plan.cacheKey) {
            storeCachedNativeTool({
                cacheDir: localCacheDir,
                cacheKey: plan.cacheKey,
                plan,
                sha256Hex: stagedArtifact.sha256,
            });
        }
        console.log(
            `Staged ${plan.binaryName} for ${plan.platformArch}: ` +
                `${path.relative(projectRoot, plan.destinationPath)} (${stagedArtifact.sha256})`,
        );
    }
    if (request.all) {
        await writeNativeBuildManifest(preparedPlans, target);
    }
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    await runNativeToolBuilder().catch((error) => {
        console.error(getCliErrorMessage(error));
        process.exitCode = getArtifactCliExitCode(error);
    });
}
