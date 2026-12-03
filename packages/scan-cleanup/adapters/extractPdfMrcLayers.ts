import {randomUUID} from 'node:crypto';
import {chmod, lstat, mkdtemp, readdir, rename, rm, stat} from 'node:fs/promises';
import {basename, dirname, join, resolve as resolvePath} from 'node:path';
import type {IPdfMrcLayers, TScanCleanupCombineImagesToPdf, TScanCleanupLog, TScanCleanupRunCommand} from '@evb/scan-cleanup/core/types';
import {getErrorMessage} from '@contracts/getErrorMessage';
import {isAbortError} from '@contracts/isAbortError';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import {isRecord} from '@contracts/runtimeGuards';
import {readPpmDimensions} from '@evb/scan-cleanup/core/rasterLayerDimensions';
import {mapScanCleanupRasterPages} from '@evb/scan-cleanup/core/resolveRasterHandoff';
import {
    decodeInspectedScanCleanupDocument,
    resolveDefaultPdfPageOpsWasmPath,
    type IInspectedScanCleanupPage,
} from '@evb/scan-cleanup/core/sourceDpiDetection';

// The listing ceiling covers metadata probes, which read structure and decode no
// image; the extraction ceiling matches the whole-document ceiling the rest of
// the package uses, so a legitimately slow large book still finishes.
const MRC_LISTING_TIMEOUT_MS = 2 * 60 * 1000;
const MRC_EXTRACTION_TIMEOUT_MS = 10 * 60 * 1000;
const MRC_EXTRACTION_BATCH_PAGE_LIMIT = 16;
const MRC_EXTRACTION_BATCH_SPAN_LIMIT = 24;

type TPdfMrcMaskDecode = IPdfMrcLayers['selectionMaskDecode'];

export interface IPdfMrcLayerTarget {
    backgroundOutputPath: string;
    foregroundOutputPath: string;
    pageNumber: number;
    selectionMaskOutputPath: string;
}

interface II1MrcRow {
    actualGenerationNumber: number;
    actualObjectNumber: number;
    bitsPerComponent: number;
    decodePolarity?: 'default' | 'inverted' | 'other';
    dpi: number;
    encoding: string;
    filters: string[];
    generationNumber: number;
    hasJbig2Globals: boolean;
    height: number;
    imageNumber: number;
    objectNumber: number;
    pageNumber: number;
    placement: [number, number, number, number, number, number];
    streamLength?: number;
    type: string;
    width: number;
}

interface IPdfMrcRowSelection {
    background: II1MrcRow;
    foreground: II1MrcRow;
    selection: II1MrcRow;
}

function selectPdfMrcRows(rows: readonly II1MrcRow[]): IPdfMrcRowSelection | null {
    const candidateIndex = rows.reduce((best, row, index) => {
        if (row.type !== 'smask' || row.bitsPerComponent !== 1) {
            return best;
        }
        if (best < 0) {
            return index;
        }
        const bestRow = rows[best]!;
        return row.width * row.height > bestRow.width * bestRow.height ? index : best;
    }, -1);
    if (candidateIndex < 0) {
        return null;
    }
    const selection = rows[candidateIndex]!;
    const foreground = rows[candidateIndex - 1];
    if (
        foreground === undefined ||
        foreground.type !== 'image' ||
        foreground.width !== selection.width ||
        foreground.height !== selection.height
    ) {
        return null;
    }
    const selectionAspect = selection.width / selection.height;
    const background = rows
        .filter(
            (row) =>
                row.imageNumber !== foreground.imageNumber &&
                row.type === 'image' &&
                row.bitsPerComponent > 1 &&
                row.dpi <= selection.dpi &&
                Math.abs(row.width / row.height / selectionAspect - 1) <= 0.02,
        )
        .sort((left, right) => right.width * right.height - left.width * left.height)[0];
    return background === undefined
        ? null
        : {
              background,
              foreground,
              selection,
          };
}

function chunkMrcTargets(targets: readonly IPdfMrcLayerTarget[]) {
    const chunks: IPdfMrcLayerTarget[][] = [];
    for (const target of [...targets].sort((left, right) => left.pageNumber - right.pageNumber)) {
        const chunk = chunks.at(-1);
        if (
            chunk === undefined ||
            chunk.length >= MRC_EXTRACTION_BATCH_PAGE_LIMIT ||
            target.pageNumber - chunk[0]!.pageNumber >= MRC_EXTRACTION_BATCH_SPAN_LIMIT
        ) {
            chunks.push([target]);
        } else {
            chunk.push(target);
        }
    }
    return chunks;
}

