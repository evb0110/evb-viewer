/**
 * @typedef {'desktop-engine-host' | 'pdf-search' | 'pdf-text' | 'pdf-page-ops' | 'djvu-engine' | 'ocr-engine-host' | 'ocr-engine' | 'scan-cleanup-engine' | 'scan-cleanup-engine-threads-controller' | 'scan-cleanup-engine-thread' | 'pdf-image-combine-staged-host' | 'pdf-image-combine-prepare'} TWorkerBundleId
 */

/**
 * @typedef {{
 *   id: TWorkerBundleId,
 *   entryPoint: string,
 *   fileName: string,
 *   format: 'esm',
 *   unpacked: boolean,
 * }} IWorkerBundleEntry
 */

/** @type {readonly IWorkerBundleEntry[]} */
export const WORKER_BUNDLES = [
    {
        id: 'desktop-engine-host',
        entryPoint: 'electron/utils/desktopEngineHost.ts',
        fileName: 'desktop-engine-host.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'pdf-search',
        entryPoint: 'electron/features/search/pdfSearchWorker.ts',
        fileName: 'pdf-search-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'pdf-text',
        entryPoint: 'electron/features/search/pdfTextWorker.ts',
        fileName: 'pdf-text-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'pdf-page-ops',
        entryPoint: 'electron/native-tools/pdfPageOpsWorker.ts',
        fileName: 'pdf-page-ops-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'pdf-image-combine-staged-host',
        entryPoint: 'packages/node-runtime/pdfImageCombineStagedHostWorker.ts',
        fileName: 'pdf-image-combine-staged-host-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'pdf-image-combine-prepare',
        entryPoint: 'packages/node-runtime/pdfImageCombinePrepareWorker.ts',
        fileName: 'pdf-image-combine-prepare-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'djvu-engine',
        entryPoint: 'electron/features/djvu/main/djvuEngineWorker.ts',
        fileName: 'djvu-engine-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'ocr-engine-host',
        entryPoint: 'electron/features/ocr/main/ocrEngineHost.ts',
        fileName: 'ocr-engine-host.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'ocr-engine',
        entryPoint: 'electron/features/ocr/main/ocrEngineWorker.ts',
        fileName: 'ocr-engine-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'scan-cleanup-engine',
        entryPoint: 'electron/features/scan-cleanup/engine/scanCleanupEngineWorker.ts',
        fileName: 'scan-cleanup-engine-worker.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'scan-cleanup-engine-threads-controller',
        entryPoint: 'electron/features/scan-cleanup/engine/scanCleanupEngineThreadsController.ts',
        fileName: 'scan-cleanup-engine-threads-controller.js',
        format: 'esm',
        unpacked: true,
    },
    {
        id: 'scan-cleanup-engine-thread',
        entryPoint: 'electron/features/scan-cleanup/engine/scanCleanupEngineThreadWorker.ts',
        fileName: 'scan-cleanup-engine-thread-worker.js',
        format: 'esm',
        unpacked: true,
    },
];

/** @type {Readonly<Record<TWorkerBundleId, IWorkerBundleEntry>>} */
export const WORKER_BUNDLES_BY_ID = Object.freeze(Object.fromEntries(WORKER_BUNDLES.map((bundle) => [bundle.id, bundle])));
