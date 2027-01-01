import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, readFileSync, rmSync } from 'node:fs';
import { chmod, copyFile, mkdir, readdir, readFile, rename, rm, stat } from 'node:fs/promises';
import path from 'node:path';
import { hashCargoArtifact } from './lib/hash-cargo-artifact.mjs';
import { writeFileAtomic, writeFileAtomicSync } from './lib/local-artifact-cache.mjs';

export function parseCargoToolBuildRequest(argv, usage) {
    if (argv.includes('--help') || argv.includes('-h')) {
        return {
            dryRun: false,
            help: true,
        };
    }

    const dryRun = argv.includes('--dry-run');
    const outputDirArguments = argv.filter((arg) => arg.startsWith('--output-dir='));
    const outputDirArgument = outputDirArguments[0];
    const unsupportedOptions = argv.filter((arg) => arg.startsWith('-') && arg !== '--dry-run' && !arg.startsWith('--output-dir='));
    const positional = argv.filter((arg) => arg !== '--' && arg !== '--dry-run' && !arg.startsWith('--output-dir='));
    if (
        unsupportedOptions.length > 0 ||
        positional.length !== 1 ||
        outputDirArguments.length > 1 ||
        outputDirArgument === '--output-dir='
    ) {
        throw new Error(usage);
    }

    return {
        dryRun,
        help: false,
        ...(outputDirArgument ? { outputDir: outputDirArgument.slice('--output-dir='.length) } : {}),
        toolId: positional[0],
    };
}

export function parseCargoTargetDirectory(metadataOutput) {
    let metadata;
    try {
        metadata = JSON.parse(metadataOutput);
    } catch (error) {
        throw new Error('Cargo metadata returned invalid JSON', { cause: error });
    }

    if (typeof metadata?.target_directory !== 'string' || !path.isAbsolute(metadata.target_directory)) {
        throw new Error('Cargo metadata did not return an absolute target_directory');
    }

    return metadata.target_directory;
}

export function resolveCargoTargetDirectory({ env = process.env, manifestPath, projectRoot, runCommand = spawnSync }) {
    const cargoArgs = ['metadata', '--manifest-path', manifestPath, '--format-version', '1', '--no-deps'];
    const result = runCommand('cargo', cargoArgs, {
        cwd: projectRoot,
        encoding: 'utf8',
        env,
    });

    if (result.status !== 0) {
        throw new Error(`cargo ${cargoArgs.join(' ')} failed with status ${result.status ?? 'unknown'}: ${result.stderr ?? ''}`.trim());
    }

    return parseCargoTargetDirectory(result.stdout);
}

export function getCargoArtifactPath({ fileName, profile = 'release', rustTarget, targetDirectory }) {
    return path.join(targetDirectory, ...(rustTarget ? [rustTarget] : []), profile, fileName);
}

const WRAPPER_FLAG_KEYS = ['EVB_CARGO_RUSTFLAGS', 'EVB_CARGO_APPLE_RUSTFLAGS', 'EVB_CARGO_WASM_RUSTFLAGS'];
const WRAPPER_FILES = ['cargo-rustc-wrapper.mjs', 'cargo-rustc-wrapper.rs', 'cargo-rustc-launcher.mjs'];

/**
 * Replaces the checkout root in serialized wrapper flag values with a stable
 * placeholder so an APFS-cloned or reflinked `native/target` from another
 * worktree keeps its stamp identity when the effective flags match.
 * @param {string | null} value
 * @param {string} projectRoot
 */
function normalizeWrapperFlagRoot(value, projectRoot) {
    if (typeof value !== 'string' || !projectRoot) {
        return value;
    }
    const resolvedRoot = path.resolve(projectRoot);
    const candidates = [projectRoot, resolvedRoot, projectRoot.replaceAll('\\', '/'), resolvedRoot.replaceAll('\\', '/')];
    const roots = new Set();
    for (const candidate of candidates) {
        if (!candidate) {
            continue;
        }
        roots.add(candidate);
        roots.add(JSON.stringify(candidate).slice(1, -1));
    }
    const orderedRoots = [...roots].sort((left, right) => right.length - left.length);
    let normalized = value;
    for (const root of orderedRoots) {
        normalized = normalized.replaceAll(root, '<root>');
    }
    return normalized;
}

