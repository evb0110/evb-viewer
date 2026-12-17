import { createHash } from 'node:crypto';
import { existsSync, readFileSync, statSync, type BigIntStats } from 'node:fs';
import { readFile, stat } from 'node:fs/promises';
import { join, resolve, sep } from 'node:path';
import { readWasmStageRecords } from './wasmStageRecords.mjs';

export type TDesktopWasmRole =
    | 'page-ops'
    | 'pdf-tile'
    | 'qpdf'
    | 'search'
    | 'djvu'
    | 'ocr'
    | 'ocr-threads'
    | 'scan-cleanup'
    | 'scan-cleanup-threads'
    | 'raster-io'
    | 'pdf-image-combine-host';

declare const __EVB_DESKTOP_WASM_SHA256__: Partial<Record<TDesktopWasmRole, string>> | undefined;

export class WasmIntegrityError extends Error {
    readonly code = 'wasm-integrity';

    constructor(role: TDesktopWasmRole, reason: string) {
        super(`WASM integrity check failed for ${role}: ${reason}`);
        this.name = 'WasmIntegrityError';
    }
}

export function isWasmIntegrityError(error: unknown): error is WasmIntegrityError {
    return error instanceof WasmIntegrityError || (error instanceof Error && Reflect.get(error, 'code') === 'wasm-integrity');
}

export function readExpectedDesktopWasmSha256(
    role: TDesktopWasmRole,
    { explicit, stagedArtifactId }: { explicit?: string | undefined; stagedArtifactId?: string | undefined } = {},
) {
    const manifest = typeof __EVB_DESKTOP_WASM_SHA256__ === 'undefined' ? undefined : __EVB_DESKTOP_WASM_SHA256__;
    let expected = manifest === undefined ? explicit : manifest[role];
    if (expected === undefined && manifest === undefined && stagedArtifactId !== undefined) {
        expected = readWasmStageRecords(resolve(import.meta.dirname, '../..'))[stagedArtifactId]?.sha256;
    }
    if (typeof expected !== 'string' || !/^[0-9a-f]{64}$/u.test(expected)) {
        throw new WasmIntegrityError(role, 'missing or invalid expected SHA-256');
    }
    if (explicit !== undefined && explicit !== expected) {
        throw new WasmIntegrityError(role, 'explicit SHA-256 disagrees with the embedded manifest');
    }
    return expected;
}

interface IVerifiedWasmLoadOptions {
    role: TDesktopWasmRole;
    filePath: string;
    expectedSha256?: string | undefined;
    expectedFileIdentity?: string | undefined;
    cache?: boolean;
}

function wasmFileIdentity(st: BigIntStats) {
    return st.isFile() && st.size > 0n ? [st.dev, st.ino, st.size, st.mtimeNs, st.ctimeNs].join(':') : null;
}

function readAsarWitnessPath(filePath: string) {
    const boundary = `${sep}app.asar${sep}`;
    const end = filePath.indexOf(boundary);
    if (end === -1) {
        return undefined;
    }
    const originalFs = process.getBuiltinModule('original-fs') as typeof import('node:fs') | undefined;
    if (!originalFs) {
        return undefined;
    }
    const archiveEnd = end + boundary.length - 1;
    const archivePath = filePath.slice(0, archiveEnd);
    const unpackedPath = `${archivePath}.unpacked${filePath.slice(archiveEnd)}`;
    // Electron synthesizes a fresh inode for each ASAR entry stat. Witness the physical file that backs the entry.
    return { originalFs, path: originalFs.existsSync(unpackedPath) ? unpackedPath : archivePath };
}

export async function readWasmFileIdentity(filePath: string) {
    const witness = readAsarWitnessPath(filePath);
    return wasmFileIdentity(
        witness ? await witness.originalFs.promises.stat(witness.path, { bigint: true }) : await stat(filePath, { bigint: true }),
    );
}

export function readWasmFileIdentitySync(filePath: string) {
    const witness = readAsarWitnessPath(filePath);
    return wasmFileIdentity(witness ? witness.originalFs.statSync(witness.path, { bigint: true }) : statSync(filePath, { bigint: true }));
}

function assertFileIdentity(role: TDesktopWasmRole, actual: string | null, expected?: string): asserts actual is string {
    if (actual === null || (expected !== undefined && actual !== expected)) {
        throw new WasmIntegrityError(role, 'WASM file identity changed or is not a nonempty regular file');
    }
}

function verifyDigest(role: TDesktopWasmRole, bytes: Buffer, expected: string) {
    if (createHash('sha256').update(bytes).digest('hex') !== expected) {
        throw new WasmIntegrityError(role, 'SHA-256 mismatch');
    }
}

