import { basename, dirname, extname, join } from 'path';
import { runDesktopEngine } from '@electron/engine';
import { getDjvuIndirectComponents } from '@electron/features/djvu/main/metadata';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { isDjvuPath } from '@electron/utils/documentFileTypes';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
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

async function runCombineEngine(
    effectiveInputPaths: string[],
    outputPath: string,
    startedAt: number,
    options?: ICreatePdfFromInputPathsOptions,
) {
    const result = await runDesktopEngine(
        {
            kind: 'images-to-pdf',
            options: {
                names: effectiveInputPaths.map((path) => basename(path)),
                ...(options?.imagePageWidthPoints === undefined ? {} : { imagePageWidthPoints: options.imagePageWidthPoints }),
            },
        },
        effectiveInputPaths,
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

export async function createPdfFileFromInputPaths(inputPaths: string[], outputPath: string, options?: ICreatePdfFromInputPathsOptions) {
    const startedAt = Date.now();
    const indirectDjvuInputs: Array<{ index: number; path: string; components: Array<{ id: string; path: string }> }> = [];
    for (const [index, inputPath] of inputPaths.entries()) {
        if (!isDjvuPath(inputPath)) {
            continue;
        }
        options?.signal?.throwIfAborted();
        const components = await getDjvuIndirectComponents(inputPath, {
            ...(options?.signal ? { signal: options.signal } : {}),
        });
        if (components.length > 0) {
            indirectDjvuInputs.push({ index, path: inputPath, components });
        }
    }

    if (indirectDjvuInputs.length === 0) {
        return runCombineEngine(inputPaths, outputPath, startedAt, options);
    }

    return usingManagedScratchScope('pdfExport-scope-', getAppTempDir(), async (tempDir) => {
        const effectiveInputPaths = [...inputPaths];
        for (const entry of indirectDjvuInputs) {
            options?.signal?.throwIfAborted();
            const convertedPath = join(tempDir, `indirect-djvu-${entry.index}.pdf`);
            const { output } = await runDesktopEngine<'djvu-to-pdf'>(
                { kind: 'djvu-to-pdf', options: { components: entry.components.map(({ id }) => id) } },
                [entry.path, ...entry.components.map(({ path }) => path)],
                {
                    outputPath: convertedPath,
                    signal: options?.signal,
                },
            );
            if (!output) {
                throw new Error('DjVu conversion did not produce a PDF');
            }
            effectiveInputPaths[entry.index] = output;
        }
        return runCombineEngine(effectiveInputPaths, outputPath, startedAt, options);
    });
}
