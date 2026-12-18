import { basename, dirname, extname, join } from 'path';
import { runDesktopEngine } from '@electron/engine';
export { isPdfPath, isDjvuPath, isPdfOrImagePath, isSupportedOpenPath } from '@electron/utils/documentFileTypes';

export interface ICreatePdfFromInputPathsProgress {
    processed: number;
    total: number;
    percent: number;
    elapsedMs: number;
    estimatedRemainingMs: number | null;
}

interface ICreatePdfFromInputPathsOptions {
    imagePageWidthPoints?: number;
    onProgress?: (progress: ICreatePdfFromInputPathsProgress) => void;
    signal?: AbortSignal;
}

export function buildCombinedPdfOutputPath(inputPaths: string[]) {
    if (inputPaths.length === 0) {
        return 'combined.pdf';
    }

    const firstPath = inputPaths[0];
    if (!firstPath) {
        return 'combined.pdf';
    }
    const dir = dirname(firstPath);
    const stem = basename(firstPath, extname(firstPath));
    const outputName = inputPaths.length === 1 ? `${stem}.pdf` : `combined-${Date.now()}.pdf`;

    return join(dir, outputName);
}

export async function createPdfFileFromInputPaths(inputPaths: string[], outputPath: string, options?: ICreatePdfFromInputPathsOptions) {
    const startedAt = Date.now();
    const result = await runDesktopEngine(
        {
            kind: 'images-to-pdf',
            options: {
                names: inputPaths.map((path) => basename(path)),
                ...(options?.imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints: options.imagePageWidthPoints }),
            },
        },
        inputPaths,
        {
            outputPath,
            signal: options?.signal,
            onProgress(processed, total) {
                const elapsedMs = Date.now() - startedAt;
                options?.onProgress?.({
                    processed,
                    total,
                    percent: Math.round((processed / total) * 100),
                    elapsedMs,
                    estimatedRemainingMs: processed ? Math.round((elapsedMs * (total - processed)) / processed) : null,
                });
            },
        },
    );
    if (!result.output) {
        throw new Error('Image assembly produced no PDF');
    }
    return result.output;
}
