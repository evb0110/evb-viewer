import {open, readdir, rm, stat, writeFile} from 'fs/promises';
import {extname, join} from 'path';
import {copyNewWorkingFile} from '@document-store/nodeStorePort';
import type {IPdfOptimizeOptions, IPdfOptimizeProgress, IPdfOptimizeResult, TPdfOptimizePreset} from '@contracts/electronApiDocuments';
import {isPdfOptimizePreset} from '@contracts/electronApiDocuments';
import {isRecord} from '@contracts/runtimeGuards';
import {getPdfNativeToolPaths} from '@electron/pdf/nativeToolPaths';
import {buildPopplerEnv} from '@electron/native-tools/buildPopplerEnv';
import {createPdftoppmPageProgress} from '@electron/native-tools/createPdftoppmPageProgress';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {assertNonEmptyPdfOutput, getPdfPageCount, resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {QPDF_OUTPUT_SUCCESS_EXIT_CODES, runQpdfCommand} from '@electron/features/page-ops/publicNative';
import {createPdfPageSizeStore, type IPdfPageSize} from '@electron/pdf/pdfPageSizes';
import {isAbortError} from '@electron/utils/abort';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {writePdfWithNativeImageCombineManifest} from '@electron/image/tryCreatePdfWithNativeImageCombiner';
import {optimizePdfForSave} from '@electron/features/documents/main/pdfSaveAsOptimization';
import {atomicReplace, makeSiblingTempPath} from '@electron/utils/atomicReplace';
import {assertDestinationWritable} from '@electron/file-access/documentPublication';
import {parseDocumentRef} from '@contracts/documentRef';
import type {TRequestId} from '@contracts/shared';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {usingManagedScratchScope} from '@electron/utils/managedScratchTemp';
import {
    classifyPageImages,
    recompressImages,
    replacePageImages,
    type IReplacementPage,
} from '@electron/features/documents/main/pdfOptimizationPasses';
import {analyzePdfConformanceFile, validatePdfFile} from '@electron/features/documents/main/pdfConformance';
import {
    PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
    RASTER_PRESETS,
    resolvePdfOptimizePercent,
    type IPdfOptimizePageWork,
    type IPdfRasterOptimizePreset,
} from '@pdf-core/pdfOptimization';
import {getPdfLosslessOptimizationSkipReason} from '@pdf-core/pdfConformanceHelpers';
import {
    buildCanonicalCropSaveMutationsPayload,
    buildPopplerPageRenderArgs,
    groupConsecutivePopplerRenderPlans,
    resolvePopplerCanonicalRotationArgs,
    resolvePopplerPageRenderPlan,
    type IPopplerPageRenderPlan,
} from '@pdf-core/popplerPageGeometry';

const PDF_OPTIMIZE_RENDER_CHUNK_PAGES = 10;
const PDF_OPTIMIZE_CLASSIFY_WINDOW_PAGES = 100;
const NETPBM_HEADER_BYTES = 512;
const OPTIMIZE_STAGED_CROP_MODIFIED_AT = 'D:20260101000000Z';

interface IPdfOptimizePageRange {
    firstPage: number;
    lastPage: number;
}

interface IOptimizeProgressContext {
    cancelGroup?: string;
    requestId: TRequestId;
    preset: TPdfOptimizePreset;
    signal?: AbortSignal;
    emit?: (progress: IPdfOptimizeProgress) => void;
    pages?: IPdfOptimizePageWork;
}

interface IOptimizePdfToFileOptions {
    cancelGroup?: string;
    requestId: TRequestId;
    signal?: AbortSignal;
    onProgress?: (progress: IPdfOptimizeProgress) => void;
}

interface IOptimizedCandidate {
    validation: Awaited<ReturnType<typeof validatePdfFile>>;
    optimizedPages: number;
}

function requireDocumentRef(value: unknown) {
    const documentRef = parseDocumentRef(value);
    if (documentRef === null) {
        throw new Error('Expected an absolute document ref');
    }
    return documentRef;
}

export function normalizePdfOptimizeOptions(value: unknown): IPdfOptimizeOptions {
    if (!isRecord(value) || !isPdfOptimizePreset(value.preset)) {
        throw new Error('Invalid PDF optimize options');
    }

    return {preset: value.preset};
}

export function* createPageRanges(pageCount: number, chunkPages = PDF_OPTIMIZE_RENDER_CHUNK_PAGES): Generator<IPdfOptimizePageRange> {
    if (!Number.isSafeInteger(pageCount) || pageCount < 1) {
        throw new Error('pageCount must be a positive safe integer');
    }
    if (!Number.isSafeInteger(chunkPages) || chunkPages < 1) {
        throw new Error('chunkPages must be a positive safe integer');
    }

    let firstPage = 1;
    while (firstPage <= pageCount) {
        const pageSpan = Math.min(chunkPages, pageCount - firstPage + 1);
        const lastPage = firstPage + pageSpan - 1;
        yield {
            firstPage,
            lastPage,
        };
        if (lastPage === pageCount) {
            return;
        }
        firstPage = lastPage + 1;
    }
}

function clampProgress(processed: number, total: number) {
    const normalizedTotal = Math.max(1, Math.trunc(total));
    const normalizedProcessed = Math.max(0, Math.min(normalizedTotal, Math.trunc(processed)));
    return {
        processed: normalizedProcessed,
        total: normalizedTotal,
    };
}

function emitProgress(context: IOptimizeProgressContext, phase: IPdfOptimizeProgress['phase'], processed: number, total: number) {
    const progress = clampProgress(processed, total);
    if (context.pages !== undefined) {
        if (phase === 'rendering') {
            context.pages.rendered = Math.max(context.pages.rendered, progress.processed);
        } else if (phase === 'assembling') {
            context.pages.assembled = Math.max(context.pages.assembled, progress.processed);
        }
    }
    context.emit?.({
        requestId: context.requestId,
        preset: context.preset,
        phase,
        ...progress,
        percent: resolvePdfOptimizePercent(phase, context.pages),
    });
}

function signalOptions(context: IOptimizeProgressContext) {
    return {
        ...(context.signal ? {signal: context.signal} : {}),
        ...(context.cancelGroup ? {cancelGroup: context.cancelGroup} : {}),
    };
}

function parsePageNumber(fileName: string) {
    const match = fileName.match(/-(\d+)\.[^.]+$/u);
    if (!match) {
        return Number.POSITIVE_INFINITY;
    }
    return Number.parseInt(match[1] ?? '', 10);
}

interface IRenderedOptimizePage {
    pageNumber: number;
    path: string;
    plan: IPopplerPageRenderPlan;
}

async function collectRenderedPages(renderDir: string, prefixBaseName: string) {
    const entries = await readdir(renderDir);
    return entries
        .filter((entry) => {
            if (!entry.startsWith(`${prefixBaseName}-`)) {
                return false;
            }
            const extension = extname(entry).toLowerCase();
            return extension === '.ppm' || extension === '.pgm';
        })
        .sort((left, right) => parsePageNumber(left) - parsePageNumber(right))
        .map((entry) => ({
            pageNumber: parsePageNumber(entry),
            path: join(renderDir, entry),
        }));
}

async function tryStageCanonicalRotationPdf(
    inputPath: string,
    renderDir: string,
    plannedPages: ReadonlyArray<{pageNumber: number; plan: IPopplerPageRenderPlan}>,
    pdfinfoBinary: string,
    popplerEnv: NodeJS.ProcessEnv | undefined,
    context: IOptimizeProgressContext,
): Promise<string | null> {
    const stagedPdfPath = join(renderDir, 'canonical-rotation-input.pdf');
    try {
        const rotationArgs = await resolvePopplerCanonicalRotationArgs(
            plannedPages.map(({pageNumber, plan}) => ({
                pageNumber,
                rotation: plan.rotation,
            })),
            async (firstPage, lastPage) => {
                const {stdout} = await runNativeToolCommand(pdfinfoBinary, ['-f', String(firstPage), '-l', String(lastPage), inputPath], {
                    timeoutMs: PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
                    commandLabel: 'pdfinfo(optimize-rotation-probe)',
                    ...(popplerEnv === undefined ? {} : {env: popplerEnv}),
                    ...signalOptions(context),
                });
                return stdout;
            },
        );
        if (rotationArgs.length === 0) {
            return null;
        }
        await runQpdfCommand([inputPath, ...rotationArgs, stagedPdfPath], {
            scratchDirectory: renderDir,
            timeoutMs: PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
            allowedExitCodes: QPDF_OUTPUT_SUCCESS_EXIT_CODES,
            commandLabel: 'qpdf(optimize-canonical-rotation)',
            ...signalOptions(context),
        });
        return stagedPdfPath;
    } catch (error) {
        if (context.signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        return null;
    }
}

async function tryStageCanonicalCropPdf(
    inputPath: string,
    renderDir: string,
    pdfPageOpsBinary: string,
    fractionalPages: ReadonlyArray<{pageNumber: number; plan: IPopplerPageRenderPlan}>,
    context: IOptimizeProgressContext,
): Promise<string | null> {
    if (fractionalPages.length === 0) {
        return null;
    }
    const mutationsPath = join(renderDir, 'canonical-crop-mutations.json');
    const stagedPdfPath = join(renderDir, 'canonical-crop-input.pdf');
    await writeFile(
        mutationsPath,
        JSON.stringify(
            buildCanonicalCropSaveMutationsPayload(
                fractionalPages.map(({pageNumber, plan}) => ({
                    pageNumber,
                    cropMargins: plan.cropMargins!,
                })),
            ),
        ),
        'utf8',
    );
    try {
        await runNativeToolCommand(
            pdfPageOpsBinary,
            [
                'save-mutations',
                '--input',
                inputPath,
                '--output',
                stagedPdfPath,
                '--mutations-file',
                mutationsPath,
                '--modified-at',
                OPTIMIZE_STAGED_CROP_MODIFIED_AT,
                '--append',
            ],
            {
                timeoutMs: PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
                commandLabel: 'evb-pdf-page-ops(optimize-canonical-crop)',
                ...signalOptions(context),
            },
        );
        return stagedPdfPath;
    } catch (error) {
        if (context.signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        return null;
    } finally {
        await rm(mutationsPath, {force: true}).catch(() => undefined);
    }
}

/** Width and height in pixels from the header pdftoppm writes. */
async function readNetpbmDimensions(path: string) {
    const handle = await open(path, 'r');
    let header: string;
    try {
        const buffer = Buffer.alloc(NETPBM_HEADER_BYTES);
        const {bytesRead} = await handle.read(buffer, 0, buffer.byteLength, 0);
        header = buffer.toString('latin1', 0, bytesRead);
    } finally {
        await handle.close();
    }
    const fields = header.replace(/#[^\n]*\n/gu, ' ').match(/^P[56]\s+(\d+)\s+(\d+)\s+255\s/u);
    const width = Number(fields?.[1]);
    const height = Number(fields?.[2]);
    if (!(width > 0 && height > 0)) {
        throw new Error(`Rendered page is not an 8-bit Netpbm image: ${path}`);
    }
    return {
        width,
        height,
    };
}

async function renderPdfRange(
    inputPath: string,
    renderDir: string,
    rangePageSizes: readonly IPdfPageSize[],
    pdfPageOpsBinary: string,
    preset: IPdfRasterOptimizePreset,
    context: IOptimizeProgressContext,
    onPageRendered: (pageNumber: number) => void,
): Promise<IRenderedOptimizePage[]> {
    const paths = getPdfNativeToolPaths();
    const popplerEnv = buildPopplerEnv(paths);
    const grayscale = preset.encoding.kind === 'black-and-white' || preset.encoding.grayscale;
    const expectedCount = rangePageSizes.length;
    if (expectedCount === 0) {
        return [];
    }

    const plannedPages = rangePageSizes.map((pageSize) => ({
        pageNumber: pageSize.pageNumber,
        plan: resolvePopplerPageRenderPlan(pageSize, preset.dpi),
    }));
    const stagedRotationPdfPath = await tryStageCanonicalRotationPdf(
        inputPath,
        renderDir,
        plannedPages,
        paths.pdfinfo,
        popplerEnv,
        context,
    );
    const effectiveInputPath = stagedRotationPdfPath ?? inputPath;
    const stagedCropPdfPath = await tryStageCanonicalCropPdf(
        effectiveInputPath,
        renderDir,
        pdfPageOpsBinary,
        plannedPages.filter(({plan}) => plan.kind === 'fractional-crop'),
        context,
    );
    const batches = groupConsecutivePopplerRenderPlans(
        plannedPages.map(({pageNumber, plan}) => {
            const useStagedCropBox = plan.kind === 'fractional-crop' && stagedCropPdfPath !== null;
            const sourcePath = useStagedCropBox ? stagedCropPdfPath : effectiveInputPath;
            const renderArgs = buildPopplerPageRenderArgs(plan, {useStagedCropBox});
            return {
                pageNumber,
                batchKey: `${sourcePath}\u0000${renderArgs.join('\u0000')}`,
                page: {
                    sourcePath,
                    renderArgs,
                    plan,
                },
            };
        }),
    );

    const renderedPages: IRenderedOptimizePage[] = [];
    for (const [partIndex, batch] of batches.entries()) {
        const firstPage = batch[0]!.pageNumber;
        const lastPage = batch.at(-1)!.pageNumber;
        const {sourcePath, renderArgs} = batch[0]!.page;
        const prefixBaseName = `part-${String(partIndex).padStart(4, '0')}-page`;
        const commandOptions: Parameters<typeof runNativeToolCommand>[2] = {
            timeoutMs: PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
            commandLabel: 'pdftoppm(pdf-optimize)',
            // pdftoppm renders a whole page range before it returns; its page
            // lines move the first stage of a large chunk while it runs.
            onStderr: createPdftoppmPageProgress(onPageRendered),
            ...signalOptions(context),
        };
        if (popplerEnv !== undefined) {
            commandOptions.env = popplerEnv;
        }

        // The page's view, as a viewer shows it. Annotations stay live on the
        // page, so they are not painted into its image too.
        const args = [
            '-q',
            '-progress',
            '-hide-annotations',
            ...renderArgs,
            ...(grayscale ? ['-gray'] : []),
            '-f',
            String(firstPage),
            '-l',
            String(lastPage),
            sourcePath,
            join(renderDir, prefixBaseName),
        ];
        await runNativeToolCommand(paths.pdftoppm, args, commandOptions);

        const partFiles = await collectRenderedPages(renderDir, prefixBaseName);
        if (partFiles.length !== batch.length) {
            throw new Error(`PDF optimization rendered ${partFiles.length} pages, expected ${batch.length}`);
        }
        const planByPage = new Map(batch.map((entry) => [entry.pageNumber, entry.page.plan]));
        for (const file of partFiles) {
            const plan = planByPage.get(file.pageNumber);
            if (plan === undefined) {
                throw new Error(`PDF optimization rendered unexpected page ${file.pageNumber}`);
            }
            renderedPages.push({
                pageNumber: file.pageNumber,
                path: file.path,
                plan,
            });
        }
    }

    renderedPages.sort((left, right) => left.pageNumber - right.pageNumber);
    if (renderedPages.length !== expectedCount) {
        throw new Error(`PDF optimization rendered ${renderedPages.length} pages, expected ${expectedCount}`);
    }
    return renderedPages;
}

async function writeChunkManifest(renderedPages: readonly IRenderedOptimizePage[], manifestPath: string, preset: IPdfRasterOptimizePreset) {
    const lines: string[] = [];
    for (const renderedPage of renderedPages) {
        await readNetpbmDimensions(renderedPage.path);
        const pageSize = [renderedPage.plan.widthPts.toFixed(6), renderedPage.plan.heightPts.toFixed(6)];
        lines.push(
            preset.encoding.kind === 'black-and-white'
                ? ['image-bw', ...pageSize, renderedPage.path].join('\t')
                : ['image-jpeg', ...pageSize, String(preset.encoding.quality), renderedPage.path].join('\t'),
        );
    }
    await writeFile(manifestPath, `${lines.join('\n')}\n`, 'utf8');
}

async function assembleRenderedChunk(
    renderedPages: readonly IRenderedOptimizePage[],
    renderDir: string,
    chunkPath: string,
    rangeLastPage: number,
    pageCount: number,
    preset: IPdfRasterOptimizePreset,
    context: IOptimizeProgressContext,
) {
    const manifestPath = join(renderDir, 'pages.tsv');
    await writeChunkManifest(renderedPages, manifestPath, preset);
    // Chunks stay files until the pages are placed, so they are not held to
    // the cap on bytes returned into memory.
    const ok = await writePdfWithNativeImageCombineManifest(manifestPath, chunkPath, {
        maxPages: renderedPages.length,
        outputMode: 'file-backed',
        onProgress: (progress) =>
            emitProgress(
                context,
                'assembling',
                progress.processed > 0 ? (renderedPages[progress.processed - 1]?.pageNumber ?? rangeLastPage) : 0,
                pageCount,
            ),
        ...(context.signal ? {signal: context.signal} : {}),
    });
    if (!ok) {
        throw new Error('Native PDF image assembler failed to write the re-encoded pages');
    }

    await assertNonEmptyPdfOutput(chunkPath, 'Optimizing scanned PDF chunk');
}

function getRasterPreset(preset: TPdfOptimizePreset): IPdfRasterOptimizePreset {
    if (preset === 'lossless') {
        throw new Error('Lossless PDF optimization preset does not have raster settings');
    }
    return RASTER_PRESETS[preset];
}

/** Rewrites the candidate's structure and checks it; publishing is the caller's. */
async function finishCandidate(tempPath: string, context: IOptimizeProgressContext, pageCount: number) {
    emitProgress(context, 'optimizing', pageCount, pageCount);
    await optimizePdfForSave(tempPath, {
        force: true,
        skipSemanticPreflight: true,
        label: 'qpdf(pdf-optimize-final)',
        ...signalOptions(context),
    });

    emitProgress(context, 'validating', pageCount, pageCount);
    return validatePdfFile(tempPath, signalOptions(context));
}

async function optimizeLosslessCopy(
    inputPath: string,
    tempOutputPath: string,
    context: IOptimizeProgressContext,
): Promise<IOptimizedCandidate> {
    emitProgress(context, 'preparing', 0, 1);
    await copyNewWorkingFile(inputPath, tempOutputPath);
    return {
        validation: await finishCandidate(tempOutputPath, context, 1),
        optimizedPages: 0,
    };
}

async function optimizeRasterCopy(
    inputPath: string,
    tempOutputPath: string,
    pageCount: number,
    preset: IPdfRasterOptimizePreset,
    context: IOptimizeProgressContext,
): Promise<IOptimizedCandidate> {
    const replacements: IReplacementPage[] = [];
    context.pages = {
        total: pageCount,
        rendered: 0,
        assembled: 0,
    };
    emitProgress(context, 'rendering', 0, pageCount);
    return usingManagedScratchScope('pdfExport-scope-', getAppTempDir(), async (tempDir) => {
        const pdfPageOpsBinary = resolveNativePageOpsPath();
        if (!pdfPageOpsBinary) {
            throw new Error('evb-pdf-page-ops is unavailable for PDF optimization');
        }
        const pageSizeStore = createPdfPageSizeStore(inputPath, {
            pdfPageOpsBinary,
            tempDir,
            nativeMetadataOnly: true,
            ...signalOptions(context),
        });
        try {
            let classifiedUpTo = 0;
            let eligibleInWindow = new Set<number>();
            for (const range of createPageRanges(pageCount)) {
                context.signal?.throwIfAborted();
                if (range.firstPage > classifiedUpTo) {
                    const windowEnd = Math.min(
                        pageCount,
                        Math.max(range.lastPage, range.firstPage + PDF_OPTIMIZE_CLASSIFY_WINDOW_PAGES - 1),
                    );
                    eligibleInWindow = await classifyPageImages(inputPath, tempDir, range.firstPage, windowEnd, signalOptions(context));
                    classifiedUpTo = windowEnd;
                }
                let eligibleInRangeCount = 0;
                for (let pageNumber = range.firstPage; pageNumber <= range.lastPage; pageNumber += 1) {
                    if (eligibleInWindow.has(pageNumber)) {
                        eligibleInRangeCount += 1;
                    }
                }
                if (eligibleInRangeCount === 0) {
                    emitProgress(context, 'rendering', range.lastPage, pageCount);
                    emitProgress(context, 'assembling', range.lastPage, pageCount);
                    continue;
                }
                const chunkPath = join(tempDir, `chunk-${String(range.firstPage).padStart(6, '0')}.pdf`);
                const rangePageSizes = (await pageSizeStore.readRange(range.firstPage, range.lastPage + 1)).filter((page) =>
                    eligibleInWindow.has(page.pageNumber),
                );
                if (rangePageSizes.length !== eligibleInRangeCount) {
                    throw new Error(`PDF optimization received ${rangePageSizes.length} page sizes, expected ${eligibleInRangeCount}`);
                }
                await usingManagedScratchScope('pdfExport-', tempDir, async (renderDir) => {
                    // Ranges run in order from page 1 and emit each eligible
                    // page's number as it finishes, advancing across skipped pages.
                    const renderedPages = await renderPdfRange(
                        inputPath,
                        renderDir,
                        rangePageSizes,
                        pdfPageOpsBinary,
                        preset,
                        context,
                        (pageNumber) => emitProgress(context, 'rendering', pageNumber, pageCount),
                    );
                    emitProgress(context, 'rendering', range.lastPage, pageCount);
                    await assembleRenderedChunk(renderedPages, renderDir, chunkPath, range.lastPage, pageCount, preset, context);
                    emitProgress(context, 'assembling', range.lastPage, pageCount);
                    for (const [index, renderedPage] of renderedPages.entries()) {
                        replacements.push({
                            pageNumber: renderedPage.pageNumber,
                            replacement: chunkPath,
                            replacementPageNumber: index + 1,
                        });
                    }
                });
            }
        } finally {
            await pageSizeStore.close();
        }

        emitProgress(context, 'compressingImages', pageCount, pageCount);
        const replacedPath = join(tempDir, 'replaced-pages.pdf');
        const replacedPages =
            replacements.length > 0
                ? await replacePageImages(
                      {
                          input: inputPath,
                          output: replacedPath,
                          scratchDir: tempDir,
                      },
                      replacements,
                      signalOptions(context),
                  )
                : [];
        const imageSourcePath = replacedPages.length > 0 ? replacedPath : inputPath;
        const imagePages = await recompressImages(
            {
                input: imageSourcePath,
                output: tempOutputPath,
                scratchDir: tempDir,
            },
            replacedPages,
            preset.images,
            signalOptions(context),
        );
        if (imagePages.length === 0) {
            await copyNewWorkingFile(imageSourcePath, tempOutputPath);
        }
        return {
            validation: await finishCandidate(tempOutputPath, context, pageCount),
            optimizedPages: new Set([...replacedPages, ...imagePages]).size,
        };
    });
}

/**
 * Rewriting a signed, encrypted, PDF/A or XFA document breaks what makes it
 * one, so Optimize refuses it before any work, as Save As skips it. A failed
 * analysis proves nothing and refuses too.
 */
async function assertPdfOptimizationEligible(inputPath: string, signal: AbortSignal | undefined) {
    const skipReason = getPdfLosslessOptimizationSkipReason(await analyzePdfConformanceFile(inputPath, signal ? {signal} : {}));
    if (skipReason) {
        throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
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
    const normalizedOptions = normalizePdfOptimizeOptions(options);
    const context: IOptimizeProgressContext = {
        ...(optimizeOptions.cancelGroup ? {cancelGroup: optimizeOptions.cancelGroup} : {}),
        requestId: optimizeOptions.requestId,
        preset: normalizedOptions.preset,
        ...(optimizeOptions.signal ? {signal: optimizeOptions.signal} : {}),
        ...(optimizeOptions.onProgress ? {emit: optimizeOptions.onProgress} : {}),
    };
    const originalBytes = (await stat(inputPath)).size;
    await assertPdfOptimizationEligible(inputPath, optimizeOptions.signal);
    const pageCount = normalizedOptions.preset === 'lossless' ? null : await getPdfPageCount(inputPath, signalOptions(context));
    const tempOutputPath = makeSiblingTempPath(outputPath);
    const result = {
        preset: normalizedOptions.preset,
        originalBytes,
        pageCount,
    };

    try {
        const candidate =
            pageCount === null
                ? await optimizeLosslessCopy(inputPath, tempOutputPath, context)
                : await optimizeRasterCopy(inputPath, tempOutputPath, pageCount, getRasterPreset(normalizedOptions.preset), context);
        if (!candidate.validation.isValid) {
            return {
                ...result,
                outcome: 'invalid',
                path: null,
                validation: candidate.validation,
                optimizedBytes: null,
                optimizedPages: candidate.optimizedPages,
            };
        }
        const optimizedBytes = (await stat(tempOutputPath)).size;
        if (optimizedBytes >= originalBytes) {
            emitProgress(context, 'complete', 1, 1);
            return {
                ...result,
                outcome: 'not-smaller',
                path: null,
                validation: candidate.validation,
                optimizedBytes,
                optimizedPages: candidate.optimizedPages,
            };
        }

        await atomicReplace(tempOutputPath, outputPath, {
            assertDestinationCurrent: () => assertDestinationWritable(outputPath),
        });
        emitProgress(context, 'complete', 1, 1);
        return {
            ...result,
            outcome: 'saved',
            path: requireDocumentRef(outputPath),
            validation: candidate.validation,
            optimizedBytes,
            optimizedPages: candidate.optimizedPages,
        };
    } finally {
        await rm(tempOutputPath, {force: true}).catch(() => undefined);
    }
}
