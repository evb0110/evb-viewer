import { existsSync } from 'node:fs';
import { stat, unlink } from 'node:fs/promises';
import type { TDjvuRenderMode } from '@djvu-core/djvuTypes';
import { runDjvuEngine } from '@electron/features/djvu/main/djvuEnginePool';
import type { TDjvuNetpbmFormat } from '@electron/features/djvu/main/djvuEngineProtocol';
import { mainJobBroker, type IJobBrokerRunContext, type TTerminationProofSink } from '@electron/resources/jobBroker';
import { abortErrorFromSignal } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

interface IDjvuConversionResult {
    success: boolean;
    outputPath: string;
    fileSize: number;
    error?: string;
    cause?: unknown;
}

export interface IDjvuImageRenderBaseOptions {
    format?: TDjvuNetpbmFormat;
    mode?: TDjvuRenderMode;
    subsample?: number;
    targetWidthPx?: number;
    targetHeightPx?: number;
    signal?: AbortSignal;
    onTerminationProof?: TTerminationProofSink;
    sourcePageSize?: {
        width: number;
        height: number;
    };
}

export type TDjvuImageRenderOptions = IDjvuImageRenderBaseOptions &
    (
        | {
              brokerRun: IJobBrokerRunContext;
              memoryAdmissionTimeoutMs?: number | null;
          }
        | {
              brokerRun?: undefined;
              memoryAdmissionTimeoutMs: number | null;
          }
    );

const DJVU_IMAGE_PROCESS_TIMEOUT_MS = 2 * 60 * 1000;
const DJVU_CONVERSION_CANCELED_MESSAGE = 'DjVu conversion canceled';
const activeJobAbortControllers = new Map<string, Set<AbortController>>();

function registerJobAbortController(jobId: string, controller: AbortController) {
    let set = activeJobAbortControllers.get(jobId);
    if (!set) {
        set = new Set();
        activeJobAbortControllers.set(jobId, set);
    }
    set.add(controller);
    return () => {
        set?.delete(controller);
        if (set && set.size === 0) {
            activeJobAbortControllers.delete(jobId);
        }
    };
}

function createJobSignal(jobId: string, externalSignal?: AbortSignal) {
    const controller = new AbortController();
    const unregister = registerJobAbortController(jobId, controller);
    if (externalSignal?.aborted) {
        controller.abort(externalSignal.reason ?? new DOMException(DJVU_CONVERSION_CANCELED_MESSAGE, 'AbortError'));
    }
    const onExternalAbort = () => {
        controller.abort(externalSignal?.reason ?? new DOMException(DJVU_CONVERSION_CANCELED_MESSAGE, 'AbortError'));
    };
    externalSignal?.addEventListener('abort', onExternalAbort, { once: true });
    return {
        signal: controller.signal,
        cleanup() {
            externalSignal?.removeEventListener('abort', onExternalAbort);
            unregister();
        },
    };
}

async function cleanupPartialOutput(outputPath: string) {
    try {
        if (existsSync(outputPath)) {
            await unlink(outputPath);
        }
    } catch {
        // Ignore cleanup failures for partial outputs.
    }
}

export async function withDjvuNativeResourceLease<T>(options: {
    jobId: string;
    kind: 'metadata' | 'structure';
    signal?: AbortSignal;
    memoryAdmissionTimeoutMs: number | null;
    task: (onTerminationProof: (proof: Promise<boolean>) => void) => Promise<T>;
}) {
    return mainJobBroker.run(
        {
            ownerId: options.jobId,
            kind: `djvu-${options.kind}`,
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 64 * 1024 * 1024,
                nativeProcesses: 0,
                ioWeight: 1,
            },
            ...(options.signal ? { signal: options.signal } : {}),
            memoryAdmissionTimeoutMs: options.memoryAdmissionTimeoutMs,
        },
        ({ onTerminationProof }) => options.task(onTerminationProof),
    );
}

export async function renderDjvuPageToImage(
    inputPath: string,
    outputPath: string,
    pageNumber: number,
    jobId: string,
    options: TDjvuImageRenderOptions,
): Promise<IDjvuConversionResult> {
    const { signal, cleanup } = createJobSignal(jobId, options.signal);
    try {
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        await runDjvuEngine(
            {
                type: 'renderPageToFile',
                djvuPath: inputPath,
                pageNumber,
                outputPath,
                options: {
                    format: options.format ?? 'ppm',
                    ...(options.mode ? { mode: options.mode } : {}),
                    ...(options.subsample !== undefined && options.subsample > 1 ? { subsample: options.subsample } : {}),
                    ...(options.targetWidthPx !== undefined && options.targetHeightPx !== undefined
                        ? {
                              targetWidthPx: options.targetWidthPx,
                              targetHeightPx: options.targetHeightPx,
                          }
                        : {}),
                },
            },
            {
                signal,
                timeoutMs: DJVU_IMAGE_PROCESS_TIMEOUT_MS,
                ...(options.brokerRun
                    ? {
                          brokerRun: options.brokerRun,
                          ...(options.memoryAdmissionTimeoutMs === undefined
                              ? {}
                              : { memoryAdmissionTimeoutMs: options.memoryAdmissionTimeoutMs }),
                      }
                    : { memoryAdmissionTimeoutMs: options.memoryAdmissionTimeoutMs }),
                ...(options.onTerminationProof ? { onTerminationProof: options.onTerminationProof } : {}),
                ...(options.sourcePageSize ? { sourcePageSize: options.sourcePageSize } : {}),
            },
        );
        const outputStat = await stat(outputPath);
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        return {
            success: true,
            outputPath,
            fileSize: outputStat.size,
        };
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        await cleanupPartialOutput(outputPath);
        return {
            success: false,
            outputPath,
            fileSize: 0,
            error: signal.aborted ? DJVU_CONVERSION_CANCELED_MESSAGE : getErrorMessage(error),
            cause: error,
        };
    } finally {
        cleanup();
    }
}

export const convertDjvuPageToImage = renderDjvuPageToImage;

export async function cancelConversion(jobId: string) {
    let canceled = false;
    mainJobBroker.cancelOwner(jobId, DJVU_CONVERSION_CANCELED_MESSAGE);

    for (const [activeId, controllers] of activeJobAbortControllers.entries()) {
        if (activeId === jobId || activeId.startsWith(`${jobId}-`)) {
            for (const controller of controllers) {
                if (!controller.signal.aborted) {
                    controller.abort(new DOMException(DJVU_CONVERSION_CANCELED_MESSAGE, 'AbortError'));
                    canceled = true;
                }
            }
        }
    }

    await Promise.resolve();
    return canceled;
}
