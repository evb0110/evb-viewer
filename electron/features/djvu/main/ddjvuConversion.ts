import { existsSync } from 'node:fs';
import { stat, unlink } from 'node:fs/promises';
import type { DjvuRenderFormat, DjvuRenderMode } from '@contracts/engine.generated';
import { renderDjvuPageStaged } from '@electron/features/djvu/main/djvuRead';
import { abortErrorFromSignal } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';

interface IDjvuConversionResult {
    success: boolean;
    outputPath: string;
    fileSize: number;
    width?: number;
    height?: number;
    present?: boolean;
    error?: string;
    cause?: unknown;
}

export interface IDjvuImageRenderOptions {
    format?: DjvuRenderFormat;
    mode?: DjvuRenderMode;
    subsample?: number;
    targetWidthPx?: number;
    targetHeightPx?: number;
    signal?: AbortSignal;
}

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

export async function renderDjvuPageToImage(
    inputPath: string,
    outputPath: string,
    pageNumber: number,
    jobId: string,
    options: IDjvuImageRenderOptions = {},
): Promise<IDjvuConversionResult> {
    const { signal, cleanup } = createJobSignal(jobId, options.signal);
    try {
        if (signal.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const rendered = await renderDjvuPageStaged(
            inputPath,
            {
                pageNumber,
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
            {
                signal,
                outputPath,
                timeoutMs: DJVU_IMAGE_PROCESS_TIMEOUT_MS,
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
            width: rendered.width,
            height: rendered.height,
            present: rendered.present,
        };
    } catch (error) {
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
