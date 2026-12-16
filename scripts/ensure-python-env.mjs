import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import { resolvePythonVenvDir, resolveVenvPythonPath } from './lib/python.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const defaultRequirementsPath = path.join(projectRoot, 'scripts', 'python-requirements.txt');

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

    if (existsSync(stampPath)) {
        const currentStamp = readFileSync(stampPath, 'utf8').trim();
        if (currentStamp === expectedHash && isVenvPythonHealthy(venvPython, env)) {
            console.log(`Python env ready (${venvDir}, ${expectedHash.slice(0, 12)}).`);
            return {
                created: false,
                hash: expectedHash,
                pythonPath: venvPython,
                venvDir,
            };
        }
    }

    mkdirSync(path.dirname(venvDir), { recursive: true });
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

    writeFileSync(stampPath, `${expectedHash}\n`, 'utf8');
    console.log(`Python env installed (${venvDir}, ${expectedHash.slice(0, 12)}).`);
    return {
        created: true,
        hash: expectedHash,
        pythonPath: venvPython,
        venvDir,
    };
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
