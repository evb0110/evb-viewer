import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {expect, it} from 'vitest';

const root = join(import.meta.dirname, '..', '..', '..');

function qualify(path: string) {
    const digest = createHash('sha256').update(readFileSync(path)).digest('hex');
    return spawnSync(process.execPath, ['--import', 'tsx', 'scripts/qualifyPdfPageOpsRaster.ts', path, digest], {
        cwd: root,
        encoding: 'utf8',
        timeout: 10_000,
    });
}

it('prints the exact digest of the staged PageOps artifact after all three witnesses pass', () => {
    const path = join(root, 'public/wasm/evb-pdf-page-ops.wasm');
    const digest = createHash('sha256').update(readFileSync(path)).digest('hex');
    const result = qualify(path);
    expect(result.status, result.stderr).toBe(0);
    expect(result.stdout).toBe(`${JSON.stringify({sha256: digest})}\n`);
});

it('rejects the same-export dispatcher at the missing decoded-raster operation', () => {
    const result = qualify(join(root, 'tests/fixtures/wasm/page-ops-missing-decoded.wasm'));
    expect(result.status, result.stderr).toBe(1);
    expect(result.stdout).toBe('');
    expect(result.stderr).toContain('PageOps raster witness extractMrcDecodedFile did not reach the extract-mrc-decoded argument check');
    expect(result.stderr).toContain('unsupported file operation');
});
