import { copyFile, stat } from 'node:fs/promises';
import { decodePageGeometry } from '@contracts/decodePageGeometry';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { requirePageIndex } from '@contracts/pageNumbers';
import { PdfPageOpsCapabilityError, type TPdfPageOpsCapabilityErrorCode } from '@contracts/pageOpsErrors';
import type { ICropMargins, IPageGeometry } from '@contracts/shared';
import { normalizeCropMargins } from '@contracts/shared';
import { runDesktopEngine } from '@electron/engine';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { measureElectronPerfAsync } from '@electron/utils/measureElectronPerfAsync';

function createNativeModifiedAt() {
    const date = new Date();
    const pad = (value: number, length = 2) => String(value).padStart(length, '0');
    return `D:${pad(date.getUTCFullYear(), 4)}${pad(date.getUTCMonth() + 1)}${pad(date.getUTCDate())}${pad(date.getUTCHours())}${pad(date.getUTCMinutes())}${pad(date.getUTCSeconds())}Z`;
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

function nativeFailureCode(error: unknown): TPdfPageOpsCapabilityErrorCode {
    return hasNativeErrorCode(error) && error.code === 'too-large' ? 'too-large' : 'native-failure';
}

function createNativePageGeometryFailure(error: unknown) {
    return new PdfPageOpsCapabilityError(nativeFailureCode(error), `Native page geometry failed: ${getErrorMessage(error)}`, {
        operation: 'get-page-geometry',
        cause: error,
    });
}

async function applyPageCropMutations(
    operation: 'crop' | 'remove-crop',
    sourcePath: string,
    targetPath: string,
    mutations: Record<string, unknown>,
    signal?: AbortSignal,
) {
    throwIfAborted(signal);
    try {
        const { output } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'saveMutationsReported',
                    afterPage: 0,
                    payload: {
                        ...mutations,
                        modifiedAt: createNativeModifiedAt(),
                    },
                },
            },
            [sourcePath],
            { outputPath: targetPath, signal },
        );
        if (output === null && sourcePath !== targetPath) {
            await copyFile(sourcePath, targetPath);
        }
        const outputStat = await stat(targetPath);
        if (outputStat.size === 0) {
            throw new Error('Native page crop produced an empty PDF');
        }
    } catch (error) {
        if (isAbortError(error) || signal?.aborted) {
            throw error;
        }
        if (error instanceof PdfPageOpsCapabilityError) {
            throw error;
        }
        throw new PdfPageOpsCapabilityError(
            nativeFailureCode(error),
            `Native page operation ${operation} failed: ${getErrorMessage(error)}`,
            {
                operation,
                cause: error,
            },
        );
    }
}

export async function cropPages(
    workingCopyPath: string,
    pages: number[],
    margins: ICropMargins,
    _senderWebContentsId?: number,
    signal?: AbortSignal,
    outputPath = workingCopyPath,
) {
    const normalizedMargins = normalizeCropMargins(margins);
    await measureElectronPerfAsync(
        'page-ops:crop',
        () =>
            applyPageCropMutations(
                'crop',
                workingCopyPath,
                outputPath,
                {
                    pageCrops: pages.map((page) => ({
                        pageIndex: requirePageIndex(page - 1),
                        top: normalizedMargins.top,
                        bottom: normalizedMargins.bottom,
                        left: normalizedMargins.left,
                        right: normalizedMargins.right,
                        ...(normalizedMargins.physical ? { physical: true } : {}),
                    })),
                },
                signal,
            ),
        {
            thresholdMs: 25,
            details: {
                workingCopyPath,
                pageCount: pages.length,
            },
        },
    );
}

export async function removeCropFromPages(
    workingCopyPath: string,
    pages: number[],
    _senderWebContentsId?: number,
    signal?: AbortSignal,
    outputPath = workingCopyPath,
) {
    await measureElectronPerfAsync(
        'page-ops:removeCrop',
        () =>
            applyPageCropMutations(
                'remove-crop',
                workingCopyPath,
                outputPath,
                {
                    pageCropRemovals: pages.map((page) => requirePageIndex(page - 1)),
                },
                signal,
            ),
        {
            thresholdMs: 25,
            details: {
                workingCopyPath,
                pageCount: pages.length,
            },
        },
    );
}

export async function getPageGeometry(
    workingCopyPath: string,
    pageNumber: number,
    _senderWebContentsId?: number,
    signal?: AbortSignal,
): Promise<IPageGeometry> {
    throwIfAborted(signal);
    try {
        const { report } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'getPageGeometry',
                    pages: [pageNumber],
                },
            },
            [workingCopyPath],
            { signal },
        );
        throwIfAborted(signal);
        const geometry = decodePageGeometry(report.data);
        if (geometry === null) {
            throw new Error('Native page geometry returned an invalid response');
        }
        return geometry;
    } catch (error) {
        if (isAbortError(error) || signal?.aborted) {
            throw error;
        }
        if (error instanceof PdfPageOpsCapabilityError) {
            throw error;
        }
        throw createNativePageGeometryFailure(error);
    }
}
