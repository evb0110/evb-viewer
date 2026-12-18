import { isInstalledAndroidApp } from '@app/platform/androidShell';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { handlePrecompiledWasmModuleMessage, postPrecompiledWasmModules } from '@app/platform/browser/loadWasmWithDeadline';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { engineError, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import type { Job } from '@contracts/engine.generated';
import type { IEngineWorkerRequest, TEngineWorkerReply } from './engine.worker';
import { stopPrefetchingBrowserPdfOpenEngines } from './warmBrowserPdfOpenEngines';

interface IBrowserOptions extends IEngineOptions {
    /** A new private stage in the browser document store. */
    outputPath?: string | undefined;
}

async function runWorker(job: Job, inputs: readonly Blob[], options: IBrowserOptions) {
    options.signal?.throwIfAborted();
    stopPrefetchingBrowserPdfOpenEngines();
    const worker = new Worker(new URL('./engine.worker.ts', import.meta.url), { type: 'module', name: 'Document engine' });
    const ports: MessagePort[] = [];
    const { promise, resolve, reject } = Promise.withResolvers<IEngineResult<Job['kind'], Blob>>();
    const abort = () => reject(options.signal?.reason);
    options.signal?.addEventListener('abort', abort, { once: true });
    try {
        worker.onerror = (event) => reject(new Error(event.message || 'The document engine stopped'));
        worker.onmessageerror = () => reject(new Error('Could not read the document engine response'));
        worker.onmessage = ({ data }: MessageEvent<TEngineWorkerReply>) => {
            if (handlePrecompiledWasmModuleMessage(data)) {
                return;
            }
            if (data.type === 'thread') {
                ports.push(data.port);
                data.port.onmessage = (fault: MessageEvent<string>) => reject(new Error(fault.data));
            } else if (data.type === 'error') {
                reject(data.code === 'storage-full' ? new DOMException(data.message, 'QuotaExceededError') : engineError(data));
            } else if (data.type === 'progress') {
                options.onProgress?.(data.completed, data.total);
            } else {
                resolve({ output: data.output, report: data.result.report });
            }
        };
        postPrecompiledWasmModules(worker, [browserWasmPath('evb-engine.wasm'), browserWasmPath('evb-engine-threads.wasm')]);
        worker.postMessage({ job, inputs, outputPath: options.outputPath, scratch: options.scratch ?? '' } satisfies IEngineWorkerRequest);
        return await promise;
    } finally {
        options.signal?.removeEventListener('abort', abort);
        for (const port of ports) {
            port.close();
        }
        worker.terminate();
    }
}

// The Android service owns jobs that can outlive the Activity. Interactive PDF
// work still uses the local worker and does not block on background processing.
const androidJobs: readonly string[] = ['images-to-pdf', 'optimize', 'scan-detect', 'scan-convert', 'djvu-to-pdf', 'ocr'];

async function runService(job: Exclude<Job, { kind: 'fingerprint' }>, inputs: readonly Blob[], options: IBrowserOptions) {
    const { runAndroidEngine } = await import('@app/platform/android/androidEngine');
    const result = await runAndroidEngine(job, inputs, options);
    if (!options.outputPath || !result.output) {
        return result;
    }
    const file = await opfsFileHandle(options.outputPath, true);
    await result.output.stream().pipeTo(await file.createWritable(), options.signal ? { signal: options.signal } : {});
    return { report: result.report, output: null };
}

// WebAssembly address space belongs to one document operation at a time.
let idle = Promise.resolve();
export function runBrowserEngine<K extends Job['kind']>(
    job: { kind: K } & Extract<Job, { kind: K }>,
    inputs: readonly Blob[],
    options?: IBrowserOptions,
): Promise<IEngineResult<K, Blob>>;
export async function runBrowserEngine(job: Job, inputs: readonly Blob[], options: IBrowserOptions = {}) {
    // A cancelled request must not wait behind a long job. Check again when its worker starts.
    options.signal?.throwIfAborted();
    if (
        isInstalledAndroidApp() &&
        'options' in job &&
        androidJobs.includes(job.kind) &&
        !(job.kind === 'ocr' && job.options.selectOnly) &&
        !(job.kind === 'scan-convert' && (job.options.preview !== undefined || job.options.calibrate === true))
    ) {
        return runService(job, inputs, options);
    }
    const result = idle.then(() => runWorker(job, inputs, options));
    idle = result.then(
        () => undefined,
        () => undefined,
    );
    return result;
}
