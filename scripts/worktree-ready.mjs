import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from './lib/cli-error.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export const SEEDABLE_CACHE_PATHS = ['.devkit/cache/typecheck', '.devkit/cache/depcruise', '.devkit/cache/stylelint', 'native/target'];

/**
 * Parses `git worktree list --porcelain` output and returns the first worktree path (primary checkout).
 * @param {string} porcelainOutput
 * @returns {string | null}
 */
export function parsePrimaryWorktreePath(porcelainOutput) {
    for (const line of porcelainOutput.split(/\r?\n/u)) {
        if (line.startsWith('worktree ')) {
            const worktreePath = line.slice('worktree '.length).trim();
            if (worktreePath) {
                return worktreePath;
            }
        }
    }
    return null;
}

/**
 * Returns the primary checkout path if `root` is a linked git worktree, otherwise null.
 * @param {string} [root]
 * @returns {string | null}
 */
export function resolvePrimaryCheckoutPath(root = projectRoot) {
    const result = spawnSync('git', ['worktree', 'list', '--porcelain'], {
        cwd: root,
        encoding: 'utf8',
        stdio: 'pipe',
    });
    if (result.status !== 0) {
        return null;
    }
    const primary = parsePrimaryWorktreePath(result.stdout ?? '');
    if (!primary) {
        return null;
    }
    return path.resolve(primary) === path.resolve(root) ? null : path.resolve(primary);
}

/**
 * Builds the copy-on-write clone command for a platform, or null if unsupported.
 * @param {string} sourcePath
 * @param {string} destinationPath
 * @param {NodeJS.Platform} [platform]
 * @returns {{command: string, args: string[]} | null}
 */
export function buildCowCloneCommand(sourcePath, destinationPath, platform = process.platform) {
    if (platform === 'darwin') {
        return {
            command: 'cp',
            args: ['-c', '-R', sourcePath, destinationPath],
        };
    }
    if (platform === 'linux') {
        return {
            command: 'cp',
            args: ['-R', '--reflink=auto', sourcePath, destinationPath],
        };
    }
    return null;
}

/**
 * Seeds missing local caches from the primary checkout via CoW clone when both paths live on the same volume.
 * @param {{
 *   primaryRoot: string | null,
 *   root?: string,
 *   platform?: NodeJS.Platform,
 *   relativePaths?: readonly string[],
 *   cloneFn?: (sourcePath: string, destinationPath: string, platform: NodeJS.Platform) => boolean,
 * }} options
 * @returns {{seeded: string[], skipped: string[]}}
 */
export function seedCachesFromPrimaryCheckout({
    primaryRoot,
    root = projectRoot,
    platform = process.platform,
    relativePaths = SEEDABLE_CACHE_PATHS,
    cloneFn,
}) {
    /** @type {string[]} */
    const seeded = [];
    /** @type {string[]} */
    const skipped = [];

    if (!primaryRoot || path.resolve(primaryRoot) === path.resolve(root)) {
        return { seeded, skipped: [...relativePaths] };
    }

    const doClone =
        cloneFn ??
        ((sourcePath, destinationPath, targetPlatform) => {
            const stagingPath = `${destinationPath}.${process.pid}.${randomUUID()}.staging`;
            const cmd = buildCowCloneCommand(sourcePath, stagingPath, targetPlatform);
            if (!cmd) {
                return false;
            }
            try {
                const result = spawnSync(cmd.command, cmd.args, {
                    cwd: root,
                    stdio: 'pipe',
                });
                if (result.status !== 0) {
                    return false;
                }
                renameSync(stagingPath, destinationPath);
                return true;
            } catch {
                return false;
            } finally {
                rmSync(stagingPath, { recursive: true, force: true });
            }
        });

    for (const relPath of relativePaths) {
        const sourcePath = path.join(primaryRoot, relPath);
        const destinationPath = path.join(root, relPath);
        if (existsSync(destinationPath) || !existsSync(sourcePath)) {
            skipped.push(relPath);
            continue;
        }
        const destinationParent = path.dirname(destinationPath);
        try {
            mkdirSync(destinationParent, { recursive: true });
            const srcStat = statSync(sourcePath);
            const destParentStat = statSync(destinationParent);
            if (srcStat.dev !== destParentStat.dev) {
                skipped.push(relPath);
                continue;
            }
            if (doClone(sourcePath, destinationPath, platform)) {
                seeded.push(relPath);
            } else {
                skipped.push(relPath);
            }
        } catch {
            skipped.push(relPath);
        }
    }

    return { seeded, skipped };
}

