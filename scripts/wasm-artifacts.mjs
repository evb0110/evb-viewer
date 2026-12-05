/** The browser target every browser WASM tool is built for. */
const WASM_TARGET = 'wasm32-unknown-unknown';
/** The target of WASM engines that run on threads over a shared memory (browser and desktop Rayon host B). */
const WASM_THREADS_TARGET = 'wasm32-wasip1-threads';

/**
 * A deployed WASM file and the exports it must have. `imports`, where given, is the exact set of
 * `module.name` imports it may take, so a build that gains WASI or any other host import is refused.
 * @typedef {{relativePath: string, requiredExports: string[], imports?: string[]}} IRequiredWebWasmAsset
 */
/**
 * One WASM file built by cargo. `id` keys its recorded build identity; a crate
 * can have several artifacts, one per Rust target or feature set.
 * `cargoTargetDir` isolates a feature-gated build's Cargo cache from default
 * artifacts of the same crate. `desktopRelativePath` is a second copy of the
 * same build that Electron packages outside nuxt-output (resources/wasm).
 * `lowerBulkMemory` replaces `memory.copy` and `memory.fill` after the link
 * (see scripts/lib/lower-wasm-bulk-memory.mjs).
 * @typedef {{builtFileName: string, cargoFeatures?: string[], cargoTargetDir?: string, crateName: string, desktopRelativePath?: string, id: string, label: string, lowerBulkMemory?: boolean, manifestPath: string, packageName: string, publicRelativePath: string, requiredExports: string[], rustTarget: string, rustflags: string[]}} IWasmArtifact
 */
/**
 * A prebuilt file and its pin. `revisionedPublicRelativePath` is an immutable
 * copy, named by the engine revision, that the browser loads instead.
 * @typedef {{bytes: number, label: string, publicRelativePath: string, revisionedPublicRelativePath?: string, sha256: string, url: string}} IPrebuiltWasmFile
 */

/**
 * The browser OCR engine build (BROWSER_OCR_ENGINE_REVISION in
 * packages/contracts/browserOcrEngine.ts). Each revision's browser files have
 * their own names, so a tab opened before a deploy keeps loading the pair it
 * started with instead of a new module beside an old binary, or the reverse.
 */
export const TESSERACT_ENGINE_REVISION = '5.5.3-r3';