async function readableFileWithExactSize(path: string, expectedSize?: number) {
    try {
        const value = await lstat(path);
        if (!value.isFile() || value.isSymbolicLink() || value.size <= 0) {
            return false;
        }
        return expectedSize === undefined ? true : value.size === expectedSize;
    } catch {
        return false;
    }
}

function toI1MrcRows(page: IInspectedScanCleanupPage): II1MrcRow[] {
    const rows: II1MrcRow[] = [];
    for (const use of page.rasterUses) {
        const dpi = Math.min(use.xPpi, use.yPpi);
        if (
            use.widthPx <= 0 ||
            use.heightPx <= 0 ||
            use.bitsPerComponent <= 0 ||
            use.objectNumber <= 0 ||
            !Number.isFinite(dpi) ||
            dpi <= 0
        ) {
            continue;
        }
        rows.push({
            pageNumber: page.pageNumber,
            imageNumber: use.imageOrdinal,
            type: use.kind,
            width: use.widthPx,
            height: use.heightPx,
            bitsPerComponent: use.bitsPerComponent,
            encoding: use.encoding,
            generationNumber: use.generationNumber,
            objectNumber: use.objectNumber,
            actualObjectNumber: use.actualObjectNumber,
            actualGenerationNumber: use.actualGenerationNumber,
            filters: use.filters,
            ...(use.decodePolarity === undefined ? {} : {decodePolarity: use.decodePolarity}),
            hasJbig2Globals: use.hasJbig2Globals,
            ...(use.streamLength === undefined ? {} : {streamLength: use.streamLength}),
            placement: use.placement,
            dpi,
        });
    }
    return rows;
}

function isAdmittedStraightI2Selection(selection: IPdfMrcRowSelection): selection is IPdfMrcRowSelection & {
    background: II1MrcRow & {streamLength: number};
    foreground: II1MrcRow & {streamLength: number};
    selection: II1MrcRow & {decodePolarity: TPdfMrcMaskDecode; streamLength: number};
} {
    const isStraightJpx = (row: II1MrcRow) =>
        row.encoding === 'jpx' &&
        row.filters.length === 1 &&
        row.filters[0] === 'JPXDecode' &&
        row.actualObjectNumber > 0 &&
        row.streamLength !== undefined &&
        row.streamLength > 0;
    const isStraightJbig2Mask = (row: II1MrcRow) =>
        row.encoding === 'jbig2' &&
        row.filters.length === 1 &&
        row.filters[0] === 'JBIG2Decode' &&
        row.bitsPerComponent === 1 &&
        !row.hasJbig2Globals &&
        (row.decodePolarity === 'default' || row.decodePolarity === 'inverted') &&
        row.actualObjectNumber > 0 &&
        row.objectNumber === selection.foreground.objectNumber &&
        row.generationNumber === selection.foreground.generationNumber &&
        row.streamLength !== undefined &&
        row.streamLength > 0;
    return isStraightJpx(selection.background) && isStraightJpx(selection.foreground) && isStraightJbig2Mask(selection.selection);
}

function parseOptionalJson(stdout: string): unknown {
    const trimmed = stdout.trim();
    if (trimmed.length === 0) {
        return null;
    }
    return JSON.parse(trimmed) as unknown;
}

/**
 * Extracts reusable MRC layers in batches using range-backed I1 inventory
 * (`inspect-scan-cleanup-pdf`), I2 bounded raw stream copying
 * (`extract-mrc-layer`), and Op 47 exact 72-DPI background decoding
 * (`render-scan-cleanup-raster`).
 *
 * Pages with incomplete inventory, non-admitted filter/decode cohorts, or
 * `/JBIG2Globals` (`unsupported: jbig2-globals`) are cleanly skipped so the
 * caller reconstructs the whole page through the raster route with the
 * original PDF and its globals intact (never writing an orphan `.jb2e`).
 */
