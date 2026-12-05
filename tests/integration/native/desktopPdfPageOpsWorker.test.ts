import {copyFile, mkdtemp, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {expect, it} from 'vitest';
import {probeDesktopPageOpsRasterCapabilities} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {verifyPdfPageOpsRasterCapabilities} from '@electron/pdf/sourceDpiDetection';
import {readPdfPageOpsWasmIdentity} from '@node-runtime/pdfPageOpsWasmRunner';

const root = join(import.meta.dirname, '..', '..', '..');
const stagedPath = join(root, 'public/wasm/evb-pdf-page-ops.wasm');
const fixturePath = join(root, 'tests/fixtures/wasm/page-ops-missing-decoded.wasm');

it('qualifies a real PageOps override in the worker emitted by build:electron', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'evb-page-ops-override-'));
    try {
        const override = join(dir, 'override.wasm');
        await copyFile(stagedPath, override);
        await expect(verifyPdfPageOpsRasterCapabilities(override)).resolves.toBe(true);

        const originalIdentity = await readPdfPageOpsWasmIdentity(override);
        await copyFile(fixturePath, override);
        await expect(probeDesktopPageOpsRasterCapabilities(override, originalIdentity)).rejects.toThrow('was replaced after it was selected');
    } finally {
        await rm(dir, {recursive: true, force: true});
    }
});
