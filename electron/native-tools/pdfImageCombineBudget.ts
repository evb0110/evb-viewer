import type { IJobResourceVector } from '@electron/resources/jobBroker';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import {
    PDF_IMAGE_COMBINE_HOST_MAX_PARALLEL_WORKERS,
    resolveHostWasmParallelWorkerCount,
} from '@node-runtime/pdfImageCombineHostWasmRunner';

export const PDF_IMAGE_COMBINE_BINARY = 'evb-pdf-image-combine';
export const PDF_IMAGE_COMBINE_THREADS_ENV = 'EVB_PDF_COMBINE_THREADS';

/** A combine worker thread may retain one prepared image of up to 512 MiB. */
export const PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES = 512 * 1024 * 1024;

/** Memory for the image combiner's first thread, within the broker's budget. */
export function resolvePdfImageCombineResidentBytes(capacity: Pick<IJobResourceVector, 'estimatedResidentBytes'>) {
    return Math.min(PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES, capacity.estimatedResidentBytes);
}

/** Thread count allowed by the lease's cores, prepared-image memory, and the host-Wasm 4-worker ceiling. */
export function resolvePdfImageCombineThreads(resources: Pick<IJobResourceVector, 'cpuTokens' | 'estimatedResidentBytes'>) {
    return Math.max(
        1,
        Math.min(
            PDF_IMAGE_COMBINE_HOST_MAX_PARALLEL_WORKERS,
            Math.floor(resources.cpuTokens),
            Math.floor(resources.estimatedResidentBytes / PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES),
        ),
    );
}

/**
 * Single shared worker-count planner reused for both broker lease sizing and
 * host-Wasm worker execution: combines page count, host CPU bound, broker CPU
 * and memory budgets, and the runner's 4-worker ceiling.
 */
export function planPdfImageCombineHostWorkerCount(input: {
    pageCount: number;
    cpuBudget: number;
    memoryBudgetBytes: number;
    logicalCpus?: number;
}): number {
    const normalizedPages = Math.max(1, Math.floor(input.pageCount));
    const cpuCap = Math.max(1, Math.floor(input.cpuBudget));
    const memoryCap = Math.max(1, Math.floor(input.memoryBudgetBytes / PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES));
    const budgetCap = Math.min(cpuCap, memoryCap);
    return resolveHostWasmParallelWorkerCount(normalizedPages, budgetCap, input.logicalCpus);
}

/**
 * Sizes a host-Wasm PDF combine broker lease and returns the exact matching
 * worker count so broker CPU/memory reservations always match execution.
 */
export function resolvePdfImageCombineLeaseResources(input: {
    capacity: IJobResourceVector;
    pageCount: number;
    logicalCpus?: number;
    reserveCpuTokens?: number;
    reserveResidentBytes?: number;
    liveMemoryHeadroomBytes?: number;
    ioWeight?: number;
}): { workerCount: number; resources: IJobResourceVector } {
    const reserveCpu = input.reserveCpuTokens ?? 0;
    const reserveBytes = input.reserveResidentBytes ?? 0;
    const cpuBudget = Math.max(1, Math.floor(input.capacity.cpuTokens) - reserveCpu);
    const staticMemoryBudgetBytes = Math.max(PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES, input.capacity.estimatedResidentBytes - reserveBytes);
    const memoryBudgetBytes =
        input.liveMemoryHeadroomBytes !== undefined && Number.isFinite(input.liveMemoryHeadroomBytes) && input.liveMemoryHeadroomBytes >= 0
            ? Math.min(
                  staticMemoryBudgetBytes,
                  Math.max(PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES, Math.floor(input.liveMemoryHeadroomBytes)),
              )
            : staticMemoryBudgetBytes;
    const workerCount = planPdfImageCombineHostWorkerCount({
        pageCount: input.pageCount,
        cpuBudget,
        memoryBudgetBytes,
        ...(input.logicalCpus === undefined ? {} : { logicalCpus: input.logicalCpus }),
    });
    return {
        workerCount,
        resources: {
            cpuTokens: Math.min(input.capacity.cpuTokens, workerCount),
            estimatedResidentBytes: Math.min(input.capacity.estimatedResidentBytes, workerCount * PDF_IMAGE_COMBINE_THREAD_RESIDENT_BYTES),
            nativeProcesses: Math.min(input.capacity.nativeProcesses, 1),
            ioWeight: Math.min(input.capacity.ioWeight, input.ioWeight ?? 1),
        },
    };
}

/**
 * Runs an already-admitted host-Wasm worker with an execution deadline that
 * starts only after broker admission. Links the caller's abort signal, cleans
 * up both timer and abort listener in `finally`, and strictly preserves K1
 * unproven-termination errors and caller cancellation semantics.
 */
export async function runWithAdmittedExecutionTimeout<T>(
    options: {
        timeoutMs: number;
        label: string;
        signal?: AbortSignal | undefined;
    },
    work: (executionSignal: AbortSignal) => Promise<T>,
): Promise<T> {
    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
    const timeoutController = new AbortController();
    let timedOut = false;
    const onCallerAbort = () => {
        timeoutController.abort(options.signal?.reason);
    };
    if (options.signal) {
        options.signal.addEventListener('abort', onCallerAbort, { once: true });
    }
    const timeoutHandle = setTimeout(() => {
        timedOut = true;
        timeoutController.abort(new Error(`${options.label} timed out after ${options.timeoutMs}ms`));
    }, options.timeoutMs);
    timeoutHandle.unref?.();
    try {
        return await work(timeoutController.signal);
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (options.signal?.aborted) {
            throw abortErrorFromSignal(options.signal);
        }
        if (timedOut) {
            // Do not attach an internal AbortError as `cause`, because `isAbortError`
            // walks `cause` chains and callers distinguish timeouts from user aborts.
            throw isAbortError(error)
                ? new Error(`${options.label} timed out after ${options.timeoutMs}ms`)
                : new Error(`${options.label} timed out after ${options.timeoutMs}ms`, { cause: error });
        }
        throw error;
    } finally {
        clearTimeout(timeoutHandle);
        options.signal?.removeEventListener('abort', onCallerAbort);
    }
}
