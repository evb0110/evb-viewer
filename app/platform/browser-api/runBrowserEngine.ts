import { engineError, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import type { Job } from '@contracts/engine.generated';
import type { IEngineWorkerRequest, TEngineWorkerReply } from './engine.worker';

async function runWorker(job: Job, inputs: readonly Blob[], options: IEngineOptions) {
    options.signal?.throwIfAborted();
    const worker = new Worker(new URL('./engine.worker.ts', import.meta.url), { type: 'module', name: 'Document engine' });
    const ports: MessagePort[] = [];
    const { promise, resolve, reject } = Promise.withResolvers<IEngineResult<Job['kind'], Blob>>();
    const abort = () => reject(options.signal?.reason);
    options.signal?.addEventListener('abort', abort, { once: true });
    try {
        worker.onerror = (event) => reject(new Error(event.message || 'The document engine stopped'));
        worker.onmessageerror = () => reject(new Error('Could not read the document engine response'));
        worker.onmessage = ({ data }: MessageEvent<TEngineWorkerReply>) => {
            if (data.type === 'thread') {
                ports.push(data.port);
                data.port.onmessage = (fault: MessageEvent<string>) => reject(new Error(fault.data));
            } else if (data.type === 'error') {
                reject(engineError(data));
            } else if (data.type === 'progress') {
                options.onProgress?.(data.completed, data.total);
            } else {
                resolve({ output: data.output, report: data.result.report });
            }
        };
        worker.postMessage({ job, inputs, scratch: options.scratch ?? '' } satisfies IEngineWorkerRequest);
        return await promise;
    } finally {
        options.signal?.removeEventListener('abort', abort);
        for (const port of ports) {
            port.close();
        }
        worker.terminate();
    }
}

// WebAssembly address space belongs to one document operation at a time.
let idle = Promise.resolve();
export function runBrowserEngine<K extends Job['kind']>(
    job: Extract<Job, { kind: K }>,
    inputs: readonly Blob[],
    options?: IEngineOptions,
): Promise<IEngineResult<K, Blob>>;
export function runBrowserEngine(job: Job, inputs: readonly Blob[], options: IEngineOptions = {}) {
    const result = idle.then(() => runWorker(job, inputs, options));
    idle = result.then(
        () => undefined,
        () => undefined,
    );
    return result;
}