/**
 * Computes the normalized wrapper-flag identity hash used to guard a Cargo
 * profile directory against mixing objects built with different wrapper flags.
 * @param {{env: NodeJS.ProcessEnv, projectRoot: string}} options
 */
export function computeCargoWrapperFlagsIdentity({ env, projectRoot }) {
    const normalizedFlags = WRAPPER_FLAG_KEYS.map((key) => normalizeWrapperFlagRoot(env[key] ?? null, projectRoot));
    const hash = createHash('sha256').update(JSON.stringify(normalizedFlags));
    for (const file of WRAPPER_FILES) {
        hash.update(readFileSync(path.join(projectRoot, 'scripts', 'lib', file)));
    }
    return hash.digest('hex');
}

function resolveWrapperFlagsMirrorStampPath({ env, profileDirectory, projectRoot, targetDirectory }) {
    const mirrorRoot = env.EVB_WRAPPER_FLAGS_MIRROR_DIR?.trim();
    if (!mirrorRoot) {
        return null;
    }
    const relativeProfile = path.relative(path.resolve(targetDirectory), path.resolve(profileDirectory));
    if (!relativeProfile || relativeProfile.startsWith('..') || path.isAbsolute(relativeProfile)) {
        return null;
    }
    return path.join(path.resolve(projectRoot, mirrorRoot), relativeProfile, '.evb-wrapper-flags');
}

/**
 * Cargo decides what is fresh without seeing the flags the rustc wrapper adds,
 * so it keeps reusing crates compiled under other flags, such as ones from
 * before the toolchain paths were remapped. A target's release folder is kept
 * only while the wrapper and its flags are those it was built with.
 *
 * When `EVB_WRAPPER_FLAGS_MIRROR_DIR` is set (for CI caches where
 * `Swatinem/rust-cache` strips non-Cargo files directly under
 * `target/<profile>`), the stamp is mirrored outside `target/` inside the same
 * cache archive. A missing in-target stamp is restored only when the mirrored
 * stamp matches `identity`; a mismatched or missing mirror still discards the
 * profile directory.
 * @param {{env: NodeJS.ProcessEnv, projectRoot: string, rustTarget?: string, targetDirectory: string}} options
 */
export function discardCargoBuildFromOtherWrapperFlags({ env, projectRoot, rustTarget, targetDirectory }) {
    const identity = computeCargoWrapperFlagsIdentity({ env, projectRoot });
    const profileDirectory = path.dirname(
        getCargoArtifactPath({
            fileName: 'wrapper-flags',
            rustTarget,
            targetDirectory,
        }),
    );
    const stampPath = path.join(profileDirectory, '.evb-wrapper-flags');
    const mirrorStampPath = resolveWrapperFlagsMirrorStampPath({
        env,
        profileDirectory,
        projectRoot,
        targetDirectory,
    });

    let stampExists = false;
    try {
        const existingStamp = readFileSync(stampPath, 'utf8');
        stampExists = true;
        if (existingStamp === identity) {
            if (mirrorStampPath) {
                writeFileAtomicSync(mirrorStampPath, identity);
            }
            return;
        }
    } catch {
        // Missing or unreadable stamp: fall through to mirror check or refresh.
    }

    if (!stampExists && mirrorStampPath && existsSync(profileDirectory)) {
        try {
            if (readFileSync(mirrorStampPath, 'utf8') === identity) {
                writeFileAtomicSync(stampPath, identity);
                return;
            }
        } catch {
            // Missing or unreadable mirror stamp means the profile directory must be refreshed.
        }
    }

    rmSync(profileDirectory, {
        force: true,
        recursive: true,
    });
    writeFileAtomicSync(stampPath, identity);
    if (mirrorStampPath) {
        writeFileAtomicSync(mirrorStampPath, identity);
    }
}

export async function collectFiles(sourcePaths) {
    const files = [];

    async function visit(sourcePath) {
        const metadata = await stat(sourcePath);
        if (metadata.isDirectory()) {
            const entries = await readdir(sourcePath, { withFileTypes: true });
            await Promise.all(entries.map((entry) => visit(path.join(sourcePath, entry.name))));
            return;
        }
        if (metadata.isFile()) {
            files.push(sourcePath);
        }
    }

    await Promise.all(sourcePaths.map(visit));
    return files.sort();
}

