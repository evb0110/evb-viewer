import {open, rm} from 'node:fs/promises';
import {join} from 'node:path';
import {buildOcrTextLayerPageInstruction, type IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {getErrorMessage} from '@electron/utils/error';

const STREAM_WRITE_BUFFER_CHARS = 64 * 1024;

/**
 * Streams recognized page checkpoints into the JSON instructions sidecar one
 * page at a time (without retaining all page records or serialized JSON in JS
 * memory) and runs pdf-page-ops to write the searchable layer as incremental
 * revisions of the source PDF. A page engine whose exit after cancellation
 * is unproven (marked so, or its termination proof settled false) keeps its
 * instructions and output until the proof settles true. The failure is then
 * rethrown marked unproven, and `onInputsRetained` receives the proof so the
 * caller keeps the page checkpoints the instructions name as well.
 */
export async function writeSearchablePdf(input: {
    pdfPageOpsBinary: string;
    sourcePdfPath: string;
    pages: AsyncIterable<{
        pdfPath: string;
        page: Omit<IOcrRecognizedPage, 'pdf'>;
    }>;
    tempDir: string;
    sessionId: string;
    signal: AbortSignal;
    onInputsRetained?: (exitProof: Promise<boolean>) => void;
}) {
    const instructionsPath = join(input.tempDir, `${input.sessionId}-text-layer.json`);
    const outputPath = join(input.tempDir, `${input.sessionId}-merged.pdf`);
    let pageCount = 0;
    let terminationProof: Promise<boolean> | undefined;
    let exitUnproven = false;
    const removeScratch = () => Promise.all([rm(outputPath, {force: true}), rm(instructionsPath, {force: true})]).catch(() => undefined);

    try {
        input.signal.throwIfAborted();
        const handle = await open(instructionsPath, 'w');
        try {
            let buffered = '{"pages":[';
            const flush = async () => {
                if (buffered.length === 0) {
                    return;
                }
                const chunk = Buffer.from(buffered, 'utf8');
                buffered = '';
                let offset = 0;
                while (offset < chunk.byteLength) {
                    const {bytesWritten} = await handle.write(chunk, offset, chunk.byteLength - offset);
                    if (bytesWritten <= 0) {
                        throw new Error(`Short write while staging OCR instructions: ${instructionsPath}`);
                    }
                    offset += bytesWritten;
                }
            };

            for await (const checkpoint of input.pages) {
                input.signal.throwIfAborted();
                const serialized = JSON.stringify(buildOcrTextLayerPageInstruction(checkpoint.page, checkpoint.pdfPath));
                buffered += pageCount === 0 ? serialized : `,${serialized}`;
                pageCount += 1;
                if (buffered.length >= STREAM_WRITE_BUFFER_CHARS) {
                    await flush();
                }
            }

            if (pageCount === 0) {
                throw new Error('No recognized OCR pages were available to write');
            }
            buffered += ']}';
            await flush();
        } finally {
            await handle.close();
        }

        input.signal.throwIfAborted();
        await runNativeToolCommand(
            input.pdfPageOpsBinary,
            ['ocr-text-layer', '--input', input.sourcePdfPath, '--output', outputPath, '--instructions-file', instructionsPath],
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
                new Error(`evb-pdf-page-ops did not confirm its exit: ${getErrorMessage(error)}`, {cause: error}),
                'evb-pdf-page-ops exit after cancellation was not proven; its inputs may still be open',
            );
        }
        exitUnproven = getUnprovenNativeTerminationDetail(failure) !== undefined;
        if (exitUnproven) {
            input.onInputsRetained?.(terminationProof?.catch(() => false) ?? Promise.resolve(false));
        } else {
            await rm(outputPath, {force: true}).catch(() => undefined);
        }
        throw failure;
    } finally {
        if (exitUnproven) {
            // The page engine may still read the instructions (and the page
            // checkpoints they name) and write the output: they go once it
            // is proven gone, and stay if it never is.
            void terminationProof?.then((proven) => (proven ? removeScratch() : undefined)).catch(() => undefined);
        } else {
            await rm(instructionsPath, {force: true}).catch(() => undefined);
        }
    }
}
