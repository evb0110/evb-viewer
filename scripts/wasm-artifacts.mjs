/** The browser target every browser WASM tool is built for. */
export const WASM_TARGET = 'wasm32-unknown-unknown';
/** The target of WASM engines that run on threads over a shared memory (browser and desktop Rayon host B). */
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
 * the same crate, and lets it compile concurrently with them. `desktopRelativePath` is a second copy of the
 * same build that Electron packages outside nuxt-output (resources/wasm).
 * `lowerBulkMemory` replaces `memory.copy` and `memory.fill` after the link
 * (see scripts/lib/lower-wasm-bulk-memory.mjs).
 * @typedef {{abi: IWasmAbiSpec, builtFileName: string, cargoFeatures?: string[], cargoTargetDir?: string, crateName: string, desktopRelativePath?: string, id: string, label: string, lowerBulkMemory?: boolean, manifestPath: string, packageName: string, publicRelativePath: string, requiredExports: string[], rustTarget: string, rustflags: string[]}} IWasmArtifact
 */
/**
 * A prebuilt file and its pin. The revisioned OCR alias remains a staging
 * input so existing archive recipes keep their canonical file set.
 * @typedef {{bytes: number, label: string, publicRelativePath: string, revisionedPublicRelativePath?: string, sha256: string, url: string}} IPrebuiltWasmFile
 */

/**
 * The pinned OCR build (BROWSER_OCR_ENGINE_REVISION in the OCR contract).
 * The browser URLs are generated from the staged binary and glue bytes.
 */
export const TESSERACT_ENGINE_REVISION = '5.5.3-r5';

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

