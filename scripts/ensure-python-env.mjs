import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import { resolvePythonVenvDir, resolveVenvPythonPath } from './lib/python.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const defaultRequirementsPath = path.join(projectRoot, 'scripts', 'python-requirements.txt');
const VENV_LOCK_WAIT_MS = 180_000;
const VENV_LOCK_POLL_MS = 100;
const VENV_LOCK_STALE_FALLBACK_MS = 15 * 60_000;
const SLEEP_BUFFER = new Int32Array(new SharedArrayBuffer(4));

/** @param {number} ms */
function sleepSync(ms) {
    Atomics.wait(SLEEP_BUFFER, 0, 0, ms);
}

/** @param {number} pid */
function isPidAlive(pid) {
    if (!Number.isInteger(pid) || pid <= 0) {
        return false;
    }
    try {
        process.kill(pid, 0);
        return true;
    } catch (error) {
        return /** @type {NodeJS.ErrnoException} */ (error).code === 'EPERM';
    }
}

/** @param {string} filePath @param {string} content */
function writeTextFileAtomic(filePath, content) {
    const tempPath = `${filePath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        writeFileSync(tempPath, content, 'utf8');
        renameSync(tempPath, filePath);
    } finally {
        rmSync(tempPath, { force: true });
    }
}

/**
 * Serializes updates to the shared cross-worktree Python venv directory using
 * an atomic lock directory so concurrent `worktree:ready` invocations never
 * delete each other's venv mid-install.
 * @template T
 * @param {string} venvDir
 * @param {() => T} callback
 * @param {{lockWaitMs?: number}} [options]
 * @returns {T}
 */
export function withVenvLock(venvDir, callback, { lockWaitMs = VENV_LOCK_WAIT_MS } = {}) {
    mkdirSync(path.dirname(venvDir), { recursive: true });
    const lockDir = `${venvDir}.lock`;
    const ownerPath = path.join(lockDir, 'owner.json');
    const deadline = Date.now() + lockWaitMs;

    while (true) {
        try {
            mkdirSync(lockDir);
            writeTextFileAtomic(ownerPath, `${JSON.stringify({ pid: process.pid, createdAtMs: Date.now() })}\n`);
            break;
        } catch (error) {
            if (/** @type {NodeJS.ErrnoException} */ (error).code !== 'EEXIST') {
                throw error;
            }
            let stale = false;
            try {
                const owner = JSON.parse(readFileSync(ownerPath, 'utf8'));
                if (typeof owner?.pid === 'number' && !isPidAlive(owner.pid)) {
                    stale = true;
                } else if (typeof owner?.createdAtMs === 'number' && Date.now() - owner.createdAtMs > VENV_LOCK_STALE_FALLBACK_MS) {
                    stale = true;
                }
            } catch {
                // Owner file may not have been written yet by a concurrent holder;
                // treat an orphaned lock directory without owner metadata as stale after a grace window.
                try {
                    const lockMtimeMs = statSync(lockDir).mtimeMs;
                    if (Date.now() - lockMtimeMs > 30_000) {
                        stale = true;
                    }
                } catch {
                    continue;
                }
            }
            if (stale) {
                rmSync(lockDir, { recursive: true, force: true });
                continue;
            }
            if (Date.now() >= deadline) {
                throw new Error(`Timed out waiting for Python venv lock at ${lockDir}.`, { cause: error });
            }
            sleepSync(VENV_LOCK_POLL_MS);
        }
    }

    try {
        return callback();
    } finally {
        rmSync(lockDir, { recursive: true, force: true });
    }
}

/**
 * @param {string} requirementsPath
 */
export function computeRequirementsHash(requirementsPath = defaultRequirementsPath) {
    return createHash('sha256').update(readFileSync(requirementsPath)).digest('hex');
}

/**
 * Finds `uv` on PATH or at `/opt/homebrew/bin/uv`.
 * @param {NodeJS.ProcessEnv} [env]
 */
export function findUvExecutable(env = process.env) {
    const probe = spawnSync('uv', ['--version'], {
        encoding: 'utf8',
        env,
        stdio: 'pipe',
    });
    if (probe.status === 0) {
        return 'uv';
    }
    const homebrewUv = '/opt/homebrew/bin/uv';
    if (existsSync(homebrewUv)) {
        const homebrewProbe = spawnSync(homebrewUv, ['--version'], {
            encoding: 'utf8',
            env,
            stdio: 'pipe',
        });
        if (homebrewProbe.status === 0) {
            return homebrewUv;
        }
    }
    return null;
}

/**
 * @param {string} command
 * @param {string[]} args
 * @param {NodeJS.ProcessEnv} env
 */
function runChecked(command, args, env) {
    const result = spawnSync(command, args, {
        cwd: projectRoot,
        env,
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
 * @param {string} venvPython
 * @param {NodeJS.ProcessEnv} env
 */
function isVenvPythonHealthy(venvPython, env) {
    if (!existsSync(venvPython)) {
        return false;
    }
    const check = spawnSync(venvPython, ['-c', 'import PIL, cv2, numpy'], {
        encoding: 'utf8',
        env,
        stdio: 'pipe',
    });
    return check.status === 0;
}

/**
 * Ensures the managed Python venv exists and matches `scripts/python-requirements.txt`.
 * @param {{env?: NodeJS.ProcessEnv, requirementsPath?: string, venvDir?: string}} [options]
 */
export function ensurePythonEnv({
    env = process.env,
    requirementsPath = defaultRequirementsPath,
    venvDir = resolvePythonVenvDir({ env }),
} = {}) {
    const expectedHash = computeRequirementsHash(requirementsPath);
    const stampPath = path.join(venvDir, '.requirements.sha256');
    const venvPython = resolveVenvPythonPath(venvDir);

    const isCurrent = () => {
        if (!existsSync(stampPath)) {
            return false;
        }
        try {
            return readFileSync(stampPath, 'utf8').trim() === expectedHash && isVenvPythonHealthy(venvPython, env);
        } catch {
            return false;
        }
    };

    if (isCurrent()) {
        console.log(`Python env ready (${venvDir}, ${expectedHash.slice(0, 12)}).`);
        return {
            created: false,
            hash: expectedHash,
            pythonPath: venvPython,
            venvDir,
        };
    }

    return withVenvLock(venvDir, () => {
        if (isCurrent()) {
            console.log(`Python env ready (${venvDir}, ${expectedHash.slice(0, 12)}).`);
            return {
                created: false,
                hash: expectedHash,
                pythonPath: venvPython,
                venvDir,
            };
        }

        if (existsSync(venvDir)) {
            rmSync(venvDir, { recursive: true, force: true });
        }

        const uvPath = findUvExecutable(env);
        if (uvPath) {
            console.log(`Creating Python venv with uv at ${venvDir}...`);
            runChecked(uvPath, ['venv', venvDir], env);
            runChecked(uvPath, ['pip', 'install', '--python', venvPython, '-r', requirementsPath], env);
        } else {
            console.log(`Creating Python venv with python3 -m venv at ${venvDir}...`);
            runChecked('python3', ['-m', 'venv', venvDir], env);
            runChecked(venvPython, ['-m', 'pip', 'install', '-r', requirementsPath], env);
        }

        writeTextFileAtomic(stampPath, `${expectedHash}\n`);
        console.log(`Python env installed (${venvDir}, ${expectedHash.slice(0, 12)}).`);
        return {
            created: true,
            hash: expectedHash,
            pythonPath: venvPython,
            venvDir,
        };
    });
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    try {
        ensurePythonEnv();
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
