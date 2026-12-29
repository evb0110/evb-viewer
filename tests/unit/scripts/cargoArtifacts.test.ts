import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';
import { createNativeToolBuildPlan } from '@scripts/build-native-tool.mjs';
import { getCargoBuildEnvironment, getCargoRustflags } from '@scripts/lib/build-environment.mjs';
import { computeNativeBuildId, getNativeExternalBuildInputs } from '@scripts/native-build-id.mjs';
import { createWasmToolBuildPlan } from '@scripts/build-wasm-tool.mjs';
import { GENERATED_NATIVE_TOOL_RESOURCES, getGeneratedNativeToolResource } from '@scripts/nativeResourceManifest';
import { BROWSER_WASM_PUBLIC_PATHS, getWasmArtifactsByCrateName, PREBUILT_WASM_FILES } from '@scripts/wasm-artifacts.mjs';
import { countWasmBulkMemory, lowerWasmBulkMemory } from '@scripts/lib/lower-wasm-bulk-memory.mjs';
import { existsSync } from 'node:fs';

interface ICargoArtifactsModule {
    computeCargoInputFingerprint: (options: {
        cargoArgs: string[];
        environment?: Record<string, string>;
        projectRoot: string;
        sourcePaths: string[];
        toolchain: Record<string, string>;
    }) => Promise<{
        fileCount: number;
        fingerprint: string;
    }>;
    copyCargoArtifactVerified: (
        sourcePath: string,
        destinationPath: string,
    ) => Promise<{
        byteLength: number;
        sha256: string;
    }>;
    discardCargoBuildFromOtherWrapperFlags: (options: {
        env: NodeJS.ProcessEnv;
        projectRoot: string;
        rustTarget?: string;
        targetDirectory: string;
    }) => void;
    getCargoArtifactPath: (options: { fileName: string; profile?: string; rustTarget?: string; targetDirectory: string }) => string;
    parseCargoToolBuildRequest: (
        argv: string[],
        usage: string,
    ) => {
        dryRun: boolean;
        help: boolean;
        toolId?: string;
    };
    parseCargoTargetDirectory: (metadataOutput: string) => string;
    readValidCargoBuildReceipt: (options: { binaryPath: string; fingerprint: string; receiptPath: string }) => Promise<unknown | null>;
    resolveCargoTargetDirectory: (options: {
        env?: NodeJS.ProcessEnv;
        manifestPath: string;
        projectRoot: string;
        runCommand?: (
            command: string,
            args: string[],
            options: {
                cwd: string;
                encoding: string;
                env: NodeJS.ProcessEnv;
            },
        ) => {
            status: number | null;
            stderr: string;
            stdout: string;
        };
    }) => string;
    writeCargoBuildReceipt: (options: {
        artifact: {
            byteLength: number;
            sha256: string;
        };
        binaryPath: string;
        fileCount: number;
        fingerprint: string;
        receiptPath: string;
        toolchain: Record<string, string>;
    }) => Promise<unknown>;
}

const {
    computeCargoInputFingerprint,
    copyCargoArtifactVerified,
    discardCargoBuildFromOtherWrapperFlags,
    getCargoArtifactPath,
    readValidCargoBuildReceipt,
    writeCargoBuildReceipt,
} = (await import(pathToFileURL(path.join(process.cwd(), 'scripts/cargo-artifacts.mjs')).href)) as ICargoArtifactsModule;