export async function extractPdfMrcLayersBatch(input: {
    pdfPath: string;
    targets: readonly IPdfMrcLayerTarget[];
    pdfPageOpsBinary?: string | null;
    pdfImageCombineBinary: string;
    combineImagesToPdf?: TScanCleanupCombineImagesToPdf;
    runCommand: TScanCleanupRunCommand;
    log: TScanCleanupLog;
    rasterConcurrency: number;
    signal?: AbortSignal;
    onProgress?: (completedPages: number, totalPages: number) => void;
}) {
    const extracted = new Map<number, IPdfMrcLayers>();
    const pageOpsBinary = input.pdfPageOpsBinary !== undefined ? (input.pdfPageOpsBinary ?? undefined) : resolveDefaultPdfPageOpsWasmPath();
    if (pageOpsBinary === undefined || input.targets.length === 0) {
        return extracted;
    }
    const commandOptions = {
        log: input.log,
        timeoutMs: MRC_EXTRACTION_TIMEOUT_MS,
        ...(input.signal === undefined ? {} : {signal: input.signal}),
    };
    let completedPages = 0;
    const failures: Array<{
        error: unknown;
        pages: number[];
    }> = [];
    const completePages = (count: number) => {
        completedPages += count;
        input.onProgress?.(completedPages, input.targets.length);
    };

    const commitExtractedCandidates = async (
        available: ReadonlyArray<{
            target: IPdfMrcLayerTarget;
            selection: IPdfMrcRowSelection;
            selectionMaskDecode: TPdfMrcMaskDecode;
            backgroundPath: string;
            foregroundPath: string;
            selectionPath: string;
        }>,
        backgroundPdfPath: string,
        decodedPrefix: string,
        firstPage: number,
        lastPage: number,
    ) => {
        if (available.length === 0) {
            return;
        }
        const wrapLabel = `evb-pdf-image-combine(MRC-backgrounds,pages=${String(firstPage)}-${String(lastPage)})`;
        if (input.combineImagesToPdf !== undefined) {
            await input.combineImagesToPdf({
                inputPaths: available.map((candidate) => candidate.backgroundPath),
                outputPath: backgroundPdfPath,
                dpi: 72,
                timeoutMs: MRC_EXTRACTION_TIMEOUT_MS,
                ...(input.signal === undefined ? {} : {signal: input.signal}),
                commandLabel: wrapLabel,
            });
        } else {
            if (input.pdfImageCombineBinary.toLowerCase().endsWith('.wasm')) {
                throw new Error(`Host WASM MRC background wrap requires combineImagesToPdf callback for ${input.pdfImageCombineBinary}`);
            }
            await input.runCommand(
                input.pdfImageCombineBinary,
                ['--output', backgroundPdfPath, '--dpi', '72', '--', ...available.map((candidate) => candidate.backgroundPath)],
                {
                    ...commandOptions,
                    commandLabel: wrapLabel,
                },
            );
        }

        const admitted: Array<{
            candidate: (typeof available)[number];
            decodedBackgroundPath: string;
        }> = [];
        for (const [index, candidate] of available.entries()) {
            input.signal?.throwIfAborted();
            const wrapperPageNumber = index + 1;
            const expectedWidth = candidate.selection.background.width;
            const expectedHeight = candidate.selection.background.height;
            const decodedPath = `${decodedPrefix}-${String(wrapperPageNumber)}.ppm`;
            let exactMatch = false;
            try {
                const op47Result = await input.runCommand(
                    pageOpsBinary,
                    [
                        'render-scan-cleanup-raster',
                        '--input',
                        backgroundPdfPath,
                        '--output',
                        decodedPath,
                        '--request-json',
                        JSON.stringify({
                            pageNumber: wrapperPageNumber,
                            dpi: 72,
                            renderBox: 'cropBox',
                            includeAnnotations: false,
                            maxPixels: Math.max(1, expectedWidth * expectedHeight),
                        }),
                    ],
                    {
                        ...commandOptions,
                        commandLabel: `evb-pdf-page-ops(MRC-background-op47,page=${String(candidate.target.pageNumber)})`,
                        maxStdoutBytes: 64 * 1024,
                        rejectOnStdoutTruncation: true,
                    },
                );
                const parsed = JSON.parse(op47Result.stdout) as unknown;
                if (
                    isRecord(parsed) &&
                    parsed.status === 'rendered' &&
                    parsed.format === 'ppm' &&
                    parsed.compatibility === 'exact' &&
                    parsed.width === expectedWidth &&
                    parsed.height === expectedHeight &&
                    typeof parsed.byteLength === 'number'
                ) {
                    const [ppmStat, ppmDims] = await Promise.all([stat(decodedPath), readPpmDimensions(decodedPath)]);
                    if (ppmStat.size === parsed.byteLength && ppmDims.width === expectedWidth && ppmDims.height === expectedHeight) {
                        exactMatch = true;
                    }
                }
            } catch (op47Error) {
                if (getUnprovenNativeTerminationDetail(op47Error) !== undefined || input.signal?.aborted || isAbortError(op47Error)) {
                    throw op47Error;
                }
                input.log(
                    'debug',
                    `Op 47 declined 72-DPI MRC background for page ${String(candidate.target.pageNumber)} ` +
                        `(${getErrorMessage(op47Error)}); page will use whole-page reconstruction`,
                );
            }
            if (exactMatch) {
                admitted.push({candidate, decodedBackgroundPath: decodedPath});
            } else {
                await Promise.all([
                    rm(decodedPath, {force: true}).catch(() => undefined),
                    rm(candidate.foregroundPath, {force: true}).catch(() => undefined),
                    rm(candidate.selectionPath, {force: true}).catch(() => undefined),
                ]);
                input.log(
                    'debug',
                    `Declined MRC layer tuple for page ${String(candidate.target.pageNumber)} before commit: ` +
                        'Op 47 did not return compatibility=exact with matching source dimensions',
                );
            }
        }
        for (const {candidate, decodedBackgroundPath} of admitted) {
            await Promise.all([
                rename(decodedBackgroundPath, candidate.target.backgroundOutputPath),
                // The high-resolution JPX foreground is already the source's
                // compact, quality-bearing layer. Keep it byte-for-byte and
                // clean only the low-resolution paper layer.
                rename(candidate.foregroundPath, candidate.target.foregroundOutputPath),
                rename(candidate.selectionPath, candidate.target.selectionMaskOutputPath),
            ]);
            extracted.set(candidate.target.pageNumber, {
                backgroundDpi: candidate.selection.background.dpi,
                backgroundPath: candidate.target.backgroundOutputPath,
                foregroundDpi: candidate.selection.foreground.dpi,
                foregroundHeight: candidate.selection.foreground.height,
                foregroundPath: candidate.target.foregroundOutputPath,
                foregroundWidth: candidate.selection.foreground.width,
                selectionMaskDecode: candidate.selectionMaskDecode,
                selectionMaskPath: candidate.target.selectionMaskOutputPath,
            });
        }
    };

    await mapScanCleanupRasterPages(chunkMrcTargets(input.targets), input.rasterConcurrency, async (targets, chunkIndex) => {
        try {
            input.signal?.throwIfAborted();
            const firstPage = targets[0]!.pageNumber;
            const lastPage = targets.at(-1)!.pageNumber;
            const outputDirectory = dirname(targets[0]!.selectionMaskOutputPath);
            if (
                targets.some(
                    (target) =>
                        dirname(target.backgroundOutputPath) !== outputDirectory ||
                        dirname(target.foregroundOutputPath) !== outputDirectory ||
                        dirname(target.selectionMaskOutputPath) !== outputDirectory,
                )
            ) {
                throw new Error('PDF MRC batch outputs must share one scratch directory');
            }
            const batchName = `.mrc-batch-${String(chunkIndex)}-${String(firstPage)}-${String(lastPage)}`;
            const i2PrefixName = `${batchName}-i2-`;
            const backgroundPdfPath = join(outputDirectory, `${batchName}-backgrounds.pdf`);
            const decodedPrefixName = `${batchName}-background`;
            const decodedPrefix = join(outputDirectory, decodedPrefixName);
            let terminationUnproven = false;
            try {
                const pageListCsv = targets.map((target) => String(target.pageNumber)).join(',');
                const inspectedRaw = await input.runCommand(
                    pageOpsBinary,
                    ['inspect-scan-cleanup-pdf', '--input', input.pdfPath, '--pages', pageListCsv],
                    {
                        ...commandOptions,
                        commandLabel: `evb-pdf-page-ops(MRC-batch-list,pages=${String(firstPage)}-${String(lastPage)})`,
                        timeoutMs: MRC_LISTING_TIMEOUT_MS,
                        maxStdoutBytes: 32 * 1024 * 1024,
                        rejectOnStdoutTruncation: true,
                    },
                );
                const inspected = decodeInspectedScanCleanupDocument(JSON.parse(inspectedRaw.stdout) as unknown);
                const pageByNumber = new Map(inspected.pages.map((page) => [page.pageNumber, page]));
                const available = [];
                for (const target of targets) {
                    input.signal?.throwIfAborted();
                    const page = pageByNumber.get(target.pageNumber);
                    if (page === undefined || !page.rasterInventoryComplete) {
                        continue;
                    }
                    const selection = selectPdfMrcRows(toI1MrcRows(page));
                    if (selection === null || !isAdmittedStraightI2Selection(selection)) {
                        continue;
                    }
                    const bgPath = join(outputDirectory, `${i2PrefixName}${String(target.pageNumber)}-bg.jp2`);
                    const fgPath = join(outputDirectory, `${i2PrefixName}${String(target.pageNumber)}-fg.jp2`);
                    const maskPath = join(outputDirectory, `${i2PrefixName}${String(target.pageNumber)}-mask.jb2e`);
                    const extractLayer = async (
                        role: 'background' | 'foreground' | 'selectionMask',
                        outputPath: string,
                        row: II1MrcRow & {streamLength: number},
                        extra: Record<string, unknown> = {},
                    ): Promise<{supported: true} | {supported: false; reason: string}> => {
                        const descriptor = {
                            pageNumber: target.pageNumber,
                            role,
                            objectNumber: row.actualObjectNumber,
                            generationNumber: row.actualGenerationNumber,
                            expectedFilter: role === 'selectionMask' ? 'JBIG2Decode' : 'JPXDecode',
                            expectedWidthPx: row.width,
                            expectedHeightPx: row.height,
                            expectedBitsPerComponent: row.bitsPerComponent,
                            expectedStreamLength: row.streamLength,
                            expectedPlacement: row.placement,
                            ...extra,
                        };
                        const layerResult = await input.runCommand(
                            pageOpsBinary,
                            [
                                'extract-mrc-layer',
                                '--input',
                                input.pdfPath,
                                '--output',
                                outputPath,
                                '--request-json',
                                JSON.stringify(descriptor),
                            ],
                            {
                                ...commandOptions,
                                commandLabel: `evb-pdf-page-ops(MRC-extract-${role},page=${String(target.pageNumber)})`,
                                maxStdoutBytes: 64 * 1024,
                                rejectOnStdoutTruncation: true,
                            },
                        );
                        const parsed = parseOptionalJson(layerResult.stdout);
                        if (isRecord(parsed) && parsed.status === 'unsupported') {
                            return {
                                supported: false,
                                reason: typeof parsed.reason === 'string' ? parsed.reason : 'unsupported',
                            };
                        }
                        return {supported: true};
                    };
                    try {
                        // Extract selectionMask first so D24 (`unsupported: jbig2-globals`)
                        // discards the page before any `.jb2e` or sibling candidate is written.
                        const maskOutcome = await extractLayer('selectionMask', maskPath, selection.selection, {
                            parentObjectNumber: selection.foreground.objectNumber,
                            parentGenerationNumber: selection.foreground.generationNumber,
                            expectedDecodePolarity: selection.selection.decodePolarity,
                        });
                        if (!maskOutcome.supported) {
                            await rm(maskPath, {force: true}).catch(() => undefined);
                            input.log(
                                'debug',
                                `I2 MRC extraction declined page ${String(target.pageNumber)} (${maskOutcome.reason}); ` +
                                    'using whole-page reconstruction',
                            );
                            continue;
                        }
                        const bgOutcome = await extractLayer('background', bgPath, selection.background);
                        if (!bgOutcome.supported) {
                            await Promise.all([rm(bgPath, {force: true}), rm(maskPath, {force: true})]);
                            input.log(
                                'debug',
                                `I2 MRC extraction declined page ${String(target.pageNumber)} (${bgOutcome.reason}); ` +
                                    'using whole-page reconstruction',
                            );
                            continue;
                        }
                        const fgOutcome = await extractLayer('foreground', fgPath, selection.foreground);
                        if (!fgOutcome.supported) {
                            await Promise.all([rm(bgPath, {force: true}), rm(fgPath, {force: true}), rm(maskPath, {force: true})]);
                            input.log(
                                'debug',
                                `I2 MRC extraction declined page ${String(target.pageNumber)} (${fgOutcome.reason}); ` +
                                    'using whole-page reconstruction',
                            );
                            continue;
                        }
                        if (
                            (await readableFileWithExactSize(bgPath, selection.background.streamLength)) &&
                            (await readableFileWithExactSize(fgPath, selection.foreground.streamLength)) &&
                            (await readableFileWithExactSize(maskPath, selection.selection.streamLength))
                        ) {
                            available.push({
                                target,
                                selection,
                                selectionMaskDecode: selection.selection.decodePolarity,
                                backgroundPath: bgPath,
                                foregroundPath: fgPath,
                                selectionPath: maskPath,
                            });
                        } else {
                            await Promise.all([rm(bgPath, {force: true}), rm(fgPath, {force: true}), rm(maskPath, {force: true})]);
                        }
                    } catch (extractError) {
                        const extractTerminationUnproven = getUnprovenNativeTerminationDetail(extractError) !== undefined;
                        if (!extractTerminationUnproven) {
                            await Promise.all([rm(bgPath, {force: true}), rm(fgPath, {force: true}), rm(maskPath, {force: true})]);
                        }
                        if (extractTerminationUnproven || input.signal?.aborted || isAbortError(extractError)) {
                            throw extractError;
                        }
                        input.log(
                            'debug',
                            `I2 raw MRC extraction declined page ${String(target.pageNumber)} (${getErrorMessage(extractError)})`,
                        );
                    }
                }

                await commitExtractedCandidates(available, backgroundPdfPath, decodedPrefix, firstPage, lastPage);
                completePages(targets.length);
            } catch (chunkError) {
                if (getUnprovenNativeTerminationDetail(chunkError) !== undefined) {
                    terminationUnproven = true;
                }
                throw chunkError;
            } finally {
                if (!terminationUnproven) {
                    const siblings = await readdir(outputDirectory).catch(() => []);
                    await Promise.all([
                        rm(backgroundPdfPath, {force: true}),
                        ...siblings
                            .filter((name) => name.startsWith(i2PrefixName) || name.startsWith(`${decodedPrefixName}-`))
                            .map((name) => rm(join(outputDirectory, name), {force: true})),
                    ]);
                }
            }
        } catch (error) {
            // Do not let the mapper reject while sibling native commands
            // are still running. Every chunk first completes its own
            // cleanup. Successful siblings remain reusable; only this
            // chunk falls back to raster reconstruction.
            if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                throw error;
            }
            input.signal?.throwIfAborted();
            if (isAbortError(error)) {
                throw error;
            }
            failures.push({
                error,
                pages: targets.map((target) => target.pageNumber),
            });
            completePages(targets.length);
        }
    });
    for (const failure of failures) {
        input.log(
            'warn',
            `PDF MRC compact reuse skipped for page(s) ${failure.pages.join(', ')}; ` +
                `using raster reconstruction for that chunk (${getErrorMessage(failure.error)})`,
        );
    }
    return extracted;
}

