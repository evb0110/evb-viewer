// Public because OCR renders its Poppler page batches through it too, with annotations included.
import {dirname, join} from 'node:path';
import {createPdftoppmPageProgress} from '@electron/native-tools/createPdftoppmPageProgress';
import {runNativeCommand} from '@electron/native-tools/runNativeCommand';
import {
    chainJobBrokerRunContext,
    mergeTerminationProofSinks,
    type IJobBrokerRunContext,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {readPpmDimensions} from '@evb/scan-cleanup/core/rasterLayerDimensions';
import type {TScanCleanupOpenFile} from '@evb/scan-cleanup/core/rasterLayerDimensions';
import {SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@evb/scan-cleanup/core/pageBatches';
import {buildPdftoppmRenderArgs, type IPdftoppmRenderOptions} from '@evb/scan-cleanup/adapters/createScanCleanupRenderers';
import type {
    IScanCleanupProcessResult,
    IScanCleanupRasterRenderLimits,
    IScanCleanupRunCommandOptions,
    TScanCleanupLog,
} from '@evb/scan-cleanup/core/types';

type TScanCleanupRasterBatchRunCommand = (
    command: string,
    args: string[],
    options?: IScanCleanupRunCommandOptions & {brokerRun?: IJobBrokerRunContext},
) => Promise<IScanCleanupProcessResult>;

const PDFTOPPM_BATCH_TIMEOUT_MS = 3 * 60 * 1_000;
// Analyze already owns a bounded 1,024-page manifest. Keeping the Poppler
// range at that same boundary removes the page-tree seek and process startup
// from every small staging window without making the detector's manifest or
// native input window larger.
const MAX_RASTER_BATCH_PAGES = SCAN_CLEANUP_STREAMING_BATCH_PAGES;

export interface IScanCleanupRasterBatchTarget {
    /**
     * Each page's own bounds. Pages of unknown geometry carry `scaleToFitPx`,
     * which Poppler applies to the whole range, so a batch's pages share one.
     */
    limits: IScanCleanupRasterRenderLimits;
    outputPath: string;
    pageNumber: number;
}

interface IScanCleanupRasterBatchResult {
    height: number;
    pageNumber: number;
    width: number;
}

export interface IScanCleanupRasterBatchInput extends Pick<IPdftoppmRenderOptions, 'renderBox'> {
    dpi: number;
    /** Optional MediaBox pixel slice (`-x -y -W -H`), never combined with `-cropbox`. */
    crop?: {
        x: number;
        y: number;
        width: number;
        height: number;
    };
    /** Scan cleanup reads the page without annotation appearances (the default); OCR reads them. */
    annotations?: 'include' | 'exclude';
    /** The bundled Poppler's environment (fonts, data), as single-page renders pass it. */
    popplerEnv?: NodeJS.ProcessEnv;
    log: TScanCleanupLog;
    pdftoppmBinary: string;
    signal: AbortSignal;
    sourcePdfPath: string;
    targets: readonly IScanCleanupRasterBatchTarget[];
    onPageRendered?: (pageNumber: number) => void;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

export interface IScanCleanupRasterBatchFileSystem {
    mkdtemp: (prefix: string) => Promise<string>;
    open: TScanCleanupOpenFile;
    readdir: (
        path: string,
        options: {withFileTypes: true},
    ) => Promise<
        ReadonlyArray<{
            isFile: () => boolean;
            name: string;
        }>
    >;
    rename: (oldPath: string, newPath: string) => Promise<void>;
    rm: (
        path: string,
        options: {
            force: boolean;
            recursive: boolean;
        },
    ) => Promise<void>;
}

function validateTargets(targets: readonly IScanCleanupRasterBatchTarget[]) {
    if (targets.length < 1 || targets.length > MAX_RASTER_BATCH_PAGES) {
        throw new RangeError(`Poppler raster batch must contain 1-${String(MAX_RASTER_BATCH_PAGES)} pages`);
    }
    for (const [index, target] of targets.entries()) {
        if (
            !Number.isSafeInteger(target.pageNumber) ||
            target.pageNumber < 1 ||
            (index > 0 && target.pageNumber !== targets[index - 1]!.pageNumber + 1)
        ) {
            throw new RangeError('Poppler raster batch pages must be contiguous and ordered');
        }
        if (
            target.limits.expectedWidthPx > target.limits.maxDimensionPx ||
            target.limits.expectedHeightPx > target.limits.maxDimensionPx ||
            target.limits.expectedWidthPx * target.limits.expectedHeightPx > target.limits.maxPixels
        ) {
            throw new RangeError(`Poppler raster batch page ${String(target.pageNumber)} exceeds limits`);
        }
        if (target.limits.scaleToFitPx !== targets[0]!.limits.scaleToFitPx) {
            throw new RangeError('Poppler raster batch pages must share one scale-to-fit bound');
        }
    }
}

function validateBatchCrop(crop: IScanCleanupRasterBatchInput['crop']) {
    if (crop === undefined) {
        return;
    }
    for (const field of ['x', 'y', 'width', 'height'] as const) {
        const value = crop[field];
        const minimum = field === 'x' || field === 'y' ? 0 : 1;
        if (!Number.isSafeInteger(value) || value < minimum) {
            throw new TypeError(`Poppler pixel crop ${field} must be a ${minimum === 0 ? 'non-negative' : 'positive'} safe integer`);
        }
    }
}

export function createScanCleanupRasterBatchRenderer(
    runCommand: TScanCleanupRasterBatchRunCommand = runNativeCommand,
    fileSystem: IScanCleanupRasterBatchFileSystem,
) {
    return async (input: IScanCleanupRasterBatchInput): Promise<IScanCleanupRasterBatchResult[]> => {
        validateBatchCrop(input.crop);
        validateTargets(input.targets);
        const firstPage = input.targets[0]!.pageNumber;
        const lastPage = input.targets.at(-1)!.pageNumber;
        const scratch = await fileSystem.mkdtemp(join(dirname(input.targets[0]!.outputPath), 'pdftoppm-batch-'));
        const prefix = join(scratch, 'page');
        let terminationProof: Promise<boolean> | undefined;
        let failure: unknown;
        const recordLocalProof: TTerminationProofSink = (proof) => {
            terminationProof = proof;
        };
        const scopedBrokerRun = chainJobBrokerRunContext(
            chainJobBrokerRunContext(input.brokerRun, input.onTerminationProof),
            recordLocalProof,
        );
        const directProofSink =
            scopedBrokerRun === undefined ? mergeTerminationProofSinks(input.onTerminationProof, recordLocalProof) : undefined;
        /** Targets this batch has published; a batch that fails takes them back. */
        const publishedPaths: string[] = [];
        const commandLabel = `pdftoppm(pages=${String(firstPage)}-${String(lastPage)},dpi=${String(input.dpi)})`;
        const isMultiPageBatch = input.targets.length > 1;
        const stallAbort = isMultiPageBatch ? new AbortController() : undefined;
        const completedProgressPages = new Set<number>();
        let stallTimer: NodeJS.Timeout | undefined;
        const clearStallTimer = () => {
            if (stallTimer !== undefined) {
                clearTimeout(stallTimer);
                stallTimer = undefined;
            }
        };
        const armStallTimer = () => {
            if (stallAbort === undefined) {
                return;
            }
            clearStallTimer();
            stallTimer = setTimeout(() => {
                stallTimer = undefined;
                stallAbort.abort(new Error(`${commandLabel} timed out after ${String(PDFTOPPM_BATCH_TIMEOUT_MS)}ms without page progress`));
            }, PDFTOPPM_BATCH_TIMEOUT_MS);
            stallTimer.unref();
        };
        try {
            // Poppler writes PPM; its PNG writer is fixed at maximum zlib
            // compression and would dominate detection on scanned pages.
            // Preserve each page's three-minute budget across multi-page runs by
            // renewing the inactivity deadline on each newly completed page.
            armStallTimer();
            try {
                await runCommand(
                    input.pdftoppmBinary,
                    [
                        '-progress',
                        ...buildPdftoppmRenderArgs({
                            dpi: input.dpi,
                            renderBox: input.crop !== undefined ? 'mediabox' : input.renderBox,
                            annotations: input.annotations ?? 'exclude',
                            limits: input.targets[0]!.limits,
                        }),
                        '-f',
                        String(firstPage),
                        '-l',
                        String(lastPage),
                        ...(input.crop === undefined
                            ? []
                            : ['-x', String(input.crop.x), '-y', String(input.crop.y), '-W', String(input.crop.width), '-H', String(input.crop.height)]),
                        input.sourcePdfPath,
                        prefix,
                    ],
                    {
                        commandLabel,
                        ...(input.popplerEnv === undefined ? {} : {env: input.popplerEnv}),
                        timeoutMs: PDFTOPPM_BATCH_TIMEOUT_MS * input.targets.length,
                        signal: stallAbort === undefined ? input.signal : AbortSignal.any([input.signal, stallAbort.signal]),
                        log: input.log,
                        ...(scopedBrokerRun !== undefined
                            ? {brokerRun: scopedBrokerRun}
                            : directProofSink === undefined
                              ? {}
                              : {onTerminationProof: directProofSink}),
                        onStderr: createPdftoppmPageProgress((pageNumber) => {
                            if (pageNumber < firstPage || pageNumber > lastPage) {
                                return;
                            }
                            if (!completedProgressPages.has(pageNumber)) {
                                completedProgressPages.add(pageNumber);
                                armStallTimer();
                            }
                            // Progress is a side channel: its failure must neither
                            // stop Poppler nor fail the pages this batch rendered.
                            try {
                                input.onPageRendered?.(pageNumber);
                            } catch (error) {
                                input.log(
                                    'warn',
                                    `Scan cleanup could not report rendered page ${String(pageNumber)}: ${getErrorMessage(error)}`,
                                );
                            }
                        }),
                    },
                );
            } finally {
                clearStallTimer();
            }
            const generatedByPage = new Map<number, string>();
            for (const entry of await fileSystem.readdir(scratch, {withFileTypes: true})) {
                const match = /^page-(\d+)\.ppm$/u.exec(entry.name);
                if (!entry.isFile() || match === null) {
                    continue;
                }
                generatedByPage.set(Number.parseInt(match[1]!, 10), join(scratch, entry.name));
            }
            const results: IScanCleanupRasterBatchResult[] = [];
            for (const target of input.targets) {
                input.signal.throwIfAborted();
                const generatedPath = generatedByPage.get(target.pageNumber);
                if (generatedPath === undefined) {
                    throw new Error(`Poppler raster batch did not produce page ${String(target.pageNumber)}`);
                }
                const dimensions = await readPpmDimensions(generatedPath, fileSystem.open);
                if (
                    dimensions.width > target.limits.maxDimensionPx ||
                    dimensions.height > target.limits.maxDimensionPx ||
                    dimensions.width * dimensions.height > target.limits.maxPixels
                ) {
                    throw new RangeError(`PPM raster ${String(dimensions.width)}x${String(dimensions.height)} exceeds limits`);
                }
                // evb-scan-cleanup sniffs P6 magic bytes directly, so handing
                // Poppler's PPM straight through skips per-page PNG encode and
                // decode during detection.
                await fileSystem.rename(generatedPath, target.outputPath);
                publishedPaths.push(target.outputPath);
                results.push({
                    height: dimensions.height,
                    pageNumber: target.pageNumber,
                    width: dimensions.width,
                });
            }
            return results;
        } catch (error) {
            failure = error;
            // Pages publish only after Poppler has exited, so a later page's
            // failure leaves nothing writing them: the caller renders them
            // again elsewhere, and their copies here would be orphaned.
            await Promise.all(
                publishedPaths.map((path) =>
                    fileSystem.rm(path, {force: true, recursive: false}).catch((removeError: unknown) => {
                        input.log('warn', `Scan cleanup could not remove a raster of a failed batch: ${getErrorMessage(removeError)}`);
                    }),
                ),
            );
            throw error;
        } finally {
            const removeScratch = () =>
                fileSystem
                    .rm(scratch, {
                        force: true,
                        recursive: true,
                    })
                    .catch((error: unknown) => {
                        input.log('warn', `Scan cleanup could not remove raster batch scratch directory: ${getErrorMessage(error)}`);
                    });
            // The shared single-page renderer's rule: a Poppler that may still
            // be writing keeps its directory until the runner proves it gone.
            if (getUnprovenNativeTerminationDetail(failure) === undefined) {
                await removeScratch();
            } else {
                void terminationProof?.then((proven) => (proven ? removeScratch() : undefined)).catch(() => undefined);
            }
        }
    };
}