export async function computeCargoInputFingerprint({ cargoArgs, environment = {}, projectRoot, sourcePaths, toolchain }) {
    const hash = createHash('sha256');
    hash.update(
        JSON.stringify({
            cargoArgs,
            environment,
            toolchain,
        }),
    );
    const files = await collectFiles(sourcePaths);
    for (const filePath of files) {
        const relativePath = path.relative(projectRoot, filePath).split(path.sep).join('/');
        hash.update(relativePath);
        hash.update('\0');
        hash.update(await readFile(filePath));
        hash.update('\0');
    }
    return {
        fileCount: files.length,
        fingerprint: hash.digest('hex'),
    };
}

export async function readValidCargoBuildReceipt({ binaryPath, fingerprint, receiptPath }) {
    try {
        const receipt = JSON.parse(await readFile(receiptPath, 'utf8'));
        if (receipt?.schemaVersion !== 1 || receipt.inputFingerprint !== fingerprint || receipt.binaryPath !== binaryPath) {
            return null;
        }
        const { byteLength, sha256 } = await hashCargoArtifact(binaryPath);
        if (receipt.artifact?.byteLength !== byteLength || receipt.artifact?.sha256 !== sha256) {
            return null;
        }
        return receipt;
    } catch (error) {
        if (error?.code === 'ENOENT' || error instanceof SyntaxError) {
            return null;
        }
        throw error;
    }
}

export async function writeCargoBuildReceipt({ artifact, binaryPath, fileCount, fingerprint, receiptPath, toolchain }) {
    const receipt = {
        artifact,
        binaryPath,
        inputFileCount: fileCount,
        inputFingerprint: fingerprint,
        schemaVersion: 1,
        toolchain,
    };
    await writeFileAtomic(receiptPath, `${JSON.stringify(receipt, null, 2)}\n`);
    return receipt;
}

