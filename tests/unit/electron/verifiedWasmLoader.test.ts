import {createHash} from 'node:crypto';
import {mkdtemp, rename, rm, stat, utimes, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {
    loadVerifiedWasmModule,
    loadVerifiedWasmModuleSync,
    readWasmFileIdentity,
    WasmIntegrityError,
    type TDesktopWasmRole,
} from '@node-runtime/verifiedWasmLoader';

const wasm = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
const sha256 = createHash('sha256').update(wasm).digest('hex');
const roles = [
    'page-ops',
    'qpdf',
    'search',
    'djvu',
    'ocr',
    'scan-cleanup',
    'scan-cleanup-threads',
    'pdf-image-combine-host',
] satisfies TDesktopWasmRole[];

describe('verified Desktop WASM loading', () => {
    let directory: string;
    let filePath: string;

    beforeEach(async () => {
        directory = await mkdtemp(join(tmpdir(), 'desktop-wasm-integrity-'));
        filePath = join(directory, 'engine.wasm');
        await writeFile(filePath, wasm);
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', undefined);
    });

    afterEach(async () => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        await rm(directory, {recursive: true, force: true});
    });

    it.each(roles)('rejects a same-size, same-mtime mutation for %s before either compiler runs', async (role) => {
        const {atime, mtime} = await stat(filePath);
        const tampered = wasm.slice();
        tampered[4] = 2;
        await writeFile(filePath, tampered);
        await utimes(filePath, atime, mtime);

        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {[role]: sha256});
        const compile = vi.spyOn(WebAssembly, 'compile');
        const construct = vi.spyOn(WebAssembly, 'Module');
        const options = {role, filePath};
        await expect(loadVerifiedWasmModule(options)).rejects.toMatchObject({name: 'WasmIntegrityError', code: 'wasm-integrity'});
        expect(() => loadVerifiedWasmModuleSync(options)).toThrow(WasmIntegrityError);
        expect(compile).not.toHaveBeenCalled();
        expect(construct).not.toHaveBeenCalled();
    });

    it('requires a full lowercase pin, including when the embedded table omits the role', async () => {
        const compile = vi.spyOn(WebAssembly, 'compile');
        const options = {role: 'search', filePath} as const;
        for (const expectedSha256 of [undefined, sha256.toUpperCase(), 'a']) {
            await expect(loadVerifiedWasmModule({...options, expectedSha256})).rejects.toThrow(WasmIntegrityError);
        }
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {});
        await expect(loadVerifiedWasmModule({...options, expectedSha256: sha256})).rejects.toThrow(WasmIntegrityError);
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {search: sha256});
        await expect(loadVerifiedWasmModule({...options, expectedSha256: 'a'.repeat(64)})).rejects.toThrow(WasmIntegrityError);
        expect(compile).not.toHaveBeenCalled();
    });

    it('shares a compile for the same identity and rechecks the replacement before reusing it', async () => {
        const options = {role: 'page-ops', filePath, expectedSha256: sha256} as const;
        const compile = vi.spyOn(WebAssembly, 'compile');
        const [first, second] = await Promise.all([loadVerifiedWasmModule(options), loadVerifiedWasmModule(options)]);
        expect(first).toEqual({module: second.module, sha256});
        expect(first.module).toBe(second.module);
        expect(compile).toHaveBeenCalledOnce();
        const identity = (await readWasmFileIdentity(filePath))!;
        const replacement = join(directory, 'replacement.wasm');
        await writeFile(replacement, Uint8Array.of(...wasm.slice(0, 7), 1));
        await rename(replacement, filePath);
        await expect(loadVerifiedWasmModule({...options, expectedFileIdentity: identity})).rejects.toThrow(WasmIntegrityError);
        await expect(loadVerifiedWasmModule(options)).rejects.toThrow(WasmIntegrityError);
        expect(compile).toHaveBeenCalledOnce();
        await writeFile(filePath, wasm);
        await expect(loadVerifiedWasmModule(options)).resolves.toMatchObject({sha256});
        expect(compile).toHaveBeenCalledTimes(2);
    });
});
