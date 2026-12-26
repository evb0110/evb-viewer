/** The browser target every browser WASM tool is built for. */
export const WASM_TARGET = 'wasm32-unknown-unknown';
/** The target of WASM engines that run on threads over a shared memory (web and extension). */
const WASM_THREADS_TARGET = 'wasm32-wasip1-threads';

/**
 * @typedef {import('./lib/wasm-binary-abi.mjs').IWasmAbiSpec} IWasmAbiSpec
 */
/**
 * A deployed WASM file. First-party tools have a declared ABI, while prebuilt
 * engines are pinned by digest.
 * @typedef {{relativePath: string, requiredExports: string[], abi?: IWasmAbiSpec}} IRequiredWebWasmAsset
 */
/**
 * One WASM file built by cargo. `id` keys its recorded build identity; a crate
 * can have several artifacts, one per Rust target or feature set.
 * `cargoTargetDir` isolates a build's Cargo cache from default artifacts of
 * the same crate, and lets it compile concurrently with them.
 * `lowerBulkMemory` replaces `memory.copy` and `memory.fill` after the link
 * (see scripts/lib/lower-wasm-bulk-memory.mjs).
 * @typedef {{abi: IWasmAbiSpec, builtFileName: string, cargoFeatures?: string[], cargoTargetDir?: string, crateName: string, id: string, label: string, lowerBulkMemory?: boolean, manifestPath: string, packageName: string, publicRelativePath: string, requiredExports: string[], rustTarget: string, rustflags: string[]}} IWasmArtifact
 */
/**
 * A prebuilt viewer module and its pin.
 * @typedef {{bytes: number, label: string, publicRelativePath: string, sha256: string, url: string}} IPrebuiltWasmFile
 */

/**
 * @param {import('./lib/wasm-binary-abi.mjs').TValType[]} params
 * @param {import('./lib/wasm-binary-abi.mjs').TValType[]} [results]
 * @returns {import('./lib/wasm-binary-abi.mjs').IFunction}
 */
function wasmFunction(params, results = ['i32']) {
    return { kind: 'func', params, results };
}

/**
 * @param {string} module
 * @param {Record<string, import('./lib/wasm-binary-abi.mjs').IFunction>} functions
 */
function functionImports(module, functions) {
    return Object.entries(functions).map(([name, signature]) => ({ module, name, ...signature }));
}

/**
 * @param {string} prefix
 * @param {string} entryPoint
 * @param {{exports?: IWasmAbiSpec['exports'], imports?: IWasmAbiSpec['imports'], memory?: IWasmAbiSpec['memory']}} [extra]
 * @returns {IWasmAbiSpec}
 */
function createStandardWasmToolAbi(prefix, entryPoint, extra = {}) {
    const pointerOrLength = wasmFunction([]);
    return {
        exports: {
            memory: { kind: 'memory' },
            evb_wasm_request_allocation_abi_version: wasmFunction([]),
            [`${prefix}_alloc`]: wasmFunction(['i32']),
            [`${prefix}_free`]: wasmFunction(['i32', 'i32'], []),
            [`${prefix}_${entryPoint}`]: wasmFunction(['i32', 'i32']),
            [`${prefix}_output_ptr`]: pointerOrLength,
            [`${prefix}_output_len`]: pointerOrLength,
            [`${prefix}_error_ptr`]: pointerOrLength,
            [`${prefix}_error_len`]: pointerOrLength,
            ...extra.exports,
        },
        imports: extra.imports ?? [],
        memory: extra.memory ?? { direction: 'defined', shared: false, memory64: false },
    };
}

const threadedMemory = { hasMax: true, shared: true, memory64: false, initial: 256, max: 65536 };

const engineImports = functionImports('evb_host', {
    evb_host_source_len: wasmFunction(['i32'], ['f64']),
    evb_host_source_read: wasmFunction(['i32', 'f64', 'i32', 'i32']),
    evb_host_open: wasmFunction(['i32', 'i32', 'i32']),
    evb_host_write: wasmFunction(['i32', 'i32', 'i32']),
    evb_host_move: wasmFunction(['i32', 'i32', 'i32', 'i32']),
    evb_host_progress: wasmFunction(['i32', 'i32'], []),
});

