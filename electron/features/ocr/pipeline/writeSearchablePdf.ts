import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import type { IDesktopOcrTextLayerPage } from '@contracts/desktopPdfPageOps';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { getErrorMessage } from '@electron/utils/error';

/**
 * Collects the recognized page checkpoints, each naming its page's serialized
 * layer file, so no page's layer is held in JS memory, and runs pdf-page-ops
 * to write the searchable layer as incremental revisions of the source PDF.
 * A page engine whose exit after cancellation is unproven (marked so, or its
 * termination proof settled false) keeps its output until the proof settles
 * true. The failure is then rethrown marked unproven, and `onInputsRetained`
 * receives the proof so the caller keeps the page checkpoints the request
 * names as well.
 */
export async function writeSearchablePdf(input: {
    pdfPageOpsBinary: string;
    sourcePdfPath: string;
    pages: AsyncIterable<{
        pageNumber: number;
        layerPath: string;
    }>;
    tempDir: string;
    sessionId: string;
    signal: AbortSignal;
    onInputsRetained?: (exitProof: Promise<boolean>) => void;
}) {
    const outputPath = join(input.tempDir, `${input.sessionId}-merged.pdf`);
    let terminationProof: Promise<boolean> | undefined;
    let exitUnproven = false;

    try {
        input.signal.throwIfAborted();
        const pages: IDesktopOcrTextLayerPage[] = [];
        for await (const checkpoint of input.pages) {
            input.signal.throwIfAborted();
            pages.push({ pageNumber: checkpoint.pageNumber, source: checkpoint.layerPath });
        }
        if (pages.length === 0) {
            throw new Error('No recognized OCR pages were available to write');
        }

        input.signal.throwIfAborted();
        await runDesktopPageOpsWasm(
            input.pdfPageOpsBinary,
            { kind: 'ocrTextLayer', inputPath: input.sourcePdfPath, outputPath, instructions: { pages } },
            {
                commandLabel: 'evb-pdf-page-ops(ocr-text-layer)',
                signal: input.signal,
                onTerminationProof: (proof) => {
                    terminationProof = proof;
                },
            },
        );
        return outputPath;
    } catch (error) {
        let failure = error;
        // The worker client rejects with the plain cancel reason once its
        // proof settles, so a false proof is the only sign the engine lives on.
        if (getUnprovenNativeTerminationDetail(error) === undefined && terminationProof && !(await terminationProof.catch(() => false))) {
            failure = markUnprovenNativeTermination(
                new Error(`evb-pdf-page-ops did not confirm its exit: ${getErrorMessage(error)}`, { cause: error }),
                'evb-pdf-page-ops exit after cancellation was not proven; its inputs may still be open',
            );
        }
        exitUnproven = getUnprovenNativeTerminationDetail(failure) !== undefined;
        if (exitUnproven) {
            input.onInputsRetained?.(terminationProof?.catch(() => false) ?? Promise.resolve(false));
        } else {
            await rm(outputPath, { force: true }).catch(() => undefined);
        }
        throw failure;
    } finally {
        if (exitUnproven) {
            // The page engine may still read the page checkpoints and write
            // the output: it goes once the engine is proven gone, and stays if it never is.
            void terminationProof?.then((proven) => (proven ? rm(outputPath, { force: true }) : undefined)).catch(() => undefined);
        }
    }
}