export function readVerifiedWasmBytesSync({ role, filePath, expectedSha256, expectedFileIdentity }: IVerifiedWasmLoadOptions) {
    const sha256 = readExpectedDesktopWasmSha256(role, { explicit: expectedSha256 });
    const identity = readWasmFileIdentitySync(filePath);
    assertFileIdentity(role, identity, expectedFileIdentity);
    const bytes = readFileSync(filePath);
    assertFileIdentity(role, readWasmFileIdentitySync(filePath), identity);
    verifyDigest(role, bytes, sha256);
    return { bytes, sha256 };
}

export function loadVerifiedWasmModuleSync(options: IVerifiedWasmLoadOptions) {
    const { bytes, sha256 } = readVerifiedWasmBytesSync(options);
    return { module: new WebAssembly.Module(bytes), sha256 };
}

interface ICachedWasmModule {
    identity: string;
    sha256: string;
    pending: Promise<{ module: WebAssembly.Module; sha256: string }>;
}

const caches = new Map<TDesktopWasmRole, Map<string, ICachedWasmModule>>();
const compilingHostCombine = new Map<string, Promise<WebAssembly.Module>>();

export interface IResolvePackagedOrDevWasmPathOptions {
    fileName: string;
    currentDir: string;
    envOverridePath?: string | undefined;
    isPackaged?: boolean | undefined;
    resourcesPath?: string | undefined;
}

/** Resolves a bundled `public/wasm/<fileName>` artifact in packaged ASAR or local dev layouts. */
export function resolvePackagedOrDevWasmPath(options: IResolvePackagedOrDevWasmPathOptions): string | null {
    const override = options.envOverridePath?.trim();
    if (override) {
        const resolved = resolve(override);
        return existsSync(resolved) ? resolved : null;
    }
    const isPackaged = options.isPackaged ?? options.currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = options.resourcesPath ?? (process as NodeJS.Process & { resourcesPath?: string }).resourcesPath;
        const candidates = [
            ...(resourcesPath
                ? [
                      join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', options.fileName),
                      join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'wasm', options.fileName),
                  ]
                : []),
            join(options.currentDir, '..', 'nuxt-output', 'public', 'wasm', options.fileName),
        ];
        return candidates.find((candidate) => existsSync(candidate)) ?? null;
    }
    // A repository root resolves its own stage before any ancestor's: a checkout nested
    // inside another (a worktree under .devkit/) must not load the outer checkout's WASM.
    const candidates = [
        join(options.currentDir, 'public', 'wasm', options.fileName),
        join(options.currentDir, '..', 'public', 'wasm', options.fileName),
        join(options.currentDir, '..', '..', 'public', 'wasm', options.fileName),
        join(options.currentDir, '..', '..', '..', 'public', 'wasm', options.fileName),
        join(process.cwd(), 'public', 'wasm', options.fileName),
    ];
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

export async function loadVerifiedWasmModule({
    role,
    filePath,
    expectedSha256,
    expectedFileIdentity,
    cache = true,
}: IVerifiedWasmLoadOptions) {
    const sha256 = readExpectedDesktopWasmSha256(role, { explicit: expectedSha256 });
    const path = resolve(filePath);
    const identity = await readWasmFileIdentity(path);
    assertFileIdentity(role, identity, expectedFileIdentity);
    let entries = caches.get(role);
    if (cache && entries === undefined) {
        entries = new Map();
        caches.set(role, entries);
    }
    const existing = cache ? entries?.get(path) : undefined;
    if (existing?.identity === identity && existing.sha256 === sha256) {
        return existing.pending;
    }
    const pending = (async () => {
        const bytes = await readFile(path);
        assertFileIdentity(role, await readWasmFileIdentity(path), identity);
        verifyDigest(role, bytes, sha256);
        const existingCompile = role === 'pdf-image-combine-host' ? compilingHostCombine.get(sha256) : undefined;
        if (existingCompile) {
            return { module: await existingCompile, sha256 };
        }
        const compilation = WebAssembly.compile(bytes);
        if (role === 'pdf-image-combine-host') {
            const compiling = compilation.finally(() => compilingHostCombine.delete(sha256));
            compilingHostCombine.set(sha256, compiling);
            return { module: await compiling, sha256 };
        }
        return { module: await compilation, sha256 };
    })();
    if (cache && entries !== undefined) {
        const activeEntries = entries;
        const maxPaths =
            role === 'page-ops' ? 16 : role === 'search' || role === 'scan-cleanup' || role === 'scan-cleanup-threads' ? 1 : Infinity;
        activeEntries.delete(path);
        if (activeEntries.size >= maxPaths) {
            activeEntries.delete(activeEntries.keys().next().value!);
        }
        activeEntries.set(path, { identity, sha256, pending });
        void pending.catch(() => {
            if (activeEntries.get(path)?.pending === pending) {
                activeEntries.delete(path);
            }
        });
    }
    return pending;
}
