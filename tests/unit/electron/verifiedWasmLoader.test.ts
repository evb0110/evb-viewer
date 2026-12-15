import { createHash } from 'node:crypto';
import { statSync } from 'node:fs';
import { mkdtemp, readFile, rename, rm, stat, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    loadVerifiedWasmModule,
    loadVerifiedWasmModuleSync,
    readVerifiedWasmBytesSync,
    readWasmFileIdentity,
    WasmIntegrityError,
    type TDesktopWasmRole,
} from '@node-runtime/verifiedWasmLoader';

vi.mock('node:fs', async (importOriginal) => {
    const fs = await importOriginal<typeof import('node:fs')>();
    return { ...fs, statSync: vi.fn(fs.statSync) };
});

vi.mock('node:fs/promises', async (importOriginal) => {
    const fs = await importOriginal<typeof import('node:fs/promises')>();
    return { ...fs, readFile: vi.fn(fs.readFile), stat: vi.fn(fs.stat) };
});

const wasm = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
const sha256 = createHash('sha256').update(wasm).digest('hex');
const roles = [
    'page-ops',
    'qpdf',
    'search',
    'djvu',
    'ocr',
    'ocr-threads',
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
        vi.mocked(statSync).mockReset();
        vi.mocked(stat).mockReset();
        vi.mocked(readFile).mockReset();
        vi.unstubAllGlobals();
        await rm(directory, { recursive: true, force: true });
    });

    it.each(roles)('rejects a same-size, same-mtime mutation for %s before either compiler runs', async (role) => {
        const { atime, mtime } = await stat(filePath);
        const tampered = wasm.slice();
        tampered[4] = 2;
        await writeFile(filePath, tampered);
        await utimes(filePath, atime, mtime);

        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', { [role]: sha256 });
        const compile = vi.spyOn(WebAssembly, 'compile');
        const construct = vi.spyOn(WebAssembly, 'Module');
        const options = { role, filePath };
        await expect(loadVerifiedWasmModule(options)).rejects.toMatchObject({ name: 'WasmIntegrityError', code: 'wasm-integrity' });
        expect(() => loadVerifiedWasmModuleSync(options)).toThrow(WasmIntegrityError);
        expect(compile).not.toHaveBeenCalled();
        expect(construct).not.toHaveBeenCalled();
    });

    it('requires a full lowercase pin, including when the embedded table omits the role', async () => {
        const compile = vi.spyOn(WebAssembly, 'compile');
        const options = { role: 'search', filePath } as const;
        for (const expectedSha256 of [undefined, sha256.toUpperCase(), 'a']) {
            await expect(loadVerifiedWasmModule({ ...options, expectedSha256 })).rejects.toThrow(WasmIntegrityError);
        }
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {});
        await expect(loadVerifiedWasmModule({ ...options, expectedSha256: sha256 })).rejects.toThrow(WasmIntegrityError);
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', { search: sha256 });
        await expect(loadVerifiedWasmModule({ ...options, expectedSha256: 'a'.repeat(64) })).rejects.toThrow(WasmIntegrityError);
        expect(compile).not.toHaveBeenCalled();
    });

    it('rejects a stale caller witness even when the current file matches its pin', async () => {
        const expectedFileIdentity = (await readWasmFileIdentity(filePath))!;
        const replacement = join(directory, 'replacement.wasm');
        await writeFile(replacement, wasm);
        await rename(replacement, filePath);
        const options = { role: 'search', filePath, expectedSha256: sha256, expectedFileIdentity } as const;
        const compile = vi.spyOn(WebAssembly, 'compile');
        const reason = 'WASM file identity changed or is not a nonempty regular file';

        expect(() => readVerifiedWasmBytesSync(options)).toThrow(reason);
        await expect(loadVerifiedWasmModule(options)).rejects.toThrow(reason);
        expect(compile).not.toHaveBeenCalled();
    });

    it('rejects pinned bytes if the file witness changes across the read', async () => {
        const replacement = join(directory, 'replacement.wasm');
        await writeFile(replacement, wasm);
        const before = statSync(filePath, { bigint: true });
        const after = statSync(replacement, { bigint: true });
        vi.mocked(statSync).mockReturnValueOnce(before).mockReturnValueOnce(after);
        vi.mocked(stat).mockResolvedValueOnce(before).mockResolvedValueOnce(after);
        const options = { role: 'search', filePath, expectedSha256: sha256 } as const;
        const compile = vi.spyOn(WebAssembly, 'compile');
        const reason = 'WASM file identity changed or is not a nonempty regular file';

        expect(() => readVerifiedWasmBytesSync(options)).toThrow(reason);
        await expect(loadVerifiedWasmModule(options)).rejects.toThrow(reason);
        expect(compile).not.toHaveBeenCalled();
    });

    it('bypasses a cold and a warm cache without replacing the cached module', async () => {
        vi.resetModules();
        const { loadVerifiedWasmModule: load } = await import('@node-runtime/verifiedWasmLoader');
        const options = { role: 'search', filePath, expectedSha256: sha256 } as const;
        const cold = await load({ ...options, cache: false });
        const [cached, concurrent] = await Promise.all([load(options), load(options)]);
        expect(cached.module).not.toBe(cold.module);
        expect(concurrent.module).toBe(cached.module);

        const bypassed = await load({ ...options, cache: false });
        expect(bypassed.module).not.toBe(cached.module);
        expect((await load(options)).module).toBe(cached.module);
    });

    it('shares an in-flight image-combine compilation across paths only for the host role', async () => {
        const otherPath = join(directory, 'copy.wasm');
        await writeFile(otherPath, wasm);
        const options = { role: 'pdf-image-combine-host', filePath, expectedSha256: sha256 } as const;
        const compiling = Promise.withResolvers<void>();
        const compilation = Promise.withResolvers<WebAssembly.Module>();
        vi.spyOn(WebAssembly, 'compile').mockImplementationOnce(() => {
            compiling.resolve();
            return compilation.promise;
        });
        const first = loadVerifiedWasmModule(options);
        await Promise.race([compiling.promise, first]);

        const copy = statSync(otherPath, { bigint: true });
        const original = statSync(filePath, { bigint: true });
        vi.mocked(stat)
            .mockResolvedValueOnce(copy)
            .mockResolvedValueOnce(original)
            .mockResolvedValueOnce(copy)
            .mockResolvedValueOnce(original);
        const bytes = Buffer.from(wasm);
        vi.mocked(readFile).mockResolvedValueOnce(bytes).mockResolvedValueOnce(bytes);
        const sameRole = loadVerifiedWasmModule({ ...options, filePath: otherPath });
        const differentRole = loadVerifiedWasmModule({ ...options, role: 'qpdf' });
        // Completed filesystem doubles let both lookups reach compilation before the first one settles.
        await new Promise<void>((resolve) => setImmediate(resolve));
        compilation.resolve(new WebAssembly.Module(wasm));

        const [host, otherHost, qpdf] = await Promise.all([first, sameRole, differentRole]);
        expect(otherHost).toEqual({ module: host.module, sha256 });
        expect(otherHost.module).toBe(host.module);
        expect(qpdf.module).not.toBe(host.module);
    });

    it.each([
        { role: 'search', cap: 1 },
        { role: 'scan-cleanup', cap: 1 },
        { role: 'scan-cleanup-threads', cap: 1 },
        { role: 'page-ops', cap: 16 },
    ] as const)('enforces the $role cache cap of $cap', async ({ role, cap }) => {
        const copies = Array.from({ length: cap }, (_, index) => join(directory, `copy-${index}.wasm`));
        await Promise.all(copies.map((path) => writeFile(path, wasm)));
        const load = (path: string) => loadVerifiedWasmModule({ role, filePath: path, expectedSha256: sha256 });
        const first = await load(filePath);
        for (const path of copies.slice(0, -1)) {
            await load(path);
        }
        expect((await load(filePath)).module).toBe(first.module);

        const overflow = copies.at(-1)!;
        const newest = await load(overflow);
        expect((await load(overflow)).module).toBe(newest.module);
        expect((await load(filePath)).module).not.toBe(first.module);
    });

    it('keeps a newer cached module when an older load for the same path rejects late', async () => {
        const options = { role: 'search', filePath, expectedSha256: sha256 } as const;
        const compiling = Promise.withResolvers<void>();
        const oldCompilation = Promise.withResolvers<WebAssembly.Module>();
        vi.spyOn(WebAssembly, 'compile').mockImplementationOnce(() => {
            compiling.resolve();
            return oldCompilation.promise;
        });
        const older = loadVerifiedWasmModule(options);
        const rejection = expect(older).rejects.toThrow('old compilation failed');
        await compiling.promise;

        const replacement = join(directory, 'replacement.wasm');
        await writeFile(replacement, wasm);
        await rename(replacement, filePath);
        const newer = await loadVerifiedWasmModule(options);
        oldCompilation.reject(new WebAssembly.CompileError('old compilation failed'));

        await rejection;
        expect((await loadVerifiedWasmModule(options)).module).toBe(newer.module);
    });

    it('shares a compile for the same identity and rechecks the replacement before reusing it', async () => {
        const options = { role: 'page-ops', filePath, expectedSha256: sha256 } as const;
        const compile = vi.spyOn(WebAssembly, 'compile');
        const [first, second] = await Promise.all([loadVerifiedWasmModule(options), loadVerifiedWasmModule(options)]);
        expect(first).toEqual({ module: second.module, sha256 });
        expect(first.module).toBe(second.module);
        expect(compile).toHaveBeenCalledOnce();
        const identity = (await readWasmFileIdentity(filePath))!;
        const replacement = join(directory, 'replacement.wasm');
        await writeFile(replacement, Uint8Array.of(...wasm.slice(0, 7), 1));
        await rename(replacement, filePath);
        await expect(loadVerifiedWasmModule({ ...options, expectedFileIdentity: identity })).rejects.toThrow(WasmIntegrityError);
        await expect(loadVerifiedWasmModule(options)).rejects.toThrow(WasmIntegrityError);
        expect(compile).toHaveBeenCalledOnce();
        await writeFile(filePath, wasm);
        await expect(loadVerifiedWasmModule(options)).resolves.toMatchObject({ sha256 });
        expect(compile).toHaveBeenCalledTimes(2);
    });
});
