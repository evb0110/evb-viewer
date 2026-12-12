import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { resolvePdfPageOpsWasmPath } from '@node-runtime/pdfPageOpsHost';
import { expect, it, onTestFinished } from 'vitest';

it('requires an explicit page-ops WASM path to exist and uses the default for an empty or omitted override', async () => {
    const root = await mkdtemp(join(tmpdir(), 'evb-page-ops-wasm-path-'));
    onTestFinished(() => rm(root, { recursive: true, force: true }));
    const currentDir = join(root, 'dist-electron');
    const defaultPath = join(root, 'public', 'wasm', 'evb-pdf-page-ops.wasm');
    await mkdir(dirname(defaultPath), { recursive: true });
    await writeFile(defaultPath, '');

    expect(resolvePdfPageOpsWasmPath({ currentDir, envOverridePath: join(root, 'missing.wasm') })).toBeNull();
    expect(resolvePdfPageOpsWasmPath({ currentDir, envOverridePath: '' })).toBe(defaultPath);
    expect(resolvePdfPageOpsWasmPath({ currentDir })).toBe(defaultPath);
});
