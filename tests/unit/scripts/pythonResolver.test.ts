import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { computeRequirementsHash, ensurePythonEnv, withVenvLock } from '@scripts/ensure-python-env.mjs';
import { resolvePython, resolvePythonVenvDir, resolveVenvPythonPath } from '@scripts/lib/python.mjs';

const tempDirs: string[] = [];

function createTempDir(prefix: string) {
    const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}

afterEach(() => {
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop();
        if (dir) {
            rmSync(dir, { recursive: true, force: true });
        }
    }
});

describe('scripts/lib/python.mjs', () => {
    it('prefers EVB_PYTHON when set', () => {
        expect(
            resolvePython({
                env: { EVB_PYTHON: '/custom/bin/python3.14' },
                homeDir: '/nonexistent-home',
                platform: 'darwin',
            }),
        ).toBe('/custom/bin/python3.14');
    });

    it('uses the managed venv python when executable', () => {
        const homeDir = createTempDir('evb-py-home-');
        const venvDir = resolvePythonVenvDir({ env: {}, homeDir });
        const venvPython = resolveVenvPythonPath(venvDir, 'darwin');
        mkdirSync(path.dirname(venvPython), { recursive: true });
        writeFileSync(venvPython, '#!/bin/sh\nexit 0\n', 'utf8');
        chmodSync(venvPython, 0o755);

        expect(resolvePython({ env: {}, homeDir, platform: 'darwin' })).toBe(venvPython);
    });

    it('falls back to python3 when venv python is missing', () => {
        const homeDir = createTempDir('evb-py-empty-');
        expect(resolvePython({ env: {}, homeDir, platform: 'darwin' })).toBe('python3');
    });

    it('reclaims a stale venv lock left by a dead process and releases the lock on return', () => {
        const root = createTempDir('evb-py-lock-');
        const venvDir = path.join(root, 'venv');
        const lockDir = `${venvDir}.lock`;
        mkdirSync(lockDir, { recursive: true });
        writeFileSync(path.join(lockDir, 'owner.json'), JSON.stringify({ pid: 999_999, createdAtMs: Date.now() }), 'utf8');

        let ranInsideLock = false;
        const result = withVenvLock(
            venvDir,
            () => {
                ranInsideLock = true;
                expect(existsSync(lockDir)).toBe(true);
                return 'acquired';
            },
            { lockWaitMs: 2_000 },
        );
        expect(ranInsideLock).toBe(true);
        expect(result).toBe('acquired');
        expect(existsSync(lockDir)).toBe(false);

        if (process.platform !== 'win32') {
            const requirementsPath = path.join(root, 'requirements.txt');
            writeFileSync(requirementsPath, 'numpy==2.0.0\n', 'utf8');
            const expectedHash = computeRequirementsHash(requirementsPath);
            const venvPython = resolveVenvPythonPath(venvDir, process.platform);
            mkdirSync(path.dirname(venvPython), { recursive: true });
            writeFileSync(venvPython, '#!/bin/sh\nexit 0\n', 'utf8');
            chmodSync(venvPython, 0o755);
            writeFileSync(path.join(venvDir, '.requirements.sha256'), `${expectedHash}\n`, 'utf8');

            const envResult = ensurePythonEnv({ requirementsPath, venvDir });
            expect(envResult.created).toBe(false);
            expect(envResult.pythonPath).toBe(venvPython);
        }
    });
});
