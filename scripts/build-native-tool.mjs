import {getCliErrorMessage} from './lib/cli-error.mjs';
import {spawnSync} from 'node:child_process';
import {chmod, mkdir, rename, rm, writeFile} from 'node:fs/promises';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {tsImport} from 'tsx/esm/api';
import {
    copyCargoArtifactVerified,
    collectCargoSourceInputs,
    computeCargoInputFingerprint,
    discardCargoBuildFromOtherWrapperFlags,
    getCargoArtifactPath,
    parseCargoTargetDirectory,
    readValidCargoBuildReceipt,
    writeCargoBuildReceipt,
} from './cargo-artifacts.mjs';
import {computeNativeBuildId, getNativeExternalBuildInputs} from './native-build-id.mjs';
import {getRequestedNativeRustTarget} from './native-rust-targets.mjs';
import {
    getCargoBuildEnvironment,
    getCargoConfigurationInputs,
    getCargoFingerprintEnvironment,
    readBuildEnvironment,
} from './lib/build-environment.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const usage = `Usage: node scripts/build-native-tool.mjs <tool...>|--all [--dry-run]

Builds one or more generated native tools from the canonical native resource manifest.
Use --dry-run to resolve and print the build plan without invoking Cargo.`;

export function createNativeToolBuildPlan({projectRoot: root, staticLinuxCrt = false, target, tool}) {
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
            ...(staticLinuxCrt ? ['--bin', tool.binaryName, '--', '-C', 'target-feature=+crt-static'] : []),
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
            toolIds: [],
        };
    }
    const dryRun = argv.includes('--dry-run');
    const all = argv.includes('--all');
    const unsupportedOptions = argv.filter((argument) => argument.startsWith('-') && !['--all', '--dry-run'].includes(argument));
    const toolIds = argv.filter((argument) => !argument.startsWith('-'));
    if (unsupportedOptions.length > 0 || (all && toolIds.length > 0) || (!all && toolIds.length === 0)) {
        throw new Error(usage);
    }
    return {
        all,
        dryRun,
        help: false,
        toolIds: [...new Set(toolIds)],
    };
}

// Dev/benchmark/oracle-only native binaries that are retired from desktop packaging
// (`--all`) but remain buildable on demand via `node scripts/build-native-tool.mjs <tool>`.
const DEV_ONLY_NATIVE_TOOLS = new Map([
    [
        'pdf-image-combine',
        {
            binaryName: 'evb-pdf-image-combine',
            crateName: 'pdf-image-combine',
            familyId: 'pdf-image-combine',
            stagingName: 'pdf-image-combine',
        },
    ],
    [
        'scan-cleanup',
        {
            binaryName: 'evb-scan-cleanup',
            crateName: 'scan-cleanup',
            familyId: 'scan-cleanup',
            stagingName: 'scan-cleanup',
        },
    ],
]);

async function resolveTools(request) {
    const {GENERATED_NATIVE_TOOL_RESOURCES, getGeneratedNativeToolResource} = await tsImport(
        './nativeResourceManifest.ts',
        import.meta.url,
    );
    return request.all
        ? [...GENERATED_NATIVE_TOOL_RESOURCES]
        : request.toolIds.map((toolId) => DEV_ONLY_NATIVE_TOOLS.get(toolId) ?? getGeneratedNativeToolResource(toolId));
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

export {getCargoBuildEnvironment} from './lib/build-environment.mjs';

export {getCargoFingerprintEnvironment} from './lib/build-environment.mjs';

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
    await mkdir(path.dirname(manifestPath), {recursive: true});
    const temporaryPath = `${manifestPath}.${process.pid}.tmp`;
    await writeFile(temporaryPath, `${JSON.stringify(manifest, null, 2)}\n`);
    await rename(temporaryPath, manifestPath);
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

    const cargoEnvironment = getCargoBuildEnvironment({projectRoot});
    const metadataArgs = ['metadata', '--manifest-path', 'native/Cargo.toml', '--format-version', '1', '--no-deps'];
    const metadataResult = spawnSync('cargo', metadataArgs, {
        cwd: projectRoot,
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
            return {
                ...plan,
                input,
                receipt,
                receiptPath,
            };
        }),
    );
    const missingPlans = preparedPlans.filter((plan) => !plan.receipt);
    for (const plan of preparedPlans.filter((candidate) => candidate.receipt)) {
        console.log(`Reusing fingerprinted ${plan.binaryName} (${plan.input.fingerprint.slice(0, 12)}).`);
    }
    if (missingPlans.length === 0) {
        if (request.all) {
            await writeNativeBuildManifest(preparedPlans, target);
        }
        return;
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
            ...entries.flatMap(({packageName}) => ['-p', packageName]),
        ];
        const batchEnv = {...cargoEnvironment.env};
        for (const {plan} of entries) {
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
        await rm(stageDir, {
            recursive: true,
            force: true,
        });
        await mkdir(stageDir, {recursive: true});
        const stagedArtifact = await copyCargoArtifactVerified(sourcePath, plan.destinationPath);
        if (plan.platform !== 'win32') {
            await chmod(plan.destinationPath, 0o755);
        }
        await writeCargoBuildReceipt({
            artifact: stagedArtifact,
            binaryPath: plan.destinationPath,
            fileCount: plan.input.fileCount,
            fingerprint: plan.input.fingerprint,
            receiptPath: plan.receiptPath,
            toolchain,
        });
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
        process.exitCode = 1;
    });
}
