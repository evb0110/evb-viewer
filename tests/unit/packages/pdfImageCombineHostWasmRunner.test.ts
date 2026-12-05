import {createHash} from 'node:crypto';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {getCachedPdfImageCombineHostWasmModule} from '@node-runtime/pdfImageCombineHostWasmRunner';

const wasmHeader = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
let directory: string;
let wasmPath: string;

beforeEach(async () => {
    directory = await mkdtemp(join(tmpdir(), 'combine-host-compile-'));
    wasmPath = join(directory, 'host.wasm');
    await writeFile(wasmPath, wasmHeader);
    vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {
        'pdf-image-combine-host': createHash('sha256').update(wasmHeader).digest('hex'),
    });
});

afterEach(async () => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    await rm(directory, {recursive: true, force: true});
});

describe('file-backed image combine module loading', () => {
    it('compiles asynchronously once for concurrent callers and keeps the compiled bytes’ digest', async () => {
        const compile = vi.spyOn(WebAssembly, 'compile');
        const [first, second] = await Promise.all([
            getCachedPdfImageCombineHostWasmModule(wasmPath),
            getCachedPdfImageCombineHostWasmModule(wasmPath),
        ]);

        expect(compile).toHaveBeenCalledTimes(1);
        expect(first.module).toBe(second.module);
        expect(first.sha256).toBe(createHash('sha256').update(wasmHeader).digest('hex'));
        expect(await getCachedPdfImageCombineHostWasmModule(wasmPath)).toEqual(first);
    });

    it('drops a rejected compilation so the same file can be retried', async () => {
        const compile = vi.spyOn(WebAssembly, 'compile').mockRejectedValueOnce(new WebAssembly.CompileError('compile failed'));
        await expect(getCachedPdfImageCombineHostWasmModule(wasmPath)).rejects.toThrow('compile failed');
        await expect(getCachedPdfImageCombineHostWasmModule(wasmPath)).resolves.toMatchObject({module: expect.any(WebAssembly.Module)});
        expect(compile).toHaveBeenCalledTimes(2);
    });
});
