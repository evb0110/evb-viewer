import { randomUUID } from 'node:crypto';
import { chmod, lstat, mkdtemp, readdir, rename, rm, stat } from 'node:fs/promises';
import { basename, dirname, join, resolve as resolvePath } from 'node:path';
import type {
    IPdfMrcLayers,
    TScanCleanupCombineImagesToPdf,
    TScanCleanupLog,
    TScanCleanupRunCommand,
    TScanCleanupRunPageOps,
} from '@evb/scan-cleanup/core/types';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { isAbortError } from '@contracts/isAbortError';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import { isRecord } from '@contracts/runtimeGuards';
import { readPpmDimensions } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import { mapScanCleanupRasterPages } from '@evb/scan-cleanup/core/pageBatches';
import { resolveDefaultPdfPageOpsWasmPath } from '@evb/scan-cleanup/core/sourceDpiDetection';
import {
    buildPdfMrcLayerRequests,
    decodeInspectedScanCleanupDocument,
    isAdmittedStraightI2Selection,
    selectPdfMrcRows,
    toI1MrcRows,
    type IPdfMrcLayerRequest,
    type IPdfMrcRowSelection,
    type TPdfMrcMaskDecode,
} from '@evb/scan-cleanup/core/pdfMrcLayerSelection';

// The listing ceiling covers metadata probes, which read structure and decode no
// image; the extraction ceiling matches the whole-document ceiling the rest of
// the package uses, so a legitimately slow large book still finishes.
const MRC_LISTING_TIMEOUT_MS = 2 * 60 * 1000;
const MRC_EXTRACTION_TIMEOUT_MS = 10 * 60 * 1000;
const MRC_EXTRACTION_BATCH_PAGE_LIMIT = 16;
const MRC_EXTRACTION_BATCH_SPAN_LIMIT = 24;