/** @type {Record<string, IWasmAbiSpec>} */
const firstPartyAbis = {
    'wasm/evb-djvu.wasm': createStandardWasmToolAbi('evb_djvu', 'run'),
    'wasm/evb-engine.wasm': createStandardWasmToolAbi('evb_engine', 'run', {
        exports: { __getrandom_v03_custom: wasmFunction(['i32', 'i32']) },
        imports: [
            ...engineImports,
            ...functionImports('env', { evb_now_ms: wasmFunction([], ['f64']) }),
            ...functionImports('evb_host', { evb_host_random_fill: wasmFunction(['i32', 'i32']) }),
        ],
    }),
    'wasm/evb-engine-threads.wasm': createStandardWasmToolAbi('evb_engine', 'run', {
        exports: {
            _initialize: wasmFunction([], []),
            wasi_thread_start: wasmFunction(['i32', 'i32'], []),
            evb_engine_start_threads: wasmFunction(['i32']),
            evb_engine_thread_fault_ptr: wasmFunction([]),
        },
        imports: [
            { module: 'env', name: 'memory', kind: 'memory', limits: threadedMemory },
            ...engineImports,
            ...functionImports('wasi_snapshot_preview1', {
                clock_time_get: wasmFunction(['i32', 'i64', 'i32']),
                fd_filestat_get: wasmFunction(['i32', 'i32']),
                path_filestat_get: wasmFunction(['i32', 'i32', 'i32', 'i32', 'i32']),
                fd_read: wasmFunction(['i32', 'i32', 'i32', 'i32']),
                fd_seek: wasmFunction(['i32', 'i64', 'i32', 'i32']),
                fd_tell: wasmFunction(['i32', 'i32']),
                path_open: wasmFunction(['i32', 'i32', 'i32', 'i32', 'i32', 'i64', 'i64', 'i32', 'i32']),
                fd_close: wasmFunction(['i32']),
                fd_prestat_get: wasmFunction(['i32', 'i32']),
                fd_prestat_dir_name: wasmFunction(['i32', 'i32', 'i32']),
                fd_write: wasmFunction(['i32', 'i32', 'i32', 'i32']),
                sched_yield: wasmFunction([]),
                random_get: wasmFunction(['i32', 'i32']),
                environ_get: wasmFunction(['i32', 'i32']),
                environ_sizes_get: wasmFunction(['i32', 'i32']),
                proc_exit: wasmFunction(['i32'], []),
            }),
            ...functionImports('wasi', { 'thread-spawn': wasmFunction(['i32']) }),
        ],
        memory: { direction: 'imported', ...threadedMemory },
    }),
    'wasm/evb-pdf-reader.wasm': createStandardWasmToolAbi('evb_pdf_reader', 'run', {
        exports: {
            __getrandom_v03_custom: wasmFunction(['i32', 'i32']),
        },
        imports: functionImports('evb_host', {
            evb_host_source_read: wasmFunction(['i32', 'f64', 'i32', 'i32']),
            evb_host_source_len: wasmFunction(['i32'], ['f64']),
        }),
    }),
    'wasm/evb-pdf-search.wasm': createStandardWasmToolAbi('evb_pdf_search', 'run'),
    'wasm/evb-pdf-tile.wasm': createStandardWasmToolAbi('evb_pdf_tile', 'run'),
};

/** @type {IRequiredWebWasmAsset[]} */
export const REQUIRED_WEB_WASM_ASSETS = [
    ...Object.entries(firstPartyAbis).map(([relativePath, abi]) => ({ relativePath, abi, requiredExports: Object.keys(abi.exports) })),
];

// The rustc wrapper passes these flags where Cargo cannot see them, so Cargo
// would reuse a crate compiled under one artifact's flags for another artifact
// of the same target; every artifact of a target takes that target's flags.
// getrandom, which only pdf-page-ops depends on, reads its backend from a cfg.
export const WASM_TARGET_RUSTFLAGS = ['--cfg', 'getrandom_backend="custom"', '-C', 'target-feature=+simd128'];

