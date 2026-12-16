import { accessSync, constants, existsSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

/**
 * @param {string} filePath
 * @param {NodeJS.Platform} platform
 */
function isExecutableFile(filePath, platform) {
    if (!existsSync(filePath)) {
        return false;
    }
    if (platform === 'win32') {
        return true;
    }
    try {
        accessSync(filePath, constants.X_OK);
        return true;
    } catch {
        return false;
    }
}

/**
 * Returns the path to the managed EVB Viewer Python venv directory.
 * @param {{env?: NodeJS.ProcessEnv, homeDir?: string}} [options]
 */
export function resolvePythonVenvDir({ env = process.env, homeDir = os.homedir() } = {}) {
    const customVenv = env.EVB_PYTHON_VENV_DIR?.trim();
    if (customVenv) {
        return path.resolve(customVenv);
    }
    return path.join(homeDir, '.cache', 'evb-viewer', 'venv');
}

/**
 * Returns the expected Python executable path inside a venv directory.
 * @param {string} venvDir
 * @param {NodeJS.Platform} [platform]
 */
export function resolveVenvPythonPath(venvDir, platform = process.platform) {
    return platform === 'win32' ? path.join(venvDir, 'Scripts', 'python.exe') : path.join(venvDir, 'bin', 'python3');
}

/**
 * Resolves the Python executable to use for scripts and diagnostics:
 * 1. `EVB_PYTHON` environment variable if set
 * 2. Managed `~/.cache/evb-viewer/venv/bin/python3` (or `Scripts/python.exe` on win32) if executable
 * 3. `python3` fallback on PATH
 * @param {{env?: NodeJS.ProcessEnv, homeDir?: string, platform?: NodeJS.Platform}} [options]
 */
export function resolvePython({ env = process.env, homeDir = os.homedir(), platform = process.platform } = {}) {
    const explicit = env.EVB_PYTHON?.trim();
    if (explicit) {
        return explicit;
    }
    const venvDir = resolvePythonVenvDir({ env, homeDir });
    const venvPython = resolveVenvPythonPath(venvDir, platform);
    if (isExecutableFile(venvPython, platform)) {
        return venvPython;
    }
    return 'python3';
}
