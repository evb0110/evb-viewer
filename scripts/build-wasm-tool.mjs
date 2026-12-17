import { getCliErrorMessage } from './lib/cli-error.mjs';
import { getCargoBuildEnvironment, getCargoRustflags } from './lib/build-environment.mjs';
import { spawn } from 'node:child_process';
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { countWasmBulkMemory, lowerWasmBulkMemory } from './lib/lower-wasm-bulk-memory.mjs';
import { assertWasmBinaryAbi, removeLinkedLibraryExports } from './lib/wasm-binary-abi.mjs';
import {
    discardCargoBuildFromOtherWrapperFlags,
    getCargoArtifactPath,
    parseCargoToolBuildRequest,
    resolveCargoTargetDirectory,
} from './cargo-artifacts.mjs';
import { getWasmArtifactsByCrateName } from './wasm-artifacts.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const usage = `Usage: node scripts/build-wasm-tool.mjs <tool> [--dry-run]

Builds the WASM files of a crate registered in scripts/wasm-artifacts.mjs,
one per registered Rust target.
Use --dry-run to resolve and print the build plans without invoking Cargo.`;

export function createWasmToolBuildPlan({ artifact, env = process.env, outputDir = undefined, projectRoot: root }) {
    const featureArgs = artifact.cargoFeatures?.length ? ['--features', artifact.cargoFeatures.join(',')] : [];
    const targetDirArgs = artifact.cargoTargetDir ? ['--target-dir', artifact.cargoTargetDir] : [];
    return {
        builtFileName: artifact.builtFileName,
        cargoArgs: [
            'build',
            '--manifest-path',
            artifact.manifestPath,
            '--release',
            '--locked',
            '--target',
            artifact.rustTarget,
            '--lib',
            ...featureArgs,
            ...targetDirArgs,
        ],
        ...(artifact.cargoTargetDir ? { cargoTargetDir: artifact.cargoTargetDir } : {}),
        destinationPath: outputDir
            ? path.join(outputDir, path.basename(artifact.publicRelativePath))
            : path.join(root, artifact.publicRelativePath),
        label: artifact.label,
        manifestPath: artifact.manifestPath,
        requiredExports: artifact.requiredExports,
        rustTarget: artifact.rustTarget,
        rustflags: getCargoRustflags({
            env,
            extraRustflags: artifact.rustflags,
            projectRoot: root,
        }),
    };
}

let partialSequence = 0;

/**
 * Publishes exactly the bytes that passed ABI validation.
 * @param {string} destinationPath
 * @param {Uint8Array<ArrayBuffer>} bytes
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 */
async function writeWasmArtifact(destinationPath, bytes, artifact) {
    assertWasmBinaryAbi(bytes, artifact.abi, `${artifact.label} (${path.relative(projectRoot, destinationPath)})`);
    await mkdir(path.dirname(destinationPath), { recursive: true });
    const partialPath = `${destinationPath}.${process.pid}.${++partialSequence}.partial`;
    try {
        await writeFile(partialPath, bytes);
        await rename(partialPath, destinationPath);
    } finally {
        await rm(partialPath, { force: true });
    }
}

/**
 * Stages a Cargo build, lowering bulk memory when configured.
 * @param {string} sourcePath
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 * @param {string} [destinationPath]
 */
export async function stageWasmArtifact(sourcePath, artifact, destinationPath = path.join(projectRoot, artifact.publicRelativePath)) {
    const input = await readFile(sourcePath);
    const original = ['evb-djvu', 'evb-engine'].includes(artifact.crateName) ? removeLinkedLibraryExports(input) : input;
    const { bytes, lowered } = artifact.lowerBulkMemory ? lowerWasmBulkMemory(original) : { bytes: original, lowered: null };
    if (lowered) {
        const left = countWasmBulkMemory(bytes);
        if (left.copy + left.fill > 0) {
            throw new Error(`${artifact.label} still has ${left.copy} memory.copy and ${left.fill} memory.fill after lowering`);
        }
        console.log(`Lowered ${lowered.copy} memory.copy and ${lowered.fill} memory.fill in ${artifact.label}`);
    }
    await writeWasmArtifact(destinationPath, bytes, artifact);
    console.log(`Staged ${artifact.label}: ${path.relative(projectRoot, destinationPath)} (${bytes.byteLength} bytes)`);
    return bytes;
}

function resolveTool(toolId) {
    const artifacts = getWasmArtifactsByCrateName(toolId);
    return {
        artifacts,
        tool: {
            crateName: toolId,
            familyId: toolId,
        },
    };
}

/**
 * Runs Cargo with inherited output and resolves when it exits successfully, so
 * builds in separate target directories can run at the same time.
 * @param {string[]} args
 * @param {{cwd: string, env: NodeJS.ProcessEnv}} options
 * @returns {Promise<void>}
 */
export function runCargo(args, { cwd, env }) {
    return new Promise((resolve, reject) => {
        /** @param {number | null} status @param {unknown} [cause] */
        const fail = (status, cause) =>
            reject(new Error(`cargo ${args.join(' ')} failed with status ${status ?? 'unknown'}`, cause ? { cause } : undefined));
        const child = spawn('cargo', args, {
            cwd,
            env,
            stdio: 'inherit',
        });
        child.once('error', (error) => fail(null, error));
        child.once('close', (status) => (status === 0 ? resolve() : fail(status)));
    });
}

/**
 * Builds one browser WASM file and stages it after ABI validation.
 * @param {import('./wasm-artifacts.mjs').IWasmArtifact} artifact
 * @param {{outputDir?: string}} [options]
 */
export async function buildWasmArtifact(artifact, { outputDir } = {}) {
    const plan = createWasmToolBuildPlan({
        artifact,
        outputDir,
        projectRoot,
    });
    const cargoTargetDirectory = artifact.cargoTargetDir
        ? path.resolve(projectRoot, artifact.cargoTargetDir)
        : resolveCargoTargetDirectory({
              manifestPath: plan.manifestPath,
              projectRoot,
          });
    const sourcePath = getCargoArtifactPath({
        fileName: plan.builtFileName,
        rustTarget: plan.rustTarget,
        targetDirectory: cargoTargetDirectory,
    });
    const { env } = getCargoBuildEnvironment({
        projectRoot,
        extraRustflags: artifact.rustflags,
    });
    discardCargoBuildFromOtherWrapperFlags({
        env,
        projectRoot,
        rustTarget: plan.rustTarget,
        targetDirectory: cargoTargetDirectory,
    });
    await runCargo(plan.cargoArgs, {
        cwd: projectRoot,
        env,
    });

    const wasmBytes = await stageWasmArtifact(sourcePath, artifact, plan.destinationPath);
    // Electron packages the same build from its own path.
    if (!outputDir && artifact.desktopRelativePath) {
        const desktopPath = path.join(projectRoot, artifact.desktopRelativePath);
        await writeWasmArtifact(desktopPath, wasmBytes, artifact);
        console.log(`Staged ${plan.label} for desktop: ${artifact.desktopRelativePath}`);
    }
}

export async function runWasmToolBuilder(argv = process.argv.slice(2)) {
    const request = parseCargoToolBuildRequest(argv, usage);
    if (request.help) {
        console.log(usage);
        return;
    }

    const { artifacts, tool } = await resolveTool(request.toolId);
    const outputDir = request.outputDir ? path.resolve(projectRoot, request.outputDir) : undefined;
    if (request.dryRun) {
        console.log(
            JSON.stringify(
                {
                    tool,
                    plans: artifacts.map((artifact) =>
                        createWasmToolBuildPlan({
                            artifact,
                            outputDir,
                            projectRoot,
                        }),
                    ),
                },
                null,
                2,
            ),
        );
        return;
    }
    for (const artifact of artifacts) {
        await buildWasmArtifact(artifact, { outputDir });
    }
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    await runWasmToolBuilder().catch((error) => {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    });
}
