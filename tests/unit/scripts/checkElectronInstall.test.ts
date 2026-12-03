import {spawnSync} from 'node:child_process';
import {copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {resolve} from 'node:path';
import {expect, it} from 'vitest';

it('allows CI installs to skip verification when the Electron package is unavailable', () => {
    const root = mkdtempSync(resolve(tmpdir(), 'evb-electron-install-'));
    try {
        const script = resolve(root, 'check-electron-install.mjs');
        mkdirSync(resolve(root, 'lib'));
        mkdirSync(resolve(root, 'node_modules/electron'), {recursive: true});
        writeFileSync(resolve(root, 'node_modules/electron/index.js'), 'throw new Error("Electron binary is missing");');
        copyFileSync('scripts/check-electron-install.mjs', script);
        copyFileSync('scripts/lib/cli-error.mjs', resolve(root, 'lib/cli-error.mjs'));

        const run = (skipDownload: string) =>
            spawnSync(process.execPath, [script], {
                encoding: 'utf8',
                env: {...process.env, ELECTRON_SKIP_BINARY_DOWNLOAD: skipDownload},
            });
        const required = run('');
        expect(required.status).toBe(1);
        expect(required.stderr).toContain('Electron binary is not installed');

        const skipped = run('1');
        expect(skipped.status).toBe(0);
        expect(skipped.stdout).toContain('Skipping Electron binary verification');
    } finally {
        rmSync(root, {force: true, recursive: true});
    }
});
