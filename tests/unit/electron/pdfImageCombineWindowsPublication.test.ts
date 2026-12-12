import * as fs from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { instantiateImageCombineHost, isSameCanonicalPath } from '@node-runtime/pdfImageCombineHostBindings';
import { createPdfImageCombineHostWasmRunner } from '@node-runtime/pdfImageCombineHostWasmRunner';

vi.mock('node:fs', { spy: true });
vi.mock('@node-runtime/pdfImageCombineHostBindings', { spy: true });

describe('Windows image-combine publication', () => {
    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('compares canonical paths without regard to case only on Windows', () => {
        const input = 'C:\\Local\\Input.PDF';
        const alias = 'c:\\local\\input.pdf';
        vi.stubGlobal('process', { ...process, platform: 'win32' });
        expect(isSameCanonicalPath(input, alias)).toBe(true);
        expect(isSameCanonicalPath(input, 'C:\\Local\\Other.PDF')).toBe(false);
        vi.stubGlobal('process', { ...process, platform: 'linux' });
        expect(isSameCanonicalPath(input, alias)).toBe(false);
    });

    it.each([
        {
            name: 'publishes on the fifth rename without opening the directory',
            codes: ['EPERM', 'EACCES', 'EBUSY', 'EPERM'],
            failure: undefined,
            attempts: 5,
        },
        { name: 'stops after five sharing violations', codes: Array<string>(5).fill('EBUSY'), failure: 'EBUSY', attempts: 5 },
        { name: 'fails immediately on a non-retryable rename', codes: ['EXDEV'], failure: 'EXDEV', attempts: 1 },
    ])('$name', async ({ codes, failure, attempts }) => {
        const directory = await mkdtemp(join(tmpdir(), 'image-combine-win-publish-'));
        const inputPath = join(directory, 'input.pnm');
        const outputPath = join(directory, 'output.png');
        const stagedOutputPath = join(directory, 'stage.png');
        const wasmModule = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
        const runner = createPdfImageCombineHostWasmRunner(wasmModule);

        try {
            fs.writeFileSync(inputPath, 'P5\n1 1\n255\nA');
            fs.writeFileSync(outputPath, 'previous output');
            vi.mocked(instantiateImageCombineHost).mockImplementation((_module, imports) => {
                // Stand in for a guest that writes a tiny image and reports its size.
                const write = imports.evb_host?.evb_host_sink_write;
                if (typeof write !== 'function') {
                    throw new Error('Missing WASM sink write import');
                }
                const memory = new WebAssembly.Memory({ initial: 1 });
                const bytes = new Uint8Array(memory.buffer);
                const payload = new TextEncoder().encode('new image');
                const receipt = new TextEncoder().encode(
                    JSON.stringify({ width: 1, height: 1, channels: 1, bytesWritten: payload.length }),
                );
                bytes.set(payload, 4096);
                bytes.set(receipt, 8192);
                return {
                    memory,
                    alloc: () => 16,
                    free: () => undefined,
                    run: () => write(0, 4096, payload.length),
                    outputPtr: () => 8192,
                    outputLen: () => receipt.length,
                    errorPtr: () => 0,
                    errorLen: () => 0,
                };
            });
            vi.stubGlobal('process', { ...process, platform: 'win32' });
            vi.spyOn(Atomics, 'wait').mockReturnValue('timed-out');
            const rename = vi.mocked(fs.renameSync);
            rename.mockClear();
            const open = vi.mocked(fs.openSync);
            open.mockClear();
            for (const code of codes) {
                rename.mockImplementationOnce(() => {
                    throw Object.assign(new Error(code), { code });
                });
            }

            const publish = () => runner.convertImageToFile({ format: 'png', inputPath, outputPath, stagedOutputPath });
            if (failure) {
                expect(publish).toThrow(failure);
                expect(fs.readFileSync(outputPath, 'utf8')).toBe('previous output');
            } else {
                expect(publish()).toMatchObject({ outputPath, bytesWritten: 9 });
                expect(fs.readFileSync(outputPath, 'utf8')).toBe('new image');
            }
            expect(rename).toHaveBeenCalledTimes(attempts);
            expect(open).not.toHaveBeenCalledWith(directory, expect.anything());
            expect(fs.existsSync(stagedOutputPath)).toBe(false);
        } finally {
            runner.dispose();
            await rm(directory, { recursive: true, force: true });
        }
    });
});