export interface IPdfMrcLayerTarget {
    backgroundOutputPath: string;
    foregroundOutputPath: string;
    pageNumber: number;
    selectionMaskOutputPath: string;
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

/**
 * Extracts reusable MRC layers in batches using range-backed I1 inventory
 * (`inspect-scan-cleanup-pdf`), I2 bounded raw stream copying
 * (`extract-mrc-layer`), and Op 48 native 72-DPI background decoding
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
    runPageOps: TScanCleanupRunPageOps;
    /** Runs a native `pdfImageCombineBinary` when no `combineImagesToPdf` is supplied. */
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
        timeoutMs: MRC_EXTRACTION_TIMEOUT_MS,
        ...(input.signal === undefined ? {} : { signal: input.signal }),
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
                ...(input.signal === undefined ? {} : { signal: input.signal }),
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
                    log: input.log,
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
                const { report: parsed } = await input.runPageOps(
                    pageOpsBinary,
                    {
                        kind: 'renderScanCleanupRaster',
                        inputPath: backgroundPdfPath,
                        outputPath: decodedPath,
                        instructions: {
                            pageNumber: wrapperPageNumber,
                            dpi: 72,
                            renderBox: 'cropBox',
                            includeAnnotations: false,
                            preferNativeSamples: true,
                            maxPixels: Math.max(1, expectedWidth * expectedHeight),
                        },
                    },
                    {
                        ...commandOptions,
                        commandLabel: `evb-pdf-page-ops(MRC-background-op47,page=${String(candidate.target.pageNumber)})`,
                        maxResponseBytes: 64 * 1024,
                    },
                );
                if (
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
                admitted.push({ candidate, decodedBackgroundPath: decodedPath });
            } else {
                await Promise.all([
                    rm(decodedPath, { force: true }).catch(() => undefined),
                    rm(candidate.foregroundPath, { force: true }).catch(() => undefined),
                    rm(candidate.selectionPath, { force: true }).catch(() => undefined),
                ]);
                input.log(
                    'debug',
                    `Declined MRC layer tuple for page ${String(candidate.target.pageNumber)} before commit: ` +
                        'Op 47 did not return compatibility=exact with matching source dimensions',
                );
            }
        }
        for (const { candidate, decodedBackgroundPath } of admitted) {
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
                const inspectedRaw = await input.runPageOps(
                    pageOpsBinary,
                    {
                        kind: 'inspectScanCleanupPdf',
                        inputPath: input.pdfPath,
                        selector: { kind: 'pages', pages: targets.map((target) => target.pageNumber) },
                    },
                    {
                        ...commandOptions,
                        commandLabel: `evb-pdf-page-ops(MRC-batch-list,pages=${String(firstPage)}-${String(lastPage)})`,
                        timeoutMs: MRC_LISTING_TIMEOUT_MS,
                        maxResponseBytes: 32 * 1024 * 1024,
                    },
                );
                const inspected = decodeInspectedScanCleanupDocument(inspectedRaw);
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
                    const [maskRequest, backgroundRequest, foregroundRequest] = buildPdfMrcLayerRequests(target.pageNumber, selection);
                    const extractLayer = async (
                        outputPath: string,
                        descriptor: IPdfMrcLayerRequest,
                    ): Promise<{ supported: true } | { supported: false; reason: string }> => {
                        const { report: parsed } = await input.runPageOps(
                            pageOpsBinary,
                            { kind: 'extractMrcLayer', inputPath: input.pdfPath, outputPath, instructions: descriptor },
                            {
                                ...commandOptions,
                                commandLabel: `evb-pdf-page-ops(MRC-extract-${descriptor.role},page=${String(target.pageNumber)})`,
                                maxResponseBytes: 64 * 1024,
                            },
                        );
                        if (parsed.status === 'unsupported') {
                            return {
                                supported: false,
                                reason: typeof parsed.reason === 'string' ? parsed.reason : 'unsupported',
                            };
                        }
                        return { supported: true };
                    };
                    try {
                        // Extract selectionMask first so D24 (`unsupported: jbig2-globals`)
                        // discards the page before any `.jb2e` or sibling candidate is written.
                        const maskOutcome = await extractLayer(maskPath, maskRequest);
                        if (!maskOutcome.supported) {
                            await rm(maskPath, { force: true }).catch(() => undefined);
                            input.log(
                                'debug',
                                `I2 MRC extraction declined page ${String(target.pageNumber)} (${maskOutcome.reason}); ` +
                                    'using whole-page reconstruction',
                            );
                            continue;
                        }
                        const bgOutcome = await extractLayer(bgPath, backgroundRequest);
                        if (!bgOutcome.supported) {
                            await Promise.all([rm(bgPath, { force: true }), rm(maskPath, { force: true })]);
                            input.log(
                                'debug',
                                `I2 MRC extraction declined page ${String(target.pageNumber)} (${bgOutcome.reason}); ` +
                                    'using whole-page reconstruction',
                            );
                            continue;
                        }
                        const fgOutcome = await extractLayer(fgPath, foregroundRequest);
                        if (!fgOutcome.supported) {
                            await Promise.all([rm(bgPath, { force: true }), rm(fgPath, { force: true }), rm(maskPath, { force: true })]);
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
                            await Promise.all([rm(bgPath, { force: true }), rm(fgPath, { force: true }), rm(maskPath, { force: true })]);
                        }
                    } catch (extractError) {
                        const extractTerminationUnproven = getUnprovenNativeTerminationDetail(extractError) !== undefined;
                        if (!extractTerminationUnproven) {
                            await Promise.all([rm(bgPath, { force: true }), rm(fgPath, { force: true }), rm(maskPath, { force: true })]);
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
                        rm(backgroundPdfPath, { force: true }),
                        ...siblings
                            .filter((name) => name.startsWith(i2PrefixName) || name.startsWith(`${decodedPrefixName}-`))
                            .map((name) => rm(join(outputDirectory, name), { force: true })),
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
        ...(typeof raw.sampleCompatibility === 'string' ? { sampleCompatibility: raw.sampleCompatibility } : {}),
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
    runPageOps: TScanCleanupRunPageOps;
    log: TScanCleanupLog;
    signal?: AbortSignal;
    maxPixels?: number;
    maxDimensionPx?: number;
    maxMemoryBytes?: number;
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
        timeoutMs: MRC_EXTRACTION_TIMEOUT_MS,
        ...(input.signal === undefined ? {} : { signal: input.signal }),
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

    const tupleInstructions =
        input.maxPixels === undefined && input.maxMemoryBytes === undefined
            ? undefined
            : {
                  ...(input.maxPixels === undefined ? {} : { maxPixels: input.maxPixels }),
                  ...(input.maxMemoryBytes === undefined ? {} : { maxMemoryBytes: input.maxMemoryBytes }),
              };

    let promoted = false;
    let terminationUnproven = false;
    try {
        input.signal?.throwIfAborted();
        const { report: parsed } = await input.runPageOps(
            pageOpsBinary,
            {
                kind: 'extractMrcDecodedTuple',
                inputPath: input.pdfPath,
                pageNumber: input.pageNumber,
                backgroundOutputPath: stageBgTarget,
                foregroundOutputPath: stageFgTarget,
                selectionMaskOutputPath: stageMaskTarget,
                backgroundFormat,
                ...(tupleInstructions === undefined ? {} : { instructions: tupleInstructions }),
            },
            {
                ...commandOptions,
                commandLabel: `evb-pdf-page-ops(MRC-decoded,page=${String(input.pageNumber)})`,
                maxResponseBytes: 256 * 1024,
            },
        );
        if (typeof parsed.status !== 'string') {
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
        for (const [label, receipt] of [
            ['background', background],
            ['foreground', foreground],
            ['selectionMask', selectionMask],
        ] as const) {
            if (
                (input.maxDimensionPx !== undefined &&
                    (receipt.widthPx > input.maxDimensionPx || receipt.heightPx > input.maxDimensionPx)) ||
                (input.maxPixels !== undefined && receipt.widthPx * receipt.heightPx > input.maxPixels)
            ) {
                input.log(
                    'debug',
                    `I3 decoded MRC extraction declined page ${String(input.pageNumber)}: ` +
                        `${label} ${String(receipt.widthPx)}x${String(receipt.heightPx)} exceeds preview limits`,
                );
                return null;
            }
        }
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
            { label: 'background', receipt: background, targetPath: stageBgTarget },
            { label: 'foreground', receipt: foreground, targetPath: stageFgTarget },
            { label: 'selectionMask', receipt: selectionMask, targetPath: stageMaskTarget },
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
            await rm(stagingDir, { recursive: true, force: true }).catch(() => undefined);
        }
    }
}