export async function copyCargoArtifactVerified(sourcePath, destinationPath, { mode } = {}) {
    await mkdir(path.dirname(destinationPath), { recursive: true });
    const temporaryPath = `${destinationPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        await copyFile(sourcePath, temporaryPath);
        const [source, staged] = await Promise.all([hashCargoArtifact(sourcePath), hashCargoArtifact(temporaryPath)]);
        if (source.byteLength !== staged.byteLength || source.sha256 !== staged.sha256) {
            throw new Error(`Staged Cargo artifact does not match build output: ${destinationPath}`);
        }

        if (mode !== undefined) {
            await chmod(temporaryPath, mode);
        }
        await rename(temporaryPath, destinationPath);

        return source;
    } finally {
        await rm(temporaryPath, { force: true });
    }
}

function collectCargoPackageSourceInputs(workspaceRoot, packageRoots) {
    const sourceInputs = [path.join(workspaceRoot, 'Cargo.toml'), path.join(workspaceRoot, 'Cargo.lock')];
    const workspaceToolchain = path.join(workspaceRoot, 'rust-toolchain.toml');
    if (existsSync(workspaceToolchain)) {
        sourceInputs.push(workspaceToolchain);
    }
    for (const packageRoot of packageRoots) {
        sourceInputs.push(path.join(packageRoot, 'Cargo.toml'), path.join(packageRoot, 'src'));
        const buildScript = path.join(packageRoot, 'build.rs');
        if (existsSync(buildScript)) {
            sourceInputs.push(buildScript);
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
 * Resolves the transitive local crate closure for a workspace package from
 * `Cargo.toml` manifests alone (supporting both inline `path = "..."` and
 * `workspace = true` dependencies). Returns `null` if any referenced manifest
 * or `src/` directory is missing.
 * @param {string} workspaceRoot
 * @param {string} startPackageRoot
 * @returns {string[] | null}
 */
export function collectStaticCargoCrateRoots(workspaceRoot, startPackageRoot) {
    const resolvedWorkspaceRoot = path.resolve(workspaceRoot);
    const workspaceManifestPath = path.join(resolvedWorkspaceRoot, 'Cargo.toml');
    if (!existsSync(workspaceManifestPath)) {
        return null;
    }
    const workspaceToml = readFileSync(workspaceManifestPath, 'utf8');
    const workspacePathDeps = new Map();
    for (const match of workspaceToml.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=\s*\{[^}\n]*\bpath\s*=\s*"([^"]+)"/gmu)) {
        if (match[1] && match[2]) {
            workspacePathDeps.set(match[1], path.resolve(resolvedWorkspaceRoot, match[2]));
        }
    }

    const pendingRoots = [path.resolve(startPackageRoot)];
    const visitedRoots = new Set();
    while (pendingRoots.length > 0) {
        const packageRoot = pendingRoots.pop();
        if (!packageRoot || visitedRoots.has(packageRoot)) {
            continue;
        }
        const manifestPath = path.join(packageRoot, 'Cargo.toml');
        const srcDir = path.join(packageRoot, 'src');
        if (!existsSync(manifestPath) || !existsSync(srcDir)) {
            return null;
        }
        visitedRoots.add(packageRoot);
        const manifestText = readFileSync(manifestPath, 'utf8');
        for (const match of manifestText.matchAll(/\{[^}\n]*\bpath\s*=\s*"([^"]+)"/gu)) {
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
    return [...visitedRoots].sort();
}

/**
 * Collects source inputs for a workspace package without invoking `cargo metadata`.
 * @param {string} root
 * @param {string} manifestRelativePath
 * @returns {string[] | null}
 */
export function collectStaticCargoSourceInputs(root, manifestRelativePath) {
    const workspaceRoot = path.join(root, 'native');
    if (!existsSync(path.join(workspaceRoot, 'Cargo.lock'))) {
        return null;
    }
    const packageRoots = collectStaticCargoCrateRoots(workspaceRoot, path.resolve(root, path.dirname(manifestRelativePath)));
    return packageRoots ? collectCargoPackageSourceInputs(workspaceRoot, packageRoots) : null;
}

export function collectCargoSourceInputs(metadata, rootManifestPath) {
    if (!metadata || !Array.isArray(metadata.packages) || typeof metadata.workspace_root !== 'string') {
        throw new Error('Cargo metadata is missing packages or workspace_root');
    }
    const packagesByRoot = new Map(
        metadata.packages
            .filter((pkg) => typeof pkg?.manifest_path === 'string')
            .map((pkg) => [path.resolve(path.dirname(pkg.manifest_path)), pkg]),
    );
    const pendingRoots = [path.resolve(path.dirname(rootManifestPath))];
    const visitedRoots = new Set();
    const workspaceRoot = path.resolve(metadata.workspace_root);

    while (pendingRoots.length > 0) {
        const packageRoot = pendingRoots.pop();
        if (!packageRoot || visitedRoots.has(packageRoot)) {
            continue;
        }
        visitedRoots.add(packageRoot);
        const pkg = packagesByRoot.get(packageRoot);
        if (!pkg) {
            throw new Error(`Cargo metadata does not describe local package ${packageRoot}`);
        }
        for (const dependency of pkg.dependencies ?? []) {
            if (typeof dependency?.path === 'string') {
                pendingRoots.push(path.resolve(dependency.path));
            }
        }
    }
    return collectCargoPackageSourceInputs(workspaceRoot, visitedRoots);
}

async function newestSourceFile(sourcePaths) {
    let newest = null;
    async function visit(sourcePath) {
        let metadata;
        try {
            metadata = await stat(sourcePath);
        } catch (error) {
            if (error?.code === 'ENOENT') {
                return;
            }
            throw error;
        }
        if (metadata.isDirectory()) {
            const entries = await readdir(sourcePath, { withFileTypes: true });
            await Promise.all(entries.map((entry) => visit(path.join(sourcePath, entry.name))));
            return;
        }
        if (metadata.isFile() && (!newest || metadata.mtimeMs > newest.mtimeMs)) {
            newest = {
                mtimeMs: metadata.mtimeMs,
                path: sourcePath,
            };
        }
    }
    await Promise.all(sourcePaths.map(visit));
    return newest;
}

export async function assertStagedCargoArtifactFresh({ binaryPath, buildCommand, sourcePaths }) {
    const [binaryMetadata, newestSource] = await Promise.all([stat(binaryPath), newestSourceFile(sourcePaths)]);
    if (!newestSource) {
        throw new Error(`No native sources found for staged binary: ${binaryPath}`);
    }
    if (newestSource.mtimeMs > binaryMetadata.mtimeMs) {
        throw new Error(
            [
                `Stale staged release binary: ${binaryPath}`,
                `Newer native source: ${newestSource.path}`,
                `Run ${buildCommand} to rebuild and restage it.`,
            ].join('\n'),
        );
    }
    return {
        binaryMtimeMs: binaryMetadata.mtimeMs,
        newestSource,
    };
}