interface IValidatedDecodedMrcLayerReceipt {
    byteLength: number;
    dpi: number;
    heightPx: number;
    partialPath: string;
    sampleCompatibility?: string;
    widthPx: number;
}

function parseDecodedMrcLayerReceipt(raw: unknown, label: string): IValidatedDecodedMrcLayerReceipt {
    if (!isRecord(raw)) {
        throw new Error(`extract-mrc-decoded returned a malformed ${label} receipt`);
    }
    const partialPath = typeof raw.partialPath === 'string' ? raw.partialPath : typeof raw.path === 'string' ? raw.path : '';
    const byteLength = typeof raw.byteLength === 'number' ? raw.byteLength : Number.NaN;
    const dpi = typeof raw.dpi === 'number' ? raw.dpi : Number.NaN;
    const widthPx = typeof raw.widthPx === 'number' ? raw.widthPx : Number.NaN;
    const heightPx = typeof raw.heightPx === 'number' ? raw.heightPx : Number.NaN;
    if (
        partialPath.length === 0 ||
        !Number.isSafeInteger(byteLength) ||
        byteLength <= 0 ||
        !Number.isFinite(dpi) ||
        dpi <= 0 ||
        !Number.isSafeInteger(widthPx) ||
        widthPx <= 0 ||
        !Number.isSafeInteger(heightPx) ||
        heightPx <= 0
    ) {
        throw new Error(`extract-mrc-decoded returned incomplete ${label} receipt metadata`);
    }
    return {
        byteLength,
        dpi,
        heightPx,
        partialPath,
        ...(typeof raw.sampleCompatibility === 'string' ? {sampleCompatibility: raw.sampleCompatibility} : {}),
        widthPx,
    };
}

