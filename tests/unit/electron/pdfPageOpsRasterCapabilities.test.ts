import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {readPdfPageOpsWasmIdentity} from '@node-runtime/pdfPageOpsWasmRunner';

const packaged = vi.hoisted(() => ({
    root: '',
    overridePath: undefined as string | undefined,
    probe: vi.fn<(path: string, identity: string) => Promise<boolean>>(),
}));

vi.mock('node:url', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:url')>();
    return {
        ...actual,
        fileURLToPath: (...args: Parameters<typeof actual.fileURLToPath>) => {
            const path = actual.fileURLToPath(...args);
            return path.endsWith(join('electron', 'pdf', 'sourceDpiDetection.ts'))
                ? join(packaged.root, 'app.asar', 'dist-electron', 'main.js')
                : path;
        },
    };
});
vi.mock('@electron/runtimeConfig', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/runtimeConfig')>();
    return {
        ...actual,
        runtimeConfig: {
            ...actual.runtimeConfig,
            get pdfPageOpsPath() {
                return packaged.overridePath;
            },
        },
    };
});
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    probeDesktopPageOpsRasterCapabilities: packaged.probe,
}));

describe('packaged PageOps raster capability', () => {
    const qualifiedBytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
    let wasmPath: string;
    let verify: typeof import('@electron/pdf/sourceDpiDetection').verifyPdfPageOpsRasterCapabilities;

    beforeEach(async () => {
        vi.resetModules();
        packaged.probe.mockReset();
        packaged.overridePath = undefined;
        packaged.root = await mkdtemp(join(tmpdir(), 'evb-packaged-page-ops-'));
        wasmPath = join(packaged.root, 'app.asar', 'nuxt-output', 'public', 'wasm', 'evb-pdf-page-ops.wasm');
        await mkdir(dirname(wasmPath), {recursive: true});
        await writeFile(wasmPath, qualifiedBytes);
        vi.stubGlobal('__EVB_QUALIFIED_PAGE_OPS_RASTER_SHA256__', createHash('sha256').update(qualifiedBytes).digest('hex'));
        ({verifyPdfPageOpsRasterCapabilities: verify} = await import('@electron/pdf/sourceDpiDetection'));
    });

    afterEach(async () => {
        vi.unstubAllGlobals();
        await rm(packaged.root, {recursive: true, force: true});
    });

    it('trusts the packaged default with the build-qualified SHA-256 without a worker probe', async () => {
        await expect(verify()).resolves.toBe(true);
        expect(packaged.probe).not.toHaveBeenCalled();
    });

    it('requires the worker for an explicitly configured override even when it is the qualified default file', async () => {
        packaged.probe.mockResolvedValue(false);
        await expect(verify()).resolves.toBe(true);
        packaged.overridePath = wasmPath;
        await expect(verify()).resolves.toBe(false);
        expect(packaged.probe).toHaveBeenCalledExactlyOnceWith(wasmPath, await readPdfPageOpsWasmIdentity(wasmPath));
    });

    it('rejects a mismatched packaged digest before the worker probe', async () => {
        await writeFile(wasmPath, 'different bytes at the packaged default path');
        await expect(verify()).rejects.toMatchObject({code: 'wasm-integrity', message: expect.stringContaining('SHA-256 mismatch')});
        expect(packaged.probe).not.toHaveBeenCalled();
    });

    it('probes a configured override with its original identity and rejects replacement during the probe', async () => {
        packaged.overridePath = wasmPath;
        const before = await readPdfPageOpsWasmIdentity(wasmPath);
        const replacement = join(packaged.root, 'replacement.wasm');
        await writeFile(replacement, qualifiedBytes);
        packaged.probe.mockImplementationOnce(async () => {
            await rename(replacement, wasmPath);
            return true;
        });
        packaged.probe.mockResolvedValueOnce(true);

        await expect(verify()).resolves.toBe(false);
        expect(packaged.probe).toHaveBeenCalledExactlyOnceWith(wasmPath, before);
        const after = await readPdfPageOpsWasmIdentity(wasmPath);
        expect(after).not.toBe(before);
        await expect(verify()).resolves.toBe(true);
        expect(packaged.probe).toHaveBeenNthCalledWith(2, wasmPath, after);
    });
});