const threadedMemory = { hasMax: true, shared: true, memory64: false, initial: 96, max: 65536 };
const scanCleanupProgress = wasmFunction(['i32', 'i32', 'i32'], []);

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
    'wasm/evb-engine.wasm': createStandardWasmToolAbi('evb_engine', 'run', {
        exports: { __getrandom_v03_custom: wasmFunction(['i32', 'i32']) },
        imports: [...engineImports, ...functionImports('evb_host', { evb_host_random_fill: wasmFunction(['i32', 'i32']) })],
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
                fd_write: wasmFunction(['i32', 'i32', 'i32', 'i32']),
                fd_close: wasmFunction(['i32']),
                fd_fdstat_get: wasmFunction(['i32', 'i32']),
                fd_prestat_get: wasmFunction(['i32', 'i32']),
                fd_prestat_dir_name: wasmFunction(['i32', 'i32', 'i32']),
                fd_seek: wasmFunction(['i32', 'i64', 'i32', 'i32']),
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
    'wasm/evb-pdf-image-combine-host.wasm': createStandardWasmToolAbi('evb_pdf_image_combine', 'build_pdf', {
        exports: {
            evb_pdf_image_combine_host_abi_version: wasmFunction([]),
            evb_pdf_image_combine_build_pdf_host: wasmFunction(['i32', 'i32']),
        },
        imports: functionImports('evb_host', {
            evb_host_input_close: wasmFunction(['i32']),
            evb_host_input_len: wasmFunction(['i32'], ['f64']),
            evb_host_input_open: wasmFunction(['i32']),
            evb_host_input_read: wasmFunction(['i32', 'f64', 'i32', 'i32']),
            evb_host_last_error: wasmFunction(['i32', 'i32']),
            evb_host_progress: wasmFunction(['i32', 'i32']),
            evb_host_sink_write: wasmFunction(['f64', 'i32', 'i32']),
            evb_host_sink_zero_fill: wasmFunction(['f64', 'f64']),
        }),
    }),
    'wasm/evb-pdf-page-ops.wasm': createStandardWasmToolAbi('evb_pdf_page_ops', 'run', {
        exports: {
            evb_pdf_page_ops_append_admission: wasmFunction(['i32', 'i32']),
            __getrandom_v03_custom: wasmFunction(['i32', 'i32']),
        },
        imports: functionImports('evb_host', {
            evb_host_source_read: wasmFunction(['i32', 'f64', 'i32', 'i32']),
            evb_host_sink_write: wasmFunction(['f64', 'i32', 'i32']),
            evb_host_sink_read: wasmFunction(['f64', 'i32', 'i32']),
            evb_host_source_copy: wasmFunction(['i32', 'f64', 'f64', 'f64']),
            evb_host_random_fill: wasmFunction(['i32', 'i32']),
            evb_host_source_len: wasmFunction(['i32'], ['f64']),
        }),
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
    'wasm/evb-raster-io.wasm': createStandardWasmToolAbi('evb_raster_io', 'run'),
    'wasm/evb-scan-cleanup.wasm': createStandardWasmToolAbi('evb_scan_cleanup', 'run', {
        imports: functionImports('env', {
            evb_now_ms: wasmFunction([], ['f64']),
            evb_progress: scanCleanupProgress,
        }),
    }),
    'wasm/evb-scan-cleanup-threads.wasm': createStandardWasmToolAbi('evb_scan_cleanup', 'run', {
        exports: {
            _initialize: wasmFunction([], []),
            wasi_thread_start: wasmFunction(['i32', 'i32'], []),
            evb_scan_cleanup_start_threads: wasmFunction(['i32']),
            evb_scan_cleanup_thread_fault_ptr: wasmFunction([]),
        },
        imports: [
            { module: 'env', name: 'memory', kind: 'memory', limits: threadedMemory },
            ...functionImports('env', { evb_progress: scanCleanupProgress }),
            ...functionImports('wasi_snapshot_preview1', {
                clock_time_get: wasmFunction(['i32', 'i64', 'i32']),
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
};

/** @type {IRequiredWebWasmAsset[]} */
export const REQUIRED_WEB_WASM_ASSETS = [
    ...Object.entries(firstPartyAbis).map(([relativePath, abi]) => ({ relativePath, abi, requiredExports: Object.keys(abi.exports) })),
    // Emscripten minifies these engines' export names; their pinned digests identify them.
    { relativePath: 'wasm/evb-tesseract.wasm', requiredExports: [] },
    { relativePath: `wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`, requiredExports: [] },
    { relativePath: 'wasm/evb-qpdf.wasm', requiredExports: [] },
    { relativePath: 'wasm/evb-djvulibre.wasm', requiredExports: [] },
];

// The rustc wrapper passes these flags where Cargo cannot see them, so Cargo
// would reuse a crate compiled under one artifact's flags for another artifact
// of the same target; every artifact of a target takes that target's flags.
// getrandom, which only pdf-page-ops depends on, reads its backend from a cfg.
export const WASM_TARGET_RUSTFLAGS = ['--cfg', 'getrandom_backend="custom"', '-C', 'target-feature=+simd128'];

/** @type {Omit<IWasmArtifact, 'abi' | 'requiredExports'>[]} */
const artifactBuilds = [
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
        // The shared memory starts at a fixed 96 pages (6 MiB), so a host can create it
        // without reading the module, and may grow to the 4 GiB wasm32 limit
        // (the linker otherwise caps it at its initial size). The reactor
        // startup object, which rustc leaves out of a cdylib, sets up libc and
        // exports _initialize; the linker finds it by name in the toolchain.
        rustflags: [
            '-C',
            'target-feature=+simd128',
            '-C',
            'link-arg=--initial-memory=6291456',
            '-C',
            'link-arg=--max-memory=4294967296',
            '-C',
            'link-arg=-l:crt1-reactor.o',
        ],
    },
    {
        builtFileName: 'evb_pdf_image_combine.wasm',
        cargoFeatures: ['wasm-host-io'],
        cargoTargetDir: 'native/target/wasm-host',
        crateName: 'pdf-image-combine',
        desktopRelativePath: 'resources/wasm/evb-pdf-image-combine-host.wasm',
        id: 'pdf-image-combine-host',
        label: 'PDF image combine host-I/O WASM',
        manifestPath: 'native/pdf-image-combine/Cargo.toml',
        packageName: 'evb-pdf-image-combine',
        publicRelativePath: 'public/wasm/evb-pdf-image-combine-host.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_pdf_page_ops.wasm',
        cargoFeatures: ['standalone-wasm'],
        crateName: 'pdf-page-ops',
        id: 'pdf-page-ops',
        label: 'PDF page ops WASM',
        manifestPath: 'native/pdf-page-ops/Cargo.toml',
        packageName: 'evb-pdf-page-ops',
        publicRelativePath: 'public/wasm/evb-pdf-page-ops.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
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
    {
        builtFileName: 'evb_raster_io.wasm',
        cargoFeatures: ['wasm'],
        crateName: 'evb-raster-io',
        id: 'evb-raster-io',
        label: 'Raster I/O WASM',
        manifestPath: 'native/evb-raster-io/Cargo.toml',
        packageName: 'evb-raster-io',
        publicRelativePath: 'public/wasm/evb-raster-io.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_scan_cleanup.wasm',
        crateName: 'scan-cleanup',
        id: 'scan-cleanup',
        label: 'Scan cleanup WASM',
        manifestPath: 'native/scan-cleanup/Cargo.toml',
        packageName: 'evb-scan-cleanup',
        publicRelativePath: 'public/wasm/evb-scan-cleanup.wasm',
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_scan_cleanup.wasm',
        // Cargo locks a target directory across triples, so the threaded
        // build gets its own and compiles alongside the browser builds.
        cargoTargetDir: 'native/target/wasm-threads',
        crateName: 'scan-cleanup',
        id: 'scan-cleanup-threads',
        label: 'Threaded scan cleanup WASM',
        // V8 checks bulk memory instructions against each thread's cached
        // memory size, which can lag another thread's growth.
        lowerBulkMemory: true,
        manifestPath: 'native/scan-cleanup/Cargo.toml',
        packageName: 'evb-scan-cleanup',
        publicRelativePath: 'public/wasm/evb-scan-cleanup-threads.wasm',
        rustTarget: WASM_THREADS_TARGET,
        // The shared memory starts at a fixed 96 pages (6 MiB), so a host can create it
        // without reading the module, and may grow to the 4 GiB wasm32 limit
        // (the linker otherwise caps it at its initial size). The reactor
        // startup object, which rustc leaves out of a cdylib, sets up libc and
        // exports _initialize; the linker finds it by name in the toolchain.
        rustflags: [
            '-C',
            'target-feature=+simd128',
            '-C',
            'link-arg=--initial-memory=6291456',
            '-C',
            'link-arg=--max-memory=4294967296',
            '-C',
            'link-arg=-l:crt1-reactor.o',
        ],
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

const PREBUILT_WASM_BASE_URL = 'https://github.com/evb0110/evb-viewer/releases/download/runtime-binaries-v2';
const EVB_PDF_RS_RELEASE_URL = 'https://github.com/evb0110/evb-pdf-rs/releases/download/v0.1.3';

/**
 * Browser files built by a pinned toolchain outside cargo, fetched by digest.
 * The browser OCR engine is scripts/build-tesseract-wasm.sh output; rebuilding
 * it with the same toolchain reproduces these bytes.
 * @type {IPrebuiltWasmFile[]}
 */
export const PREBUILT_WASM_FILES = [
    // Upstream evb0110/evb-pdf-rs v0.1.3 (61e4c72312df3b658bb684c1bd3842b1edc64998).
    {
        bytes: 4280381,
        label: 'PDF reader WASM',
        publicRelativePath: 'public/wasm/evb-pdf-reader.wasm',
        sha256: '56d23fb4d869a9c5a823cf1e2b6be5a37ce9656ba516b6b99c0b1fd5ae158796',
        url: `${EVB_PDF_RS_RELEASE_URL}/evb-pdf-reader.wasm`,
    },
    {
        bytes: 5034329,
        label: 'PDF tile renderer WASM',
        publicRelativePath: 'public/wasm/evb-pdf-tile.wasm',
        sha256: '853e0864972c87c631d095576bf333d243c946dbc60fda00f0673da7a05e7fb9',
        url: `${EVB_PDF_RS_RELEASE_URL}/evb-pdf-tile.wasm`,
    },
    {
        bytes: 2635889,
        label: 'Tesseract OCR engine WASM',
        publicRelativePath: 'public/wasm/evb-tesseract.wasm',
        revisionedPublicRelativePath: `public/wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`,
        sha256: '1b094d303d3d2b65916fe0cda913f5be79ecf2391b3c8cc9dde1d1c7583b485a',
        url: `${PREBUILT_WASM_BASE_URL}/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`,
    },
    {
        bytes: 71172,
        label: 'Tesseract OCR engine module',
        publicRelativePath: 'public/wasm/evb-tesseract.mjs',
        revisionedPublicRelativePath: `public/wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.mjs`,
        sha256: 'f2212ad432f1e733bb776e87717f0876b4e1e7ea8500d5f0996510d65b28be75',
        url: `${PREBUILT_WASM_BASE_URL}/evb-tesseract-${TESSERACT_ENGINE_REVISION}.mjs`,
    },
    {
        bytes: 2664023,
        label: 'Threaded Tesseract OCR engine WASM',
        publicRelativePath: 'public/wasm/evb-tesseract-threads.wasm',
        sha256: '99de68060b91dafdf5bdea5db76978559297894190155a7eea775fe1f0c15e06',
        url: `${PREBUILT_WASM_BASE_URL}/evb-tesseract-threads-${TESSERACT_ENGINE_REVISION}.wasm`,
    },
    {
        bytes: 88588,
        label: 'Threaded Tesseract OCR engine module',
        publicRelativePath: 'public/wasm/evb-tesseract-threads.mjs',
        sha256: '54b1b88681e124874f11a900cac39e8e85bb76ac730e5e384af0ad7f87ca3e14',
        url: `${PREBUILT_WASM_BASE_URL}/evb-tesseract-threads-${TESSERACT_ENGINE_REVISION}.mjs`,
    },
    // scripts/build-qpdf-wasm.sh, the unified qpdf engine for desktop and browser.
    {
        bytes: 2587783,
        label: 'qpdf engine WASM',
        publicRelativePath: 'public/wasm/evb-qpdf.wasm',
        sha256: 'dded30522af651ab3c7cf62be7b49e242a5576c3d38f08bbe89b00eb45204286',
        url: `${PREBUILT_WASM_BASE_URL}/evb-qpdf-12.3.2-r1.wasm`,
    },
    {
        bytes: 82818,
        label: 'qpdf engine module',
        publicRelativePath: 'public/wasm/evb-qpdf.mjs',
        sha256: '588c8d50aba83da884a48dbcfb15cd74589403f2086f94ea3d8da5f1d2eb530d',
        url: `${PREBUILT_WASM_BASE_URL}/evb-qpdf-12.3.2-r1.mjs`,
    },
    // scripts/build-djvulibre-wasm.sh, the unified DjVuLibre engine for web and desktop.
    {
        bytes: 1001083,
        label: 'DjVuLibre engine WASM',
        publicRelativePath: 'public/wasm/evb-djvulibre.wasm',
        sha256: 'e54845bc75d2db6a79e4372da65b7f5c1cf443564ac13df14a0df029b857ccf0',
        url: `${PREBUILT_WASM_BASE_URL}/evb-djvulibre-3.5.30-r2.wasm`,
    },
    {
        bytes: 25790,
        label: 'DjVuLibre engine module',
        publicRelativePath: 'public/wasm/evb-djvulibre.mjs',
        sha256: 'f1bf1fb6cd34945492501de714fa954c91b6ad6a2f5a27ba29f1510d56583ff1',
        url: `${PREBUILT_WASM_BASE_URL}/evb-djvulibre-3.5.30-r2.mjs`,
    },
];

/** @param {IPrebuiltWasmFile} file @returns {string[]} Every public/ path that holds the file's pinned bytes. */
export function getPrebuiltWasmPublicPaths(file) {
    return file.revisionedPublicRelativePath ? [file.publicRelativePath, file.revisionedPublicRelativePath] : [file.publicRelativePath];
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
        mirror: id !== 'scan-cleanup-threads',
    })),
    ...['pdf-reader', 'pdf-tile', 'tesseract', 'qpdf', 'djvulibre'].map((id) => ({
        id,
        members: PREBUILT_WASM_FILES.filter(
            ({ publicRelativePath }) => publicRelativePath.slice('public/wasm/'.length).split('.')[0] === `evb-${id}`,
        ).map(({ publicRelativePath }) => publicRelativePath),
        hosted: true,
        mv3: true,
        mirror: true,
    })),
];