/** @type {IRequiredWebWasmAsset[]} */
export const REQUIRED_WEB_WASM_ASSETS = [
    // The in-memory combine, which needs no host: the fallback where the file-backed one cannot run.
    {
        relativePath: 'wasm/evb-pdf-image-combine.wasm',
        requiredExports: [
            'memory',
            'evb_wasm_request_allocation_abi_version',
            'evb_pdf_image_combine_alloc',
            'evb_pdf_image_combine_free',
            'evb_pdf_image_combine_build_pdf',
            'evb_pdf_image_combine_output_ptr',
            'evb_pdf_image_combine_output_len',
            'evb_pdf_image_combine_error_ptr',
            'evb_pdf_image_combine_error_len',
        ],
        imports: [],
    },
    // The file-backed combine desktop and the browser run: inputs read by range and the PDF written to a file
    // through its `evb_host` imports (packages/contracts/pdfImageCombineHostAbi.ts), and nothing else.
    {
        relativePath: 'wasm/evb-pdf-image-combine-host.wasm',
        requiredExports: [
            'memory',
            'evb_wasm_request_allocation_abi_version',
            'evb_pdf_image_combine_host_abi_version',
            'evb_pdf_image_combine_alloc',
            'evb_pdf_image_combine_free',
            'evb_pdf_image_combine_build_pdf_host',
            'evb_pdf_image_combine_output_ptr',
            'evb_pdf_image_combine_output_len',
            'evb_pdf_image_combine_error_ptr',
            'evb_pdf_image_combine_error_len',
        ],
        imports: [
            'evb_host.evb_host_input_close',
            'evb_host.evb_host_input_len',
            'evb_host.evb_host_input_open',
            'evb_host.evb_host_input_read',
            'evb_host.evb_host_last_error',
            'evb_host.evb_host_progress',
            'evb_host.evb_host_sink_write',
            'evb_host.evb_host_sink_zero_fill',
        ],
    },
    {
        relativePath: 'wasm/evb-pdf-page-ops.wasm',
        requiredExports: [
            'memory',
            'evb_wasm_request_allocation_abi_version',
            'evb_pdf_page_ops_alloc',
            'evb_pdf_page_ops_free',
            'evb_pdf_page_ops_run',
            'evb_pdf_page_ops_output_ptr',
            'evb_pdf_page_ops_output_len',
            'evb_pdf_page_ops_error_ptr',
            'evb_pdf_page_ops_error_len',
            'evb_pdf_page_ops_append_admission',
        ],
    },
    {
        relativePath: 'wasm/evb-pdf-search.wasm',
        requiredExports: [
            'memory',
            'evb_wasm_request_allocation_abi_version',
            'evb_pdf_search_alloc',
            'evb_pdf_search_free',
            'evb_pdf_search_run',
            'evb_pdf_search_output_ptr',
            'evb_pdf_search_output_len',
            'evb_pdf_search_error_ptr',
            'evb_pdf_search_error_len',
        ],
    },
    {
        relativePath: 'wasm/evb-raster-io.wasm',
        requiredExports: [
            'memory',
            'evb_wasm_request_allocation_abi_version',
            'evb_raster_io_alloc',
            'evb_raster_io_free',
            'evb_raster_io_run',
            'evb_raster_io_output_ptr',
            'evb_raster_io_output_len',
            'evb_raster_io_error_ptr',
            'evb_raster_io_error_len',
        ],
    },
    {
        relativePath: 'wasm/evb-scan-cleanup.wasm',
        requiredExports: [
            'memory',
            'evb_wasm_request_allocation_abi_version',
            'evb_scan_cleanup_alloc',
            'evb_scan_cleanup_free',
            'evb_scan_cleanup_run',
            'evb_scan_cleanup_output_ptr',
            'evb_scan_cleanup_output_len',
            'evb_scan_cleanup_error_ptr',
            'evb_scan_cleanup_error_len',
        ],
    },
    // The same engine on a Rayon pool of host threads. A WASI reactor: the host
    // calls _initialize once on the main instance and starts each thread
    // instance at wasi_thread_start.
    {
        relativePath: 'wasm/evb-scan-cleanup-threads.wasm',
        requiredExports: [
            'memory',
            '_initialize',
            'wasi_thread_start',
            'evb_wasm_request_allocation_abi_version',
            'evb_scan_cleanup_alloc',
            'evb_scan_cleanup_free',
            'evb_scan_cleanup_run',
            'evb_scan_cleanup_output_ptr',
            'evb_scan_cleanup_output_len',
            'evb_scan_cleanup_error_ptr',
            'evb_scan_cleanup_error_len',
            'evb_scan_cleanup_start_threads',
            'evb_scan_cleanup_thread_fault_ptr',
        ],
    },
    // Emscripten minifies the engine's export names; its pinned digest is the identity.
    {
        relativePath: 'wasm/evb-tesseract.wasm',
        requiredExports: [],
    },
    {
        relativePath: `wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`,
        requiredExports: [],
    },
    {
        relativePath: 'wasm/evb-qpdf.wasm',
        requiredExports: [],
    },
    {
        relativePath: 'wasm/evb-djvulibre.wasm',
        requiredExports: [],
    },
];

const requiredExportsByRelativePath = new Map(REQUIRED_WEB_WASM_ASSETS.map((asset) => [asset.relativePath, asset.requiredExports]));

/** @param {string} relativePath @returns {string[]} */
function getRequiredExports(relativePath) {
    const requiredExports = requiredExportsByRelativePath.get(relativePath);
    if (!requiredExports) {
        throw new Error(`Missing required exports for WASM asset: ${relativePath}`);
    }
    return requiredExports;
}

