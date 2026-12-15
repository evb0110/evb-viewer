import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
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
});
