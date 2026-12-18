import { rm, stat } from 'fs/promises';
import type {
    IPdfOptimizeDiagnostics,
    IPdfOptimizeOptions,
    IPdfOptimizeProgress,
    IPdfOptimizeResult,
    TPdfOptimizePreset,
} from '@contracts/electronApiDocuments';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import { parseDocumentRef } from '@contracts/documentRef';
import type { TRequestId } from '@contracts/shared';
import { runDesktopEngine } from '@electron/engine';
import { atomicReplace, makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { assertDestinationWritable } from '@electron/file-access/documentPublication';
import { analyzePdfConformanceFile } from '@electron/features/documents/main/pdfConformance';
import { getPdfOptimizeRefusalReason } from '@pdf-core/pdfConformanceHelpers';
import { optimizeProgress, optimizeValidation } from '@pdf-core/pdfOptimization';

interface IOptimizePdfToFileOptions {
    requestId: TRequestId;
    signal?: AbortSignal;
    onProgress?: (progress: IPdfOptimizeProgress) => void;
}

function requireDocumentRef(value: unknown) {
    const documentRef = parseDocumentRef(value);
    if (documentRef === null) {
        throw new Error('Expected an absolute document ref');
    }
    return documentRef;
}

export async function assertPdfOptimizationEligible(
    inputPath: string,
    signal: AbortSignal | undefined,
    options?: { allowRemovePdfa?: boolean },
) {
    const conformance = await analyzePdfConformanceFile(inputPath, signal ? { signal } : {});
    const skipReason = getPdfOptimizeRefusalReason(conformance, options);
    if (skipReason) {
        throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
    }
    return conformance;
}

/** An optimized copy written beside the caller's target, and what it saves. */
export interface IPdfOptimizeCandidateFile {
    /** `ready`: `candidatePath` holds a valid copy strictly smaller than the input. Otherwise nothing is left there. */
    outcome: 'ready' | 'not-smaller' | 'invalid';
    preset: TPdfOptimizePreset;
    originalBytes: number;
    optimizedBytes: number | null;
    optimizedPages: number;
    pageCount: number;
    validation: IPdfValidationResult;
    diagnostics: IPdfOptimizeDiagnostics;
}

export async function optimizePdfCandidateFile(
    inputPath: string,
    candidatePath: string,
    options: IPdfOptimizeOptions,
    optimizeOptions: IOptimizePdfToFileOptions,
    publish?: (assertSourceCurrent: () => Promise<void>) => Promise<void>,
): Promise<IPdfOptimizeCandidateFile> {
    const { requestId, signal, onProgress } = optimizeOptions;
    const source = await stat(inputPath, { bigint: true });
    const assertSourceCurrent = async () => {
        const current = await stat(inputPath, { bigint: true });
        signal?.throwIfAborted();
        if (
            source.dev !== current.dev ||
            source.ino !== current.ino ||
            source.size !== current.size ||
            source.mtimeNs !== current.mtimeNs ||
            source.ctimeNs !== current.ctimeNs
        ) {
            throw new Error('The Optimize input changed on disk while Optimize was running');
        }
    };
    let keep = false;
    try {
        const { report, output } = await runDesktopEngine<'optimize'>({ kind: 'optimize', options }, [inputPath], {
            outputPath: candidatePath,
            ...(signal ? { signal } : {}),
            onProgress: optimizeProgress({ requestId, preset: options.preset }, onProgress),
        });
        const { validationError, warnings, ...result } = report;
        await assertSourceCurrent();
        if (result.outcome === 'ready') {
            if (output !== candidatePath) {
                throw new Error('Optimize did not stage its candidate');
            }
            await publish?.(assertSourceCurrent);
            keep = !publish;
        }
        return {
            ...result,
            optimizedBytes: result.outcome === 'invalid' ? null : result.optimizedBytes,
            validation: optimizeValidation(validationError, warnings),
        };
    } finally {
        if (!keep) {
            await rm(candidatePath, { force: true }).catch(() => undefined);
        }
    }
}

/**
 * Writes an optimized copy of `inputPath` to `outputPath` only when the copy
 * is smaller. Otherwise nothing is written and the result says so with the
 * size the best attempt reached.
 */
export async function optimizePdfToFile(
    inputPath: string,
    outputPath: string,
    options: IPdfOptimizeOptions,
    optimizeOptions: IOptimizePdfToFileOptions,
): Promise<IPdfOptimizeResult> {
    const candidatePath = makeSiblingTempPath(outputPath);
    const { outcome, validation, ...sizes } = await optimizePdfCandidateFile(
        inputPath,
        candidatePath,
        options,
        optimizeOptions,
        (assertSourceCurrent) =>
            atomicReplace(candidatePath, outputPath, {
                // A source change or cancellation found before the rename leaves the destination as it was.
                assertDestinationCurrent: async () => {
                    await assertDestinationWritable(outputPath);
                    await assertSourceCurrent();
                },
            }),
    );
    return outcome === 'ready'
        ? { ...sizes, outcome: 'saved', path: requireDocumentRef(outputPath), validation }
        : { ...sizes, outcome, path: null, validation };
}