describe('Cargo artifact staging', () => {
    it.each(getNativeExternalBuildInputs('evb-engine'))('invalidates the native build ID and cache when %s changes', async (inputPath) => {
        const root = await mkdtemp(path.join(tmpdir(), 'evb-native-build-id-'));
        const inputs = getNativeExternalBuildInputs('evb-engine');
        try {
            for (const relativePath of [
                'native/Cargo.toml',
                'native/Cargo.lock',
                'native/rust-toolchain.toml',
                'native/evb-engine/Cargo.toml',
                'native/evb-engine/src/lib.rs',
                ...inputs,
            ]) {
                await mkdir(path.dirname(path.join(root, relativePath)), { recursive: true });
                await writeFile(path.join(root, relativePath), 'original');
            }
            const beforeId = computeNativeBuildId(root, 'evb-engine');
            const options = {
                cargoArgs: ['build'],
                projectRoot: root,
                sourcePaths: getNativeExternalBuildInputs('evb-engine').map((input) => path.join(root, input)),
                toolchain: { rustc: 'fixture' },
            };
            const beforeCache = await computeCargoInputFingerprint(options);
            await writeFile(path.join(root, inputPath), 'changed bytes');
            expect(computeNativeBuildId(root, 'evb-engine')).not.toBe(beforeId);
            expect((await computeCargoInputFingerprint(options)).fingerprint).not.toBe(beforeCache.fingerprint);
        } finally {
            await rm(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it('discards a target build compiled under other wrapper flags and keeps one compiled under the same', async () => {
        const targetDirectory = await mkdtemp(path.join(tmpdir(), 'cargo-wrapper-flags-'));
        try {
            const crate = getCargoArtifactPath({
                fileName: 'deps/libcrate.rlib',
                rustTarget: 'wasm32-unknown-unknown',
                targetDirectory,
            });
            const discard = (flags: string) =>
                discardCargoBuildFromOtherWrapperFlags({
                    env: { EVB_CARGO_RUSTFLAGS: flags },
                    projectRoot: process.cwd(),
                    rustTarget: 'wasm32-unknown-unknown',
                    targetDirectory,
                });
            await mkdir(path.dirname(crate), { recursive: true });
            await writeFile(crate, 'compiled before the wrapper recorded its flags');
            discard('["--remap-path-prefix=/a=/b"]');
            expect(existsSync(crate)).toBe(false);
            await mkdir(path.dirname(crate), { recursive: true });
            await writeFile(crate, 'compiled under the recorded flags');
            discard('["--remap-path-prefix=/a=/b"]');
            expect(await readFile(crate, 'utf8')).toBe('compiled under the recorded flags');
            discard('["--remap-path-prefix=/a=/c"]');
            expect(existsSync(crate)).toBe(false);
        } finally {
            await rm(targetDirectory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('restores a stripped wrapper-flags stamp from the cache mirror only when flags match', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'cargo-wrapper-mirror-'));
        try {
            const targetDirectory = path.join(tempRoot, 'native', 'target');
            const mirrorDir = path.join(tempRoot, '.tmp', 'cargo-wrapper-flags');
            const crate = getCargoArtifactPath({
                fileName: 'deps/libcrate.rlib',
                targetDirectory,
            });
            const profileStamp = path.join(path.dirname(path.dirname(crate)), '.evb-wrapper-flags');

            // Initial build records both the in-target stamp and the cache mirror stamp.
            discardCargoBuildFromOtherWrapperFlags({
                env: {
                    EVB_CARGO_RUSTFLAGS: '["--remap-path-prefix=/a=/b"]',
                    EVB_WRAPPER_FLAGS_MIRROR_DIR: mirrorDir,
                },
                projectRoot: process.cwd(),
                targetDirectory,
            });
            await mkdir(path.dirname(crate), { recursive: true });
            await writeFile(crate, 'cached-under-flags-b');

            // Simulate Swatinem/rust-cache cleanup stripping top-level files from target/release.
            await rm(profileStamp, { force: true });
            expect(existsSync(profileStamp)).toBe(false);

            // Restoring with identical flags preserves compiled deps and recreates the in-target stamp.
            discardCargoBuildFromOtherWrapperFlags({
                env: {
                    EVB_CARGO_RUSTFLAGS: '["--remap-path-prefix=/a=/b"]',
                    EVB_WRAPPER_FLAGS_MIRROR_DIR: mirrorDir,
                },
                projectRoot: process.cwd(),
                targetDirectory,
            });
            expect(await readFile(crate, 'utf8')).toBe('cached-under-flags-b');
            expect(existsSync(profileStamp)).toBe(true);

            // Simulate Swatinem/rust-cache stripping the in-target stamp again, then restoring under different flags.
            await rm(profileStamp, { force: true });
            discardCargoBuildFromOtherWrapperFlags({
                env: {
                    EVB_CARGO_RUSTFLAGS: '["--remap-path-prefix=/a=/different"]',
                    EVB_WRAPPER_FLAGS_MIRROR_DIR: mirrorDir,
                },
                projectRoot: process.cwd(),
                targetDirectory,
            });
            expect(existsSync(crate)).toBe(false);
            expect(existsSync(profileStamp)).toBe(true);
        } finally {
            await rm(tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });

    it('keeps a cloned target build across different worktree roots when normalized wrapper flags match', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'cargo-wrapper-worktrees-'));
        try {
            const worktreeA = path.join(tempRoot, 'wt-a');
            const worktreeB = path.join(tempRoot, 'wt-b');
            const targetDirectory = path.join(tempRoot, 'shared-target');
            const wrapperFiles = ['cargo-rustc-wrapper.mjs', 'cargo-rustc-wrapper.rs', 'cargo-rustc-launcher.mjs'];
            for (const worktree of [worktreeA, worktreeB]) {
                await mkdir(path.join(worktree, 'scripts', 'lib'), { recursive: true });
                for (const file of wrapperFiles) {
                    const content = await readFile(path.join(process.cwd(), 'scripts', 'lib', file));
                    await writeFile(path.join(worktree, 'scripts', 'lib', file), content);
                }
            }

            const crate = getCargoArtifactPath({
                fileName: 'deps/libcrate.rlib',
                rustTarget: 'wasm32-unknown-unknown',
                targetDirectory,
            });
            const makeFlags = (root: string) => ({
                EVB_CARGO_RUSTFLAGS: JSON.stringify([`--remap-path-prefix=${root}=/evb-viewer`]),
                EVB_CARGO_APPLE_RUSTFLAGS: JSON.stringify(['-C', `link-arg=-Wl,-oso_prefix,${root}`]),
                EVB_CARGO_WASM_RUSTFLAGS: JSON.stringify(['-C', 'target-feature=+simd128']),
            });

            discardCargoBuildFromOtherWrapperFlags({
                env: makeFlags(worktreeA),
                projectRoot: worktreeA,
                rustTarget: 'wasm32-unknown-unknown',
                targetDirectory,
            });
            await mkdir(path.dirname(crate), { recursive: true });
            await writeFile(crate, 'cloned-from-worktree-a');

            discardCargoBuildFromOtherWrapperFlags({
                env: makeFlags(worktreeB),
                projectRoot: worktreeB,
                rustTarget: 'wasm32-unknown-unknown',
                targetDirectory,
            });
            expect(await readFile(crate, 'utf8')).toBe('cloned-from-worktree-a');
        } finally {
            await rm(tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });

    it('enables sccache by default when available outside CI and respects opt-out and CI overrides', () => {
        const fakeRun = (status: number, stdout = 'sccache 0.21.0\n') => {
            const calls: Array<{ command: string; args: string[] }> = [];
            const runCommand = (command: string, args: string[]) => {
                calls.push({ command, args });
                return { status, stdout };
            };
            return { calls, runCommand };
        };

        const enabled = fakeRun(0);
        const resultDefault = getCargoBuildEnvironment({
            env: { CARGO_HOME: '/cargo', RUSTUP_HOME: '/rustup' },
            platform: 'darwin',
            projectRoot: '/repo',
            runCommand: enabled.runCommand,
        });
        expect(resultDefault.env.EVB_CARGO_INNER_WRAPPER).toBe('sccache');
        expect(resultDefault.sccache).toBe('sccache 0.21.0');
        expect(enabled.calls.some((call) => call.command === 'sccache')).toBe(true);

        const optedOut = fakeRun(0);
        const resultOptOut = getCargoBuildEnvironment({
            env: { CARGO_HOME: '/cargo', EVB_RUST_SCCACHE: '0', RUSTUP_HOME: '/rustup' },
            platform: 'darwin',
            projectRoot: '/repo',
            runCommand: optedOut.runCommand,
        });
        expect(resultOptOut.env.EVB_CARGO_INNER_WRAPPER).toBe('');
        expect(resultOptOut.sccache).toBe('disabled');
        expect(optedOut.calls.some((call) => call.command === 'sccache')).toBe(false);

        const ciDefault = fakeRun(0);
        const resultCi = getCargoBuildEnvironment({
            env: { CARGO_HOME: '/cargo', CI: 'true', RUSTUP_HOME: '/rustup' },
            platform: 'linux',
            projectRoot: '/repo',
            runCommand: ciDefault.runCommand,
        });
        expect(resultCi.env.EVB_CARGO_INNER_WRAPPER).toBe('');
        expect(resultCi.sccache).toBe('disabled');
        expect(ciDefault.calls.some((call) => call.command === 'sccache')).toBe(false);

        const ciExplicit = fakeRun(0);
        const resultCiExplicit = getCargoBuildEnvironment({
            env: { CARGO_HOME: '/cargo', CI: 'true', EVB_RUST_SCCACHE: '1', RUSTUP_HOME: '/rustup' },
            platform: 'linux',
            projectRoot: '/repo',
            runCommand: ciExplicit.runCommand,
        });
        expect(resultCiExplicit.env.EVB_CARGO_INNER_WRAPPER).toBe('sccache');
        expect(resultCiExplicit.sccache).toBe('sccache 0.21.0');

        const missing = fakeRun(1, '');
        const resultMissing = getCargoBuildEnvironment({
            env: { CARGO_HOME: '/cargo', RUSTUP_HOME: '/rustup' },
            platform: 'linux',
            projectRoot: '/repo',
            runCommand: missing.runCommand,
        });
        expect(resultMissing.env.EVB_CARGO_INNER_WRAPPER).toBe('');
        expect(resultMissing.sccache).toBe('unavailable');
    });

    it('proves staged bytes are identical to the Cargo build output', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-cargo-artifact-'));
        const sourcePath = path.join(tempRoot, 'native', 'target', 'release', 'evb-engine');
        const destinationPath = path.join(tempRoot, '.tmp', 'evb-engine', 'darwin-arm64', 'bin', 'evb-engine');
        const sourceBytes = Buffer.from('fresh-workspace-binary');

        try {
            await mkdir(path.dirname(sourcePath), { recursive: true });
            await mkdir(path.dirname(destinationPath), { recursive: true });
            await writeFile(sourcePath, sourceBytes);

            await expect(copyCargoArtifactVerified(sourcePath, destinationPath)).resolves.toEqual({
                byteLength: sourceBytes.byteLength,
                sha256: 'e409a299ecb918b9fada7382ed9437d1f7f2918c4ba3e6984be9a2737aff0625',
            });
            await expect(readFile(destinationPath)).resolves.toEqual(sourceBytes);
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('checks every byte of a staged binary, including a short final block', async () => {
        const root = await mkdtemp(path.join(tmpdir(), 'evb-cargo-receipt-'));
        const sourcePath = path.join(root, 'source');
        const binaryPath = path.join(root, 'staged');
        const receiptPath = path.join(root, 'receipt');
        const bytes = Buffer.alloc(2 * 1024 * 1024 + 13, 0x5a);
        const options = { binaryPath, receiptPath, fingerprint: 'input' };
        try {
            bytes.fill(0x41, 0, 1024 * 1024);
            await writeFile(sourcePath, bytes);
            const artifact = await copyCargoArtifactVerified(sourcePath, binaryPath);
            expect(artifact).toEqual({ byteLength: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex') });
            await writeCargoBuildReceipt({ ...options, artifact, fileCount: 1, toolchain: {} });
            await expect(readValidCargoBuildReceipt(options)).resolves.toMatchObject({ artifact });

            bytes[bytes.length - 1] = 0;
            await writeFile(binaryPath, bytes);
            await expect(readValidCargoBuildReceipt(options)).resolves.toBeNull();
            await writeFile(binaryPath, bytes.subarray(0, -13));
            await expect(readValidCargoBuildReceipt(options)).resolves.toBeNull();
            await rm(binaryPath);
            await expect(readValidCargoBuildReceipt(options)).resolves.toBeNull();
        } finally {
            await rm(root, { force: true, recursive: true });
        }
    });

    it('derives every native and WASM staging plan from artifact manifests', async () => {
        expect(GENERATED_NATIVE_TOOL_RESOURCES.map((tool) => tool.familyId)).toEqual(['windows-job-launcher', 'evb-engine']);
        for (const toolId of ['windows-job-launcher', 'evb-engine']) {
            const tool = getGeneratedNativeToolResource(toolId);
            const plan = createNativeToolBuildPlan({
                projectRoot: '/repo',
                target: {
                    binaryExtension: '.exe',
                    cargoTargetArgs: ['--target', 'aarch64-pc-windows-msvc'],
                    isHostTarget: false,
                    platform: 'win32',
                    platformArch: 'win32-arm64',
                    rustTarget: 'aarch64-pc-windows-msvc',
                },
                tool,
            });
            expect(plan.manifestPath).toBe(`native/${tool.crateName}/Cargo.toml`);
            expect(plan.destinationPath).toBe(path.join('/repo', '.tmp', tool.stagingName, 'win32-arm64', 'bin', `${tool.binaryName}.exe`));
            expect(plan.rustTarget).toBe('aarch64-pc-windows-msvc');
            expect(plan.cargoArgs).toContain('--bin');
            expect(plan.cargoArgs[plan.cargoArgs.indexOf('--bin') + 1]).toBe(tool.binaryName);
        }

        for (const crateName of ['evb-djvu', 'evb-engine', 'pdf-search']) {
            for (const artifact of getWasmArtifactsByCrateName(crateName)) {
                const plan = createWasmToolBuildPlan({
                    artifact,
                    env: { RUSTFLAGS: '--cfg existing' },
                    projectRoot: '/repo',
                });
                expect(plan.manifestPath).toBe(`native/${crateName}/Cargo.toml`);
                expect(plan.destinationPath).toBe(path.join('/repo', artifact.publicRelativePath));
                expect(plan.requiredExports).toBe(artifact.requiredExports);
                expect(plan.rustflags).toContain('--remap-path-prefix=/repo=/evb-viewer');
                expect(plan.cargoArgs).toContain(artifact.rustTarget);
            }
        }
        expect(
            getWasmArtifactsByCrateName('evb-djvu').map((artifact) => [
                artifact.publicRelativePath,
                artifact.rustTarget,
                artifact.cargoFeatures ?? [],
                artifact.cargoTargetDir ?? null,
            ]),
        ).toEqual([['public/wasm/evb-djvu.wasm', 'wasm32-unknown-unknown', ['viewer-wasm'], null]]);
        expect(
            getWasmArtifactsByCrateName('evb-engine').map((artifact) => [
                artifact.publicRelativePath,
                artifact.rustTarget,
                artifact.cargoTargetDir ?? null,
                Boolean(artifact.lowerBulkMemory),
            ]),
        ).toEqual([
            ['public/wasm/evb-engine.wasm', 'wasm32-unknown-unknown', null, false],
            // Its own target directory lets it build concurrently with the default one.
            ['public/wasm/evb-engine-threads.wasm', 'wasm32-wasip1-threads', 'native/target/wasm-threads', true],
        ]);
        const [, threads] = getWasmArtifactsByCrateName('evb-engine');
        expect(createWasmToolBuildPlan({ artifact: threads!, env: {}, projectRoot: '/repo' }).cargoArgs).toEqual(
            expect.arrayContaining(['--target-dir', 'native/target/wasm-threads']),
        );
        expect(getWasmArtifactsByCrateName('pdf-search').map((artifact) => [artifact.publicRelativePath, artifact.rustTarget])).toEqual([
            ['public/wasm/evb-pdf-search.wasm', 'wasm32-unknown-unknown'],
        ]);
        expect(PREBUILT_WASM_FILES.map((file) => file.publicRelativePath)).toEqual([
            'public/wasm/evb-pdf-reader.wasm',
            'public/wasm/evb-pdf-tile.wasm',
        ]);
        expect(BROWSER_WASM_PUBLIC_PATHS).toHaveLength(6);
        expect(() => getWasmArtifactsByCrateName('evb-raster-io')).toThrow('Unknown WASM artifact crate: evb-raster-io');
        expect(() => getWasmArtifactsByCrateName('not-a-crate')).toThrow('Unknown WASM artifact crate: not-a-crate');
    });
});

// A minimal WebAssembly encoder for the lowering's test modules.
function leb(value: number | bigint, signed = false, width = 0): number[] {
    let remaining = BigInt(value);
    const out: number[] = [];
    for (;;) {
        const byte = Number(remaining & 0x7fn);
        remaining >>= 7n;
        const done = signed ? (remaining === 0n && !(byte & 0x40)) || (remaining === -1n && Boolean(byte & 0x40)) : remaining === 0n;
        if (done && out.length + 1 >= width) {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
        if (done) {
            // Pad a non-minimal encoding with continuation bytes of the sign.
            const fill = signed && remaining === -1n ? 0x7f : 0x00;
            while (out.length + 1 < width) {
                out.push(fill | 0x80);
            }
            out.push(fill);
            return out;
        }
    }
}
const wasmVector = (items: number[][]) => [...leb(items.length), ...items.flat()];
const wasmSection = (id: number, content: number[]) => [id, ...leb(content.length), ...content];
const wasmName = (name: string) => [...leb(name.length), ...Buffer.from(name)];
const wasmModule = (...sections: number[][]) => Uint8Array.from([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0, ...sections.flat()]);
const wasmBody = (code: number[], locals: number[][] = []) => {
    const body = [...wasmVector(locals), ...code, 0x0b];
    return [...leb(body.length), ...body];
};
const I32 = 0x7f;
const memoryImport = (name: string, shared: boolean) => [
    ...wasmName('env'),
    ...wasmName(name),
    0x02,
    ...(shared ? [0x03, 1, 1] : [0x00, 1]),
];
const MEMORY_COPY = [0xfc, 0x0a, 0x00, 0x00];
const MEMORY_FILL = [0xfc, 0x0b, 0x00];
const get = (local: number) => [0x20, local];
const i32 = (value: number) => [0x41, ...leb(value, true)];

/** A module whose `copy` and `fill` exports run the two bulk instructions on an imported memory. */
function bulkMemoryModule(shared: boolean) {
    return wasmModule(
        wasmSection(1, wasmVector([[0x60, 3, I32, I32, I32, 0]])),
        wasmSection(2, wasmVector([memoryImport('memory', shared)])),
        wasmSection(3, wasmVector([[0], [0]])),
        wasmSection(
            7,
            wasmVector([
                [...wasmName('copy'), 0, 0],
                [...wasmName('fill'), 0, 1],
            ]),
        ),
        wasmSection(
            10,
            wasmVector([
                wasmBody([...get(0), ...get(1), ...get(2), ...MEMORY_COPY]),
                wasmBody([...get(0), ...get(1), ...get(2), ...MEMORY_FILL]),
            ]),
        ),
    );
}

function instantiate(bytes: Uint8Array<ArrayBuffer>, imports: WebAssembly.Imports) {
    return new WebAssembly.Instance(new WebAssembly.Module(bytes), imports).exports as Record<string, (...args: number[]) => number>;
}

describe('browser WASM bulk memory lowering', () => {
    for (const shared of [false, true]) {
        it(`copies and fills a${shared ? ' shared' : 'n unshared'} memory exactly as memory.copy and memory.fill do`, () => {
            const original = bulkMemoryModule(shared);
            const { bytes, lowered } = lowerWasmBulkMemory(original);
            expect(lowered).toEqual({ copy: 1, fill: 1 });
            expect(countWasmBulkMemory(bytes)).toEqual({ copy: 0, fill: 0 });
            const pattern = Uint8Array.from({ length: 65536 }, (_, index) => (index * 7 + 3) & 0xff);
            const engines = [original, bytes].map((moduleBytes) => {
                const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared });
                return { memory, exports: instantiate(moduleBytes, { env: { memory } }) };
            });
            const end = 65536;
            const cases: Array<['copy' | 'fill', number, number, number]> = [];
            const lengths = [...Array.from({ length: 136 }, (_, index) => index), 191, 192, 193, 255, 256, 257];
            for (const length of lengths) {
                for (const base of [0, 1, 3, 15, 16, 1000, end - length]) {
                    for (const delta of [-65, -64, -63, -40, -17, -16, -15, -9, -8, -7, -1, 0, 1, 7, 8, 9, 15, 16, 17, 40, 63, 64, 65]) {
                        const source = base + delta;
                        if (source >= 0 && source + length <= end) {
                            cases.push(['copy', base, source, length]);
                        }
                    }
                    for (const value of [0, 1, 0x7f, 0x80, 0xff, 0x1ab, -1, -128]) {
                        cases.push(['fill', base, value, length]);
                    }
                }
            }
            cases.push(['copy', end, 0, 0], ['copy', 0, end, 0], ['fill', end, 9, 0]);
            for (const [kind, destination, sourceOrValue, length] of cases) {
                const results = engines.map(({ memory, exports }) => {
                    const view = new Uint8Array(memory.buffer);
                    view.set(pattern);
                    exports[kind]!(destination, sourceOrValue, length);
                    return view.slice();
                });
                expect(Buffer.compare(results[0]!, results[1]!), `${kind}(${destination}, ${sourceOrValue}, ${length})`).toBe(0);
            }
            expect(cases.length).toBeGreaterThan(20_000);
        });
    }

    it('keeps imports, tables, start, passive segments and indirect calls working', () => {
        const T_VOID = 0;
        const T_LOG = 1;
        const T_RESULT = 2;
        const original = wasmModule(
            wasmSection(
                1,
                wasmVector([
                    [0x60, 0, 0],
                    [0x60, 1, I32, 0],
                    [0x60, 0, 1, I32],
                ]),
            ),
            wasmSection(2, wasmVector([memoryImport('memory', false), [...wasmName('env'), ...wasmName('log'), 0x00, T_LOG]])),
            // 1: start, 2: indirect target, 3: run
            wasmSection(3, wasmVector([[T_VOID], [T_RESULT], [T_RESULT]])),
            wasmSection(4, wasmVector([[0x70, 0x00, 1]])),
            wasmSection(7, wasmVector([[...wasmName('run'), 0, 3]])),
            wasmSection(8, leb(1)),
            wasmSection(9, wasmVector([[0x00, ...i32(0), 0x0b, ...wasmVector([[2]])]])),
            wasmSection(12, leb(1)),
            wasmSection(
                10,
                wasmVector([
                    wasmBody([...i32(100), ...i32(1), 0x36, 0x02, 0x00]),
                    wasmBody([...i32(7), 0x10, 0, ...i32(42)]),
                    wasmBody([
                        ...i32(200),
                        ...i32(0),
                        ...i32(8),
                        0xfc,
                        0x08,
                        0x00,
                        0x00,
                        0xfc,
                        0x09,
                        0x00,
                        ...i32(300),
                        ...i32(200),
                        ...i32(8),
                        ...MEMORY_COPY,
                        ...i32(400),
                        ...i32(0x5a),
                        ...i32(4),
                        ...MEMORY_FILL,
                        0xd2,
                        2,
                        0x1a,
                        ...i32(0),
                        0x11,
                        T_RESULT,
                        0x00,
                    ]),
                ]),
            ),
            wasmSection(11, wasmVector([[0x01, ...wasmVector([...Buffer.from('ABCDEFGH')].map((byte) => [byte]))]])),
        );
        const { bytes } = lowerWasmBulkMemory(original);
        const outcomes = [original, bytes].map((moduleBytes) => {
            const memory = new WebAssembly.Memory({ initial: 1 });
            const logged: number[] = [];
            const exports = instantiate(moduleBytes, { env: { memory, log: (value: number) => logged.push(value) } });
            return { result: exports.run!(), logged, memory: new Uint8Array(memory.buffer).slice(0, 512) };
        });
        expect(outcomes[0]!.result).toBe(42);
        expect(outcomes[0]!.logged).toEqual([7]);
        expect(Buffer.from(outcomes[0]!.memory.subarray(300, 308)).toString()).toBe('ABCDEFGH');
        expect(outcomes[1]).toEqual(outcomes[0]);
    });

    it('reads a memory index in a load and refuses bulk memory on another memory', () => {
        const twoMemories = (code: number[]) =>
            wasmModule(
                wasmSection(1, wasmVector([[0x60, 0, 1, I32]])),
                wasmSection(2, wasmVector([memoryImport('m0', false), memoryImport('m1', false)])),
                wasmSection(3, wasmVector([[0]])),
                wasmSection(7, wasmVector([[...wasmName('run'), 0, 0]])),
                wasmSection(10, wasmVector([wasmBody(code)])),
            );
        // i32.load from memory 1 at offset 1404, whose LEB128 bytes read as memory.copy.
        const load = twoMemories([...i32(0), ...i32(5), ...i32(1), ...MEMORY_FILL, ...i32(0), 0x28, 0x40, 0x01, ...leb(1404)]);
        expect(countWasmBulkMemory(load)).toEqual({ copy: 0, fill: 1 });
        const m0 = new WebAssembly.Memory({ initial: 1 });
        const m1 = new WebAssembly.Memory({ initial: 1 });
        new DataView(m1.buffer).setInt32(1404, 123456, true);
        expect(instantiate(lowerWasmBulkMemory(load).bytes, { env: { m0, m1 } }).run!()).toBe(123456);
        expect(new Uint8Array(m0.buffer)[0]).toBe(5);

        const fillSecond = twoMemories([...i32(0), ...i32(5), ...i32(1), 0xfc, 0x0b, 0x01, ...i32(0)]);
        expect(() => lowerWasmBulkMemory(fillSecond)).toThrow(/targets memory 1/u);
    });

    it('passes WebAssembly SIMD128 instructions through unchanged and refuses unknown opcodes', () => {
        // v128.const containing bytes that mimic memory.copy (0xfc 0x0a 0x00 0x00),
        // i8x16.shuffle, i8x16.extract_lane_u, v128.load, v128.load8_lane, and memory.fill.
        const simdModule = wasmModule(
            wasmSection(1, wasmVector([[0x60, 0, 1, I32]])),
            wasmSection(2, wasmVector([memoryImport('memory', false)])),
            wasmSection(3, wasmVector([[0]])),
            wasmSection(7, wasmVector([[...wasmName('run'), 0, 0]])),
            wasmSection(
                10,
                wasmVector([
                    wasmBody([
                        ...i32(0),
                        ...i32(0x11),
                        ...i32(16),
                        ...MEMORY_FILL,
                        // v128.const with fake memory.copy bytes inside immediate
                        0xfd,
                        0x0c,
                        0xfc,
                        0x0a,
                        0x00,
                        0x00,
                        0xfc,
                        0x0b,
                        0x00,
                        0x01,
                        0x02,
                        0x03,
                        0x04,
                        0x05,
                        0x06,
                        0x07,
                        0x08,
                        0x09,
                        // v128.load align=0 offset=0
                        ...i32(0),
                        0xfd,
                        0x00,
                        0x00,
                        0x00,
                        // i8x16.add (0x6e, no immediate)
                        0xfd,
                        0x6e,
                        // i8x16.extract_lane_u lane 7 (0x16, 1-byte laneidx) -> 0x01 + 0x11 = 0x12
                        0xfd,
                        0x16,
                        0x07,
                    ]),
                ]),
            ),
        );
        expect(countWasmBulkMemory(simdModule)).toEqual({ copy: 0, fill: 1 });
        const { bytes, lowered } = lowerWasmBulkMemory(simdModule);
        expect(lowered).toEqual({ copy: 0, fill: 1 });
        expect(countWasmBulkMemory(bytes)).toEqual({ copy: 0, fill: 0 });
        const memory = new WebAssembly.Memory({ initial: 1 });
        expect(instantiate(bytes, { env: { memory } }).run!()).toBe(0x12);

        const unknownGc = wasmModule(
            wasmSection(1, wasmVector([[0x60, 0, 0]])),
            wasmSection(3, wasmVector([[0]])),
            wasmSection(10, wasmVector([wasmBody([0xfb, 0x00])])),
        );
        expect(() => lowerWasmBulkMemory(unknownGc)).toThrow(/Unknown WebAssembly instruction 0xfb/u);

        const relaxedSimd = wasmModule(
            wasmSection(1, wasmVector([[0x60, 0, 0]])),
            wasmSection(2, wasmVector([memoryImport('memory', false)])),
            wasmSection(3, wasmVector([[0]])),
            wasmSection(
                10,
                wasmVector([
                    wasmBody([
                        0x41,
                        0,
                        0x41,
                        1,
                        0x41,
                        1,
                        ...MEMORY_FILL,
                        0xfd,
                        0x0c,
                        ...Array.from({ length: 16 }, () => 0),
                        0xfd,
                        0x0c,
                        ...Array.from({ length: 16 }, () => 0),
                        0xfd,
                        0x0c,
                        ...Array.from({ length: 16 }, () => 0),
                        0xfd,
                        ...leb(0x105),
                        0x1a,
                    ]),
                ]),
            ),
        );
        expect(countWasmBulkMemory(lowerWasmBulkMemory(relaxedSimd).bytes)).toEqual({ copy: 0, fill: 0 });

        const unknownSimd = wasmModule(
            wasmSection(1, wasmVector([[0x60, 0, 0]])),
            wasmSection(3, wasmVector([[0]])),
            wasmSection(10, wasmVector([wasmBody([0xfd, ...leb(0x114)])])),
        );
        expect(() => lowerWasmBulkMemory(unknownSimd)).toThrow(/Unknown WebAssembly 0xfd instruction 276/u);
    });

    it('reads five- and ten-byte LEB128 immediates', () => {
        const original = wasmModule(
            wasmSection(1, wasmVector([[0x60, 0, 1, I32]])),
            wasmSection(2, wasmVector([memoryImport('memory', false)])),
            wasmSection(3, wasmVector([[0]])),
            wasmSection(7, wasmVector([[...wasmName('run'), 0, 0]])),
            wasmSection(
                10,
                wasmVector([
                    wasmBody([
                        0x41,
                        ...leb(0, true, 5),
                        0x41,
                        ...leb(7, true, 5),
                        0x41,
                        ...leb(1, true, 5),
                        ...MEMORY_FILL,
                        0x42,
                        ...leb(-5n, true, 10),
                        0xa7,
                    ]),
                ]),
            ),
        );
        const memory = new WebAssembly.Memory({ initial: 1 });
        expect(instantiate(lowerWasmBulkMemory(original).bytes, { env: { memory } }).run!()).toBe(-5);
        expect(new Uint8Array(memory.buffer)[0]).toBe(7);
    });

    it('traps before writing when a range would wrap past 4 GiB', () => {
        const memory = new WebAssembly.Memory({ initial: 1 });
        const exports = instantiate(lowerWasmBulkMemory(bulkMemoryModule(false)).bytes, { env: { memory } });
        const before = new Uint8Array(memory.buffer).slice();
        expect(() => exports.copy!(0, 0xffffffff, 2)).toThrow(/unreachable/u);
        expect(() => exports.copy!(0xfffffff0, 0, 17)).toThrow(/unreachable/u);
        expect(() => exports.copy!(0, 0xffffffc0, 65)).toThrow(/unreachable/u);
        expect(() => exports.copy!(0xffffffc0, 0xffffffc0, 65)).toThrow(/unreachable/u);
        expect(() => exports.fill!(0xfffffff8, 0xaa, 16)).toThrow(/unreachable/u);
        expect(() => exports.fill!(0xffffffc0, 0xaa, 65)).toThrow(/unreachable/u);
        expect(Buffer.compare(new Uint8Array(memory.buffer), before)).toBe(0);
    });

    it('skips spawning rustc for rust-src path remapping when pinned rust-src is absent under RUSTUP_HOME', async () => {
        const root = await mkdtemp(path.join(tmpdir(), 'evb-rust-src-remap-'));
        try {
            const rustupHome = path.join(root, 'rustup');
            await mkdir(path.join(rustupHome, 'toolchains', '1.89.0-x86_64-unknown-linux-gnu', 'bin'), { recursive: true });
            await writeFile(path.join(root, 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.89.0"\n', 'utf8');
            const flagsWithoutSrc = getCargoRustflags({
                env: {
                    CARGO_HOME: path.join(root, 'cargo'),
                    HOME: root,
                    PATH: path.join(root, 'empty-bin'),
                    RUSTUP_HOME: rustupHome,
                },
                projectRoot: root,
            });
            expect(flagsWithoutSrc.join(' ')).not.toContain('=/rustc/');
            expect(flagsWithoutSrc).toContain(`--remap-path-prefix=${root}=/evb-viewer`);
        } finally {
            await rm(root, { recursive: true, force: true });
        }
    });
});