/**
 * Extracts a single page's decoded MRC preview tuple (background PNG/PPM, raw
 * JP2 foreground, and normalized 8-bit selection mask PNG) through page-ops
 * Operation 48 (`extract-mrc-decoded`, I3).
 *
 * All three verified files are staged inside ONE private temporary directory
 * and published atomically by promoting that single directory (never renaming
 * three files independently into the shared scratch root). On `unsupported`
 * (including `jbig2-globals`), no candidate files are promoted and the caller
 * reconstructs the whole page with the original PDF intact. On K1 unproven
 * termination, the unpromoted staging directory is retained on disk.
 */
export async function extractPdfMrcLayers(input: {
    pdfPath: string;
    pageNumber: number;
    backgroundOutputPath: string;
    foregroundOutputPath: string;
    selectionMaskOutputPath: string;
    pdfPageOpsBinary?: string | null;
    runCommand: TScanCleanupRunCommand;
    log: TScanCleanupLog;
    signal?: AbortSignal;
}): Promise<IPdfMrcLayers | null> {
    const pageOpsBinary = input.pdfPageOpsBinary !== undefined ? (input.pdfPageOpsBinary ?? undefined) : resolveDefaultPdfPageOpsWasmPath();
    if (pageOpsBinary === undefined) {
        return null;
    }
    const outputDirectory = dirname(input.selectionMaskOutputPath);
    if (dirname(input.backgroundOutputPath) !== outputDirectory || dirname(input.foregroundOutputPath) !== outputDirectory) {
        throw new Error('PDF MRC layer outputs must share one scratch directory');
    }
    const backgroundFormat = input.backgroundOutputPath.toLowerCase().endsWith('.ppm') ? 'ppm' : 'png';
    const commandOptions = {
        log: input.log,
        timeoutMs: MRC_EXTRACTION_TIMEOUT_MS,
        ...(input.signal === undefined ? {} : {signal: input.signal}),
    };

    const bgName = basename(input.backgroundOutputPath);
    const fgName = basename(input.foregroundOutputPath);
    const maskName = basename(input.selectionMaskOutputPath);
    if (bgName === fgName || bgName === maskName || fgName === maskName) {
        throw new Error('PDF MRC layer outputs must have three distinct basenames');
    }

    const stagingDir = await mkdtemp(join(outputDirectory, `.mrc-decoded-stage-${String(input.pageNumber)}-`));
    await chmod(stagingDir, 0o700).catch(() => undefined);
    const resolvedStagingDir = resolvePath(stagingDir);
    const stageBgTarget = join(stagingDir, bgName);
    const stageFgTarget = join(stagingDir, fgName);
    const stageMaskTarget = join(stagingDir, maskName);
    const promotedDir = join(outputDirectory, `mrc-decoded-${String(input.pageNumber)}-${randomUUID()}`);

    let promoted = false;
    let terminationUnproven = false;
    try {
        input.signal?.throwIfAborted();
        const result = await input.runCommand(
            pageOpsBinary,
            [
                'extract-mrc-decoded',
                '--input',
                input.pdfPath,
                '--page',
                String(input.pageNumber),
                '--background-output',
                stageBgTarget,
                '--foreground-output',
                stageFgTarget,
                '--selection-mask-output',
                stageMaskTarget,
                '--background-format',
                backgroundFormat,
            ],
            {
                ...commandOptions,
                commandLabel: `evb-pdf-page-ops(MRC-decoded,page=${String(input.pageNumber)})`,
                maxStdoutBytes: 256 * 1024,
                rejectOnStdoutTruncation: true,
            },
        );
        const parsed = JSON.parse(result.stdout) as unknown;
        if (!isRecord(parsed) || typeof parsed.status !== 'string') {
            throw new Error(`extract-mrc-decoded returned a malformed JSON envelope for page ${String(input.pageNumber)}`);
        }
        if (parsed.status === 'unsupported') {
            const reason = typeof parsed.reason === 'string' ? parsed.reason : 'unsupported';
            input.log(
                'debug',
                `I3 decoded MRC extraction declined page ${String(input.pageNumber)} (${reason}); ` + 'using whole-page reconstruction',
            );
            return null;
        }
        if (parsed.status === 'failed') {
            const code = typeof parsed.code === 'string' ? parsed.code : 'failed';
            const message = typeof parsed.message === 'string' ? parsed.message : 'unknown error';
            input.log(
                'debug',
                `I3 decoded MRC extraction failed for page ${String(input.pageNumber)} (${code}: ${message}); ` +
                    'using whole-page reconstruction',
            );
            return null;
        }
        if (parsed.status !== 'extracted') {
            throw new Error(`extract-mrc-decoded returned unexpected status "${parsed.status}" for page ${String(input.pageNumber)}`);
        }

        const background = parseDecodedMrcLayerReceipt(parsed.background, 'background');
        const foreground = parseDecodedMrcLayerReceipt(parsed.foreground, 'foreground');
        const selectionMask = parseDecodedMrcLayerReceipt(parsed.selectionMask, 'selectionMask');
        if (
            background.sampleCompatibility !== undefined &&
            background.sampleCompatibility !== 'exact' &&
            background.sampleCompatibility !== 'near'
        ) {
            input.log(
                'debug',
                `I3 decoded MRC extraction declined page ${String(input.pageNumber)}: ` +
                    `background sampleCompatibility="${background.sampleCompatibility}" is unsupported`,
            );
            return null;
        }
        if (parsed.selectionMaskDecode !== 'default') {
            throw new Error(`extract-mrc-decoded returned unsupported selectionMaskDecode for page ${String(input.pageNumber)}`);
        }

        const stagedEntries: ReadonlyArray<{
            label: string;
            receipt: IValidatedDecodedMrcLayerReceipt;
            targetPath: string;
        }> = [
            {label: 'background', receipt: background, targetPath: stageBgTarget},
            {label: 'foreground', receipt: foreground, targetPath: stageFgTarget},
            {label: 'selectionMask', receipt: selectionMask, targetPath: stageMaskTarget},
        ];

        for (const entry of stagedEntries) {
            const resolvedPartial = resolvePath(entry.receipt.partialPath);
            if (dirname(resolvedPartial) !== resolvedStagingDir) {
                throw new Error(`extract-mrc-decoded ${entry.label} partial escaped staging directory`);
            }
            if (!(await readableFileWithExactSize(resolvedPartial, entry.receipt.byteLength))) {
                throw new Error(`extract-mrc-decoded ${entry.label} partial failed size/type verification`);
            }
        }

        // Normalize partial filenames inside the private unpromoted staging
        // directory, then promote ONE verified directory atomically so no caller
        // ever observes a partially published tuple.
        for (const entry of stagedEntries) {
            const resolvedPartial = resolvePath(entry.receipt.partialPath);
            const resolvedTarget = resolvePath(entry.targetPath);
            if (resolvedPartial !== resolvedTarget) {
                await rename(resolvedPartial, resolvedTarget);
            }
            if (!(await readableFileWithExactSize(resolvedTarget, entry.receipt.byteLength))) {
                throw new Error(`extract-mrc-decoded ${entry.label} failed final staging verification before promotion`);
            }
        }

        input.signal?.throwIfAborted();
        await rename(stagingDir, promotedDir);
        promoted = true;

        return {
            backgroundDpi: background.dpi,
            backgroundPath: join(promotedDir, bgName),
            foregroundDpi: foreground.dpi,
            foregroundHeight: foreground.heightPx,
            foregroundPath: join(promotedDir, fgName),
            foregroundWidth: foreground.widthPx,
            selectionMaskDecode: 'default',
            selectionMaskPath: join(promotedDir, maskName),
        } satisfies IPdfMrcLayers;
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            terminationUnproven = true;
        }
        throw error;
    } finally {
        if (!promoted && !terminationUnproven) {
            await rm(stagingDir, {recursive: true, force: true}).catch(() => undefined);
        }
    }
}