// The rustc wrapper passes these flags where Cargo cannot see them, so Cargo
// would reuse a crate compiled under one artifact's flags for another artifact
// of the same target; every artifact of a target takes that target's flags.
// getrandom, which only pdf-page-ops depends on, reads its backend from a cfg.
const WASM_TARGET_RUSTFLAGS = ['--cfg', 'getrandom_backend="custom"', '-C', 'target-feature=+simd128'];

/** @type {IWasmArtifact[]} */
export const WASM_ARTIFACTS = [
    {
        builtFileName: 'evb_pdf_image_combine.wasm',
        crateName: 'pdf-image-combine',
        id: 'pdf-image-combine',
        label: 'PDF image combine WASM',
        manifestPath: 'native/pdf-image-combine/Cargo.toml',
        packageName: 'evb-pdf-image-combine',
        publicRelativePath: 'public/wasm/evb-pdf-image-combine.wasm',
        requiredExports: getRequiredExports('wasm/evb-pdf-image-combine.wasm'),
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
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
        requiredExports: getRequiredExports('wasm/evb-pdf-image-combine-host.wasm'),
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_pdf_page_ops.wasm',
        crateName: 'pdf-page-ops',
        id: 'pdf-page-ops',
        label: 'PDF page ops WASM',
        manifestPath: 'native/pdf-page-ops/Cargo.toml',
        packageName: 'evb-pdf-page-ops',
        publicRelativePath: 'public/wasm/evb-pdf-page-ops.wasm',
        requiredExports: getRequiredExports('wasm/evb-pdf-page-ops.wasm'),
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
        requiredExports: getRequiredExports('wasm/evb-pdf-search.wasm'),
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
        requiredExports: getRequiredExports('wasm/evb-raster-io.wasm'),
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
        requiredExports: getRequiredExports('wasm/evb-scan-cleanup.wasm'),
        rustTarget: WASM_TARGET,
        rustflags: WASM_TARGET_RUSTFLAGS,
    },
    {
        builtFileName: 'evb_scan_cleanup.wasm',
        crateName: 'scan-cleanup',
        id: 'scan-cleanup-threads',
        label: 'Threaded scan cleanup WASM',
        // V8 checks bulk memory instructions against each thread's cached
        // memory size, which can lag another thread's growth.
        lowerBulkMemory: true,
        manifestPath: 'native/scan-cleanup/Cargo.toml',
        packageName: 'evb-scan-cleanup',
        publicRelativePath: 'public/wasm/evb-scan-cleanup-threads.wasm',
        requiredExports: getRequiredExports('wasm/evb-scan-cleanup-threads.wasm'),
        rustTarget: WASM_THREADS_TARGET,
        // The shared memory starts at a fixed 32 pages, so a host can create it
        // without reading the module, and may grow to the 4 GiB wasm32 limit
        // (the linker otherwise caps it at its initial size). The reactor
        // startup object, which rustc leaves out of a cdylib, sets up libc and
        // exports _initialize; the linker finds it by name in the toolchain.
        rustflags: [
            '-C',
            'target-feature=+simd128',
            '-C',
            'link-arg=--initial-memory=2097152',
            '-C',
            'link-arg=--max-memory=4294967296',
            '-C',
            'link-arg=-l:crt1-reactor.o',
        ],
    },
];

const PREBUILT_WASM_BASE_URL = 'https://github.com/evb0110/evb-viewer/releases/download/runtime-binaries-v2';

/**
 * Browser files built by a pinned toolchain outside cargo, fetched by digest.
 * The browser OCR engine is scripts/build-tesseract-wasm.sh output; rebuilding
 * it with the same toolchain reproduces these bytes.
 * @type {IPrebuiltWasmFile[]}
 */
export const PREBUILT_WASM_FILES = [
    {
        bytes: 2537313,
        label: 'Tesseract OCR engine WASM',
        publicRelativePath: 'public/wasm/evb-tesseract.wasm',
        revisionedPublicRelativePath: `public/wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`,
        sha256: 'a4661ea18cf70b110a915b8e002937a83cea1e33051d192c7c35e5e6de9dc6b9',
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