/** @type {Omit<IWasmArtifact, 'abi' | 'requiredExports'>[]} */
const artifactBuilds = [
    {
        builtFileName: 'evb_djvu.wasm',
        cargoFeatures: ['viewer-wasm'],
        crateName: 'evb-djvu',
        id: 'djvu',
        label: 'DjVu decoder WASM',
        manifestPath: 'native/evb-djvu/Cargo.toml',
        packageName: 'evb-djvu',
        publicRelativePath: 'public/wasm/evb-djvu.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_engine.wasm',
        crateName: 'evb-engine',
        id: 'evb-engine',
        label: 'Document engine WASM',
        manifestPath: 'native/evb-engine/Cargo.toml',
        packageName: 'evb-engine',
        publicRelativePath: 'public/wasm/evb-engine.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_engine.wasm',
        // Cargo locks a target directory across triples, so the threaded
        // build gets its own and compiles alongside the browser builds.
        cargoTargetDir: 'native/target/wasm-threads',
        crateName: 'evb-engine',
        id: 'evb-engine-threads',
        label: 'Threaded document engine WASM',
        // V8 checks bulk memory instructions against each thread's cached
        // memory size, which can lag another thread's growth.
        lowerBulkMemory: true,
        manifestPath: 'native/evb-engine/Cargo.toml',
        packageName: 'evb-engine',
        publicRelativePath: 'public/wasm/evb-engine-threads.wasm',
        rustTarget: WASM_THREADS_TARGET,
        // The shared memory starts at a fixed 256 pages (16 MiB), so a host can create it
        // without reading the module, and may grow to the 4 GiB wasm32 limit
        // (the linker otherwise caps it at its initial size). The reactor
        // startup object, which rustc leaves out of a cdylib, sets up libc and
        // exports _initialize; the linker finds it by name in the toolchain.
        rustflags: [
            '-C',
            'target-feature=+simd128',
            '-C',
            `link-arg=--initial-memory=${threadedMemory.initial * 65536}`,
            '-C',
            'link-arg=--max-memory=4294967296',
            '-C',
            'link-arg=-l:crt1-reactor.o',
        ],
    },
    {
        builtFileName: 'evb_pdf_search.wasm',
        crateName: 'pdf-search',
        id: 'pdf-search',
        label: 'PDF search WASM',
        manifestPath: 'native/pdf-search/Cargo.toml',
        packageName: 'evb-pdf-search',
        publicRelativePath: 'public/wasm/evb-pdf-search.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
];

/** @type {IWasmArtifact[]} */
export const WASM_ARTIFACTS = artifactBuilds.map((artifact) => {
    const abi = firstPartyAbis[artifact.publicRelativePath.slice('public/'.length)];
    if (!abi) {
        throw new Error(`Missing ABI for WASM artifact: ${artifact.publicRelativePath}`);
    }
    return { ...artifact, abi, requiredExports: Object.keys(abi.exports) };
});

const EVB_PDF_RS_RELEASE_URL = 'https://github.com/evb0110/evb-pdf-rs/releases/download/v0.1.5';

/**
 * The viewer reads and draws with the pinned upstream build.
 * @type {IPrebuiltWasmFile[]}
 */
export const PREBUILT_WASM_FILES = [
    // Upstream evb0110/evb-pdf-rs v0.1.5 (c16c253596251b1d65ea27da9a38a6744c0cbcde).
    {
        bytes: 4280723,
        label: 'PDF reader WASM',
        publicRelativePath: 'public/wasm/evb-pdf-reader.wasm',
        sha256: '0cb9a2c7d8ee6354b0438ce7dfde5da268ea578f8734ec283c1d780700d8fad6',
        url: `${EVB_PDF_RS_RELEASE_URL}/evb-pdf-reader.wasm`,
    },
    {
        bytes: 5034362,
        label: 'PDF tile renderer WASM',
        publicRelativePath: 'public/wasm/evb-pdf-tile.wasm',
        sha256: 'e7b8966b8bf784af0edd717db38bb3ca2594a172015be051188649c901a7d145',
        url: `${EVB_PDF_RS_RELEASE_URL}/evb-pdf-tile.wasm`,
    },
];

/** @param {IPrebuiltWasmFile} file @returns {string[]} Every public/ path that holds the file's pinned bytes. */
export function getPrebuiltWasmPublicPaths(file) {
    return [file.publicRelativePath];
}

/** Every browser WASM file under public/, built or fetched. */
export const BROWSER_WASM_PUBLIC_PATHS = [
    ...WASM_ARTIFACTS.map((artifact) => artifact.publicRelativePath),
    ...PREBUILT_WASM_FILES.flatMap(getPrebuiltWasmPublicPaths),
];

/** @param {string} crateName @returns {IWasmArtifact[]} */
export function getWasmArtifactsByCrateName(crateName) {
    const artifacts = WASM_ARTIFACTS.filter((entry) => entry.crateName === crateName);
    if (artifacts.length === 0) {
        throw new Error(`Unknown WASM artifact crate: ${crateName}`);
    }
    return artifacts;
}

/** Canonical staged inputs grouped by the browser engine that loads them together. */
export const BROWSER_WASM_ENGINES = [
    ...WASM_ARTIFACTS.map(({ id, publicRelativePath }) => ({
        id,
        members: [publicRelativePath],
        hosted: true,
        mv3: true,
        mirror: id !== 'evb-engine-threads',
        android: id !== 'evb-engine-threads',
    })),
    ...['pdf-reader', 'pdf-tile'].map((id) => ({
        id,
        members: PREBUILT_WASM_FILES.filter(
            ({ publicRelativePath }) => publicRelativePath.slice('public/wasm/'.length).split('.')[0] === `evb-${id}`,
        ).map(({ publicRelativePath }) => publicRelativePath),
        hosted: true,
        mv3: true,
        mirror: true,
        android: true,
    })),
];

/** Only interactive readers run in the desktop renderer. */
export const DESKTOP_VIEWER_WASM = ['evb-pdf-reader.wasm', 'evb-pdf-tile.wasm', 'evb-pdf-search.wasm', 'evb-djvu.wasm'];