/**
 * @param {string} root
 */
function isPnpmInstallCurrent(root) {
    const lockfilePath = path.join(root, 'pnpm-lock.yaml');
    const pnpmStoreDir = path.join(root, 'node_modules', '.pnpm');
    const stampPath = path.join(root, '.devkit', 'cache', 'worktree-ready-lockfile.sha256');
    if (!existsSync(lockfilePath) || !existsSync(pnpmStoreDir) || !existsSync(stampPath)) {
        return false;
    }
    const expected = createHash('sha256').update(readFileSync(lockfilePath)).digest('hex');
    const current = readFileSync(stampPath, 'utf8').trim();
    return current === expected;
}

/**
 * @param {string} root
 */
function writePnpmInstallStamp(root) {
    const lockfilePath = path.join(root, 'pnpm-lock.yaml');
    if (!existsSync(lockfilePath)) {
        return;
    }
    const stampPath = path.join(root, '.devkit', 'cache', 'worktree-ready-lockfile.sha256');
    mkdirSync(path.dirname(stampPath), { recursive: true });
    const hash = createHash('sha256').update(readFileSync(lockfilePath)).digest('hex');
    const tempPath = `${stampPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        writeFileSync(tempPath, `${hash}\n`, 'utf8');
        renameSync(tempPath, stampPath);
    } finally {
        rmSync(tempPath, { force: true });
    }
}

/**
 * @param {string} command
 * @param {string[]} args
 * @param {string} root
 */
function runCommandChecked(command, args, root) {
    const result = spawnSync(command, args, {
        cwd: root,
        shell: process.platform === 'win32' && command === 'pnpm',
        stdio: 'inherit',
    });
    if (result.error) {
        throw result.error;
    }
    if (result.status !== 0) {
        throw new Error(`${command} ${args.join(' ')} failed with status ${result.status ?? 'unknown'}`);
    }
}

/**
 * @param {string} label
 * @param {() => string | void} action
 */
function runTimedStep(label, action) {
    const startedAt = performance.now();
    const detail = action();
    const elapsedSeconds = ((performance.now() - startedAt) / 1000).toFixed(2);
    const suffix = detail ? ` (${detail})` : '';
    console.log(`[worktree:ready] ${label}: ${elapsedSeconds}s${suffix}`);
}

/**
 * Runs the idempotent worktree bootstrap contract.
 * @param {{root?: string}} [options]
 */
export function runWorktreeReady({ root = projectRoot } = {}) {
    const totalStart = performance.now();

    runTimedStep('1/7 pnpm install', () => {
        if (isPnpmInstallCurrent(root)) {
            return 'up-to-date';
        }
        runCommandChecked('pnpm', ['install', '--frozen-lockfile', '--prefer-offline'], root);
        writePnpmInstallStamp(root);
        return 'installed';
    });

    runTimedStep('2/7 seed caches (CoW)', () => {
        const primaryRoot = resolvePrimaryCheckoutPath(root);
        if (!primaryRoot) {
            return 'primary checkout';
        }
        const { seeded } = seedCachesFromPrimaryCheckout({ primaryRoot, root });
        return seeded.length > 0 ? `seeded ${seeded.join(', ')}` : 'nothing to seed';
    });

    runTimedStep('3/7 restore WASM + SIMD oracles', () => {
        runCommandChecked(process.execPath, [path.join(root, 'scripts', 'ensure-wasm-artifacts.mjs')], root);
        runCommandChecked(process.execPath, [path.join(root, 'scripts', 'build-scan-primitives-simd-oracle.mjs'), '--restore-only'], root);
    });

    runTimedStep('4/7 native tools', () => {
        runCommandChecked(process.execPath, [path.join(root, 'scripts', 'build-native-tool.mjs'), '--all'], root);
    });

    runTimedStep('5/7 build:electron', () => {
        runCommandChecked('pnpm', ['run', 'build:electron'], root);
    });

    runTimedStep('6/7 python env', () => {
        runCommandChecked(process.execPath, [path.join(root, 'scripts', 'ensure-python-env.mjs')], root);
    });

    runTimedStep('7/7 check-dev-environment', () => {
        runCommandChecked(process.execPath, [path.join(root, 'scripts', 'check-dev-environment.mjs'), '--strict'], root);
    });

    const totalSeconds = ((performance.now() - totalStart) / 1000).toFixed(2);
    console.log(`[worktree:ready] ready in ${totalSeconds}s`);
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    try {
        runWorktreeReady();
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
