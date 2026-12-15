import { BROWSER_OCR_ENGINE_OUTPUT_BASE, type IOcrPassPlan } from '@contracts/browserOcrEngine';
import type { IOcrDiagnostic, IOcrSearchablePdfOptions, TOcrErrorCode } from '@contracts/electronApiOcr';
import type { TOcrLanguageCode, TOcrModelCode } from '@contracts/ocrLanguages';
import {
    decodeOcrLayoutRoleGrid,
    OCR_ORIENTATION_CONFIDENCE_THRESHOLD,
    OCR_ORIENTATION_HAS_TEXT_THRESHOLD,
    type IOcrOrientationPrediction,
    type IOcrPageLayoutAnalysis,
    type IOcrTableGridAnalysis,
    type IOcrTableWordBox,
} from '@contracts/ocrPageLayout';
import { encodeOcrStructuredPageLayer, type IOcrStructuredPageLayer, type TOcrAffine } from '@contracts/ocrStructuredPageLayer';
import type { TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import { requirePageNumber, type TPageNumber } from '@contracts/pageNumbers';
import {
    applyPageLayoutToStructuredLayer,
    filterFigureNoiseHocrPagesWithEdits,
    findBridgedColumnGutter,
    offsetHocrPages,
    replaceBridgedGutterLines,
    sampleLayoutRoleScores,
} from '@ocr-core/applyPageLayout';
import { applyTableGridsToStructuredLayer, tableRegionWords, type ITableRegionAssignment } from '@ocr-core/applyTableGrid';
import { confirmsEarlyPrintLongS, hasLongSSignature, planEarlyPrintWordEdits, readEarlyPrintDictionary } from '@ocr-core/earlyPrintReading';
import {
    hocrPagesToLines,
    hocrWordText,
    readHocrLines,
    readHocrPages,
    stripTrailingBidiMarks,
    type IHocrPage,
} from '@ocr-core/hocrReading';
import {
    canReadEarlyPrintForSelection,
    combinePassLexicons,
    fuseMultilingualHocrPages,
    planMultilingualScriptPasses,
    type IMultilingualLexicon,
} from '@ocr-core/multilingualFusion';
import { buildOcrPageLayer, ocrPageLayerWords } from '@ocr-core/ocrPageLayer';
import { canUpsampleOcrDpi, resolveOcrPageDpi, resolveSmallTextUpsampleDpi } from '@ocr-core/ocrRenderDpi';
import { composeOcrAffines, quarterTurnInverseAffine, type TQuarterTurnDegrees } from '@ocr-core/ppmRaster';
import { applySyriacReread, needsSyriacReread, resolveSyriacRereadCropBox, type ISyriacRereadRegion } from '@ocr-core/syriacReread';
import type { IOcrEngineRequest, IOcrEngineResult } from '@ocr-core/tesseractEngine';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';
import { openTraineddataLexicon, type ITraineddataLexicon } from '@ocr-core/readTraineddataWordList';

const LONG_S_OUTPUT_BASE = '/work/ita_old';
const LIGATURES_OUTPUT_BASE = '/work/fra';
/** The rereads of an early-print page: the long-s and the ligature recognizers. */
export const EARLY_PRINT_REREAD_LANGUAGES = {
    longS: ['ita_old'],
    ligatures: ['fra'],
} as const;
const MAX_JOB_MESSAGES = 10_000;
/** The hOCR a pass may return; a page's runs to a few megabytes. */
const TESSERACT_MAX_HOCR_BYTES = 256 * 1024 * 1024;
const UNICODE_LETTER_RE = /\p{L}/gu;
const WHITESPACE_RE = /\s+/gu;

interface IHocrReadabilityScore {
    letterChars: number;
    letterRatio: number;
    weightedConf: number;
    qualityScore: number;
}

/**
 * Script-agnostic readability score for verifying whether an OrientationNet
 * rotation actually improved Tesseract recognition over the unrotated raster.
 */
function scoreHocrReadability(pages: readonly IHocrPage[]): IHocrReadabilityScore {
    let letterChars = 0;
    let nonSpaceChars = 0;
    let confWeightedSum = 0;
    for (const word of hocrPageWords(pages)) {
        const compact = word.text.replace(WHITESPACE_RE, '');
        if (compact.length === 0) {
            continue;
        }
        nonSpaceChars += compact.length;
        const letters = compact.match(UNICODE_LETTER_RE)?.length ?? 0;
        if (letters > 0) {
            letterChars += letters;
            confWeightedSum += letters * Math.max(0, Math.min(100, word.confidence));
        }
    }
    const letterRatio = nonSpaceChars > 0 ? letterChars / nonSpaceChars : 0;
    const weightedConf = letterChars > 0 ? confWeightedSum / letterChars : 0;
    const qualityScore = letterChars * (weightedConf / 100) * letterRatio;
    return { letterChars, letterRatio, weightedConf, qualityScore };
}

/** The raster Tesseract reads and how its pixels map back to the rendered page. */
export interface IOcrPageRaster<TImage> {
    image: TImage;
    /** The recognition raster's size (`width x height`). */
    width: number;
    height: number;
    /**
     * Pre-turn rendered page dimensions when orientation correction turned the
     * recognition raster by 90°/270° and `preprocessInverse` maps back into
     * rendered pixels.
     */
    renderedWidthPx?: number;
    renderedHeightPx?: number;
    /** Maps the pixels Tesseract read back to the rendered raster's, when preprocessing moved them. */
    preprocessInverse?: TOcrAffine;
    /** Optional fused `OrientationNet` prediction computed on the published preprocessed plane. */
    orientation?: IOcrOrientationPrediction;
    /** Optional fused `PageLayoutNet` layout analysis computed on the published preprocessed plane. */
    layoutAnalysis?: IOcrPageLayoutAnalysis;
    /** Why the page is recognized from its render rather than the cleaned page. */
    diagnostic?: IOcrDiagnostic;
}

export interface IOcrRenderPageOptions {
    /**
     * Requests fused `OrientationNet` prediction during preprocessing on the
     * page's first render. Always `false` on upsample re-renders.
     */
    detectOrientation?: boolean;
    /**
     * Requests fused `PageLayoutNet` layout analysis during preprocessing on
     * the page's first render when the page cannot upsample and `analyzeLayout`
     * is configured. Always `false` on upsample re-renders.
     */
    analyzeLayout?: boolean;
}

/** One recognized page, as the text-layer writer appends it. */
export interface IOcrRecognizedPage {
    pageNumber: number;
    /** What recognition read on the page, early-print reading included. */
    layer: IOcrStructuredPageLayer;
    diagnostics: IOcrDiagnostic[];
}

/** A page to recognize, in the languages chosen for it. */
interface IOcrPageRequest {
    pageNumber: number;
    languages: readonly string[];
    paintedTextBoxes?: readonly TPdfOcrNormalizedBox[];
}

export interface IRecognizeOcrPagesInput<TImage> {
    pages: readonly IOcrPageRequest[];
    /** The job's render resolution; a page renders no finer than its own image. */
    extractionDpi: number;
    sourceDpiByPage: ReadonlyMap<number, number>;
    options: IOcrSearchablePdfOptions;
    lanes: number;
    /**
     * Total engine lanes the host pool can run concurrently (for example a
     * high-tier desktop's 8 slots even when a job only targets 1–4 pages).
     * When greater than active pages, multi-script passes and column crops
     * within a page run in parallel across the spare lanes. Defaults to `lanes`.
     */
    enginePoolLanes?: number;
    /**
     * When true, starts `analyzeLayout` alongside Tesseract passes once the
     * page raster is final (safe for immutable file-backed desktop rasters;
     * false in browser where `analyzeLayout` may reclaim a worker-owned raster).
     */
    overlapLayoutAnalysis?: boolean;
    signal: AbortSignal;
    /**
     * Renders a page once: its raster serves every engine request on the page
     * and is released when the page settles. `runEngine` must leave the image
     * usable for the page's next request.
     */
    renderPage: (pageNumber: number, dpi: number, signal: AbortSignal, options?: IOcrRenderPageOptions) => Promise<IOcrPageRaster<TImage>>;
    /** Releases a page's raster once the page has settled, recognized, failed or canceled. */
    releaseRaster?: (pageNumber: number, raster: IOcrPageRaster<TImage>) => unknown;
    /** Optional `OrientationNet` 4-way page orientation detector run before Tesseract passes. */
    detectOrientation?: (
        pageNumber: number,
        raster: IOcrPageRaster<TImage>,
        signal: AbortSignal,
    ) => Promise<IOcrOrientationPrediction | null>;
    /** Optional raster quarter-turn rotator used when `detectOrientation` triggers with calibrated confidence. */
    rotateRaster?: (
        pageNumber: number,
        raster: IOcrPageRaster<TImage>,
        clockwiseDegrees: TQuarterTurnDegrees,
        signal: AbortSignal,
    ) => Promise<{ image: TImage; width: number; height: number; release?: () => unknown } | null>;
    /** Optional Option B semantic layout analysis (`PageLayoutNet`) on the page raster. */
    analyzeLayout?: (pageNumber: number, raster: IOcrPageRaster<TImage>, signal: AbortSignal) => Promise<IOcrPageLayoutAnalysis | null>;
    /** Optional `TableGridNet` structure analysis on detected table regions. */
    analyzeTableGrid?: (
        pageNumber: number,
        raster: IOcrPageRaster<TImage>,
        tableBbox: readonly [number, number, number, number],
        words: readonly IOcrTableWordBox[],
        signal: AbortSignal,
    ) => Promise<IOcrTableGridAnalysis | null>;
    /** Optional raster cropper for selective re-OCR (bridged column gutters and cropped Syriac rereads). */
    cropRaster?: (
        pageNumber: number,
        raster: IOcrPageRaster<TImage>,
        cropPx: readonly [number, number, number, number],
        signal: AbortSignal,
    ) => Promise<{ image: TImage; left: number; top: number; width?: number; height?: number; release?: () => unknown } | null>;
    runEngine: (request: IOcrEngineRequest<TImage>, signal: AbortSignal) => Promise<IOcrEngineResult>;
    /** Installs the needed early-print models (`ita_old` first; `fra` and `lat_dictionary` only when confirmed). */
    prepareEarlyPrintModels: (codes: readonly TOcrModelCode[], signal?: AbortSignal) => Promise<void>;
    /**
     * Optional job-scoped cache of in-flight and completed early-print model
     * installs, keyed by model code. Desktop shares one cache across its
     * checkpoint batches and clears it when the job settles.
     */
    earlyPrintModels?: Map<TOcrModelCode, Promise<void>>;
    readModel: (code: TOcrModelCode) => Promise<Uint8Array>;
    /**
     * Optional job-scoped cache of decoded early-print dictionaries, keyed by
     * sorted language set. Desktop shares one cache across its checkpoint
     * batches and clears it when the job settles.
     */
    earlyPrintDictionaries?: Map<string, Promise<ReadonlySet<string>>>;
    /**
     * Optional job-scoped cache of the models' dictionaries multi-script
     * fusion asks about lookalike readings, keyed by model; null for a model
     * without one. Desktop shares one cache across its checkpoint batches and
     * clears it when the job settles.
     */
    fusionLexicons?: Map<TOcrModelCode, Promise<ITraineddataLexicon | null>>;
    /** The page as an earlier, interrupted run of this job recognized and accepted it. */
    restorePage?: (pageNumber: number) => Promise<IOcrRecognizedPage | null>;
    /** Takes a newly recognized page; a page it rejects is reported as failed. */
    acceptPage: (page: IOcrRecognizedPage) => Promise<void>;
    onPageStart?: (pageNumber: number, activePages: readonly number[]) => void;
    onPageDone?: (pageNumber: number, activePages: readonly number[], processedCount: number) => void;
}

/** Collects at most `MAX_JOB_MESSAGES` items, so a huge document cannot flood its result. */
export class OcrJobMessages<T> {
    public readonly items: T[] = [];
    public omitted = 0;
    public push(...items: T[]) {
        for (const item of items) {
            if (this.items.length < MAX_JOB_MESSAGES) {
                this.items.push(item);
            } else {
                this.omitted += 1;
            }
        }
    }
}

/**
 * A job-fatal OCR failure (such as exhausting the bounded in-memory checkpoint
 * ceiling) that must cancel sibling lanes, drain them before cleanup, and fail
 * the job rather than being swallowed as a per-page error.
 */
export class OcrFatalJobError extends Error {
    public readonly code?: TOcrErrorCode;

    public constructor(message: string, options?: { code?: TOcrErrorCode; cause?: unknown }) {
        super(message, options?.cause === undefined ? undefined : { cause: options.cause });
        this.name = 'OcrFatalJobError';
        if (options?.code !== undefined) {
            this.code = options.code;
        }
    }
}

export function isOcrFatalJobError(error: unknown): error is OcrFatalJobError {
    return error instanceof OcrFatalJobError;
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new DOMException('OCR was canceled', 'AbortError');
    }
}

function errorMessage(error: unknown) {
    return error instanceof Error ? error.message : String(error);
}

function decodeHocr(bytes: Uint8Array | undefined) {
    if (!bytes || bytes.byteLength > TESSERACT_MAX_HOCR_BYTES) {
        throw new Error('Tesseract hOCR output is missing or exceeds its limit');
    }
    return new TextDecoder().decode(bytes);
}

function enginePass(languages: readonly string[], outputBase: string, dpi: number, options: IOcrSearchablePdfOptions, characters = false) {
    return createTesseractPassPlan({
        outputBase,
        languages,
        dpi,
        options,
        characters,
    });
}

export function isSingleFraLanguage(languages: readonly string[]) {
    const unique = new Set(languages);
    return unique.size === 1 && unique.has(EARLY_PRINT_REREAD_LANGUAGES.ligatures[0]);
}

function hocrPageWords(pages: readonly IHocrPage[]) {
    return pages.flatMap((page) =>
        page.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((line) => line.words))),
    );
}

interface IOcrLaneState {
    laneIndex: number;
    lastPassInitKey: string | null;
}

/**
 * Orders a multi-script page's passes to maximize warm-engine `initKey` reuse
 * without cross-page barriers: continues from the lane's last warm pass
 * (ping-ponging `[0, 1]` -> `[1, 0]` across consecutive pages) and staggers
 * odd lanes on their first page so half the pool warms each script immediately.
 * Fusion always receives pass outputs in canonical Primary-first order.
 */
function planMultilingualPassExecutionOrder(passPlans: readonly IOcrPassPlan[], laneState: IOcrLaneState): number[] {
    const count = passPlans.length;
    const indices = Array.from({ length: count }, (_, index) => index);
    if (count <= 1) {
        return indices;
    }
    const matchedIndex =
        laneState.lastPassInitKey === null ? -1 : passPlans.findIndex((pass) => pass.initKey === laneState.lastPassInitKey);
    if (matchedIndex === count - 1) {
        return indices.toReversed();
    }
    if (matchedIndex > 0) {
        return [matchedIndex, ...indices.filter((index) => index !== matchedIndex)];
    }
    return matchedIndex === 0 || laneState.laneIndex % 2 === 0 ? indices : indices.toReversed();
}

/**
 * The OCR job's page work, the same in the browser and on desktop: each page
 * renders at its resolution, the engine reads it into hOCR with the recipe's
 * arguments (one pass per script, with multi-script pages streaming per-page
 * in warm-engine ping-pong order and fused by `fuseMultilingualHocrPages`), an
 * all-Latin page with the long-s signature is read again with the early-print
 * models, and each page's one structured layer goes to the host's text-layer
 * writer. Pages run in `lanes` parallel lanes without chunk barriers; a page
 * that fails is reported and the job goes on. A page read without words is
 * reported and keeps its existing text layer; only `acceptedPages` reach the
 * writer.
 */
export async function recognizeOcrPages<TImage>(input: IRecognizeOcrPagesInput<TImage>) {
    const { signal, options } = input;
    const fatalAbort = new AbortController();
    const laneSignal = AbortSignal.any([signal, fatalAbort.signal]);
    let hasFatalError = false;
    let fatalError: unknown = null;
    const errors = new OcrJobMessages<string>();
    const diagnostics = new OcrJobMessages<IOcrDiagnostic>();
    const activePages = new Set<number>();
    const effectiveEngineLanes = Math.max(1, input.enginePoolLanes ?? input.lanes);
    const hasSpareEngineLanes = () => effectiveEngineLanes > activePages.size;
    let processedCount = 0;
    /** Pages this run accepted, recognized now or restored, in the order they settled. */
    const acceptedPages: number[] = [];
    const preparedEarlyPrintModels = input.earlyPrintModels ?? new Map<TOcrModelCode, Promise<void>>();
    const dictionaries = input.earlyPrintDictionaries ?? new Map<string, Promise<ReadonlySet<string>>>();
    const fusionLexicons = input.fusionLexicons ?? new Map<TOcrModelCode, Promise<ITraineddataLexicon | null>>();

    /** A pass's dictionary; a model that cannot be read counts as one without a dictionary. */
    const readPassLexicon = async (models: readonly TOcrModelCode[]): Promise<IMultilingualLexicon | undefined> => {
        const lexicons = await Promise.all(
            models.map((code) => {
                let lexicon = fusionLexicons.get(code);
                if (!lexicon) {
                    // A model that cannot be read here fails its pass, not the fusion.
                    lexicon = input
                        .readModel(code)
                        .then(openTraineddataLexicon)
                        .catch(() => null);
                    fusionLexicons.set(code, lexicon);
                }
                return lexicon;
            }),
        );
        return combinePassLexicons(lexicons);
    };

    const recordFatalError = (error: unknown) => {
        if (!hasFatalError) {
            hasFatalError = true;
            fatalError = error;
            fatalAbort.abort(error);
        }
    };

    const ensureEarlyPrintModels = async (codes: readonly TOcrModelCode[]) => {
        const results = await Promise.allSettled(
            [...new Set(codes)].map((code) => {
                let loading = preparedEarlyPrintModels.get(code);
                if (!loading) {
                    const tracked = input.prepareEarlyPrintModels([code], laneSignal);
                    tracked.catch((error) => {
                        if (preparedEarlyPrintModels.get(code) === tracked) {
                            preparedEarlyPrintModels.delete(code);
                        }
                        if (isOcrFatalJobError(error)) {
                            recordFatalError(error);
                        }
                    });
                    preparedEarlyPrintModels.set(code, tracked);
                    loading = tracked;
                }
                return loading;
            }),
        );
        const rejections = results.flatMap((result) => (result.status === 'rejected' ? [result.reason] : []));
        const fatal = rejections.find(isOcrFatalJobError);
        if (fatal !== undefined) {
            throw fatal;
        }
        throwIfAborted(laneSignal);
        if (rejections.length > 0) {
            throw rejections[0];
        }
    };

    const rethrowIfJobFatal = (error: unknown) => {
        throwIfAborted(signal);
        if (isOcrFatalJobError(error)) {
            recordFatalError(error);
            throw error;
        }
        if (hasFatalError) {
            throw fatalError;
        }
    };

    const startPage = (pageNumber: number) => {
        activePages.add(pageNumber);
        input.onPageStart?.(pageNumber, [...activePages]);
    };

    const finishPage = (pageNumber: number) => {
        activePages.delete(pageNumber);
        processedCount += 1;
        input.onPageDone?.(pageNumber, [...activePages], processedCount);
    };

    const runWithLanes = async <TItem>(items: readonly TItem[], work: (item: TItem, laneState: IOcrLaneState) => Promise<void>) => {
        if (items.length === 0) {
            return;
        }
        const pending = [...items];
        const workers = await Promise.allSettled(
            Array.from({ length: Math.max(1, Math.min(input.lanes, pending.length)) }, async (_, laneIndex) => {
                const laneState: IOcrLaneState = { laneIndex, lastPassInitKey: null };
                for (let item = pending.shift(); item !== undefined; item = pending.shift()) {
                    throwIfAborted(laneSignal);
                    await work(item, laneState);
                }
            }),
        );
        throwIfAborted(signal);
        if (hasFatalError) {
            throw fatalError;
        }
        const failed = workers.find((worker) => worker.status === 'rejected');
        if (failed?.status === 'rejected') {
            throw failed.reason;
        }
    };

    const resolvePageDpiWithDiagnostic = (pageNumber: TPageNumber, pageDiagnostics: IOcrDiagnostic[]) => {
        const dpi = resolveOcrPageDpi(input.extractionDpi, input.sourceDpiByPage.get(pageNumber));
        if (dpi < input.extractionDpi) {
            pageDiagnostics.push({
                code: 'OCR_SOURCE_DPI_LIMITED',
                severity: 'info',
                pageNumber,
                message: `Used ${dpi} DPI instead of ${input.extractionDpi} DPI to avoid upscaling the embedded page image`,
            });
        }
        return dpi;
    };

    const acceptOrReportEmpty = async (page: IOcrRecognizedPage, restored: boolean) => {
        throwIfAborted(laneSignal);
        // A reading without words is not a reading of the page: the page
        // keeps the text layer it has rather than losing it to a blank one.
        if (ocrPageLayerWords(page.layer).length === 0) {
            diagnostics.push(...page.diagnostics, {
                code: 'OCR_NO_TEXT_RECOGNIZED',
                severity: 'warning',
                pageNumber: requirePageNumber(page.pageNumber),
                message: 'No text was recognized on the page; it keeps its existing text layer',
            });
            return;
        }
        if (!restored) {
            await input.acceptPage(page);
        }
        diagnostics.push(...page.diagnostics);
        acceptedPages.push(page.pageNumber);
    };

    /**
     * On a page its own model read with the long-s signature, runs `ita_old`
     * first to confirm geometrically aligned `ſ` under base in-word `f`. When
     * confirmed, rereads the page's raster with the selected models writing
     * each character's box and alternatives and, unless the selected language
     * is already `fra`, with `fra` for æ and œ without `lstm_choice_mode=2`.
     * Returns null when `ita_old` finds no confirmed long s, leaving the first
     * reading intact without preparing or running `fra`.
     */
    const readEarlyPrint = async (
        raster: IOcrPageRaster<TImage>,
        dpi: number,
        languages: readonly string[],
        initialPages: readonly IHocrPage[],
    ): Promise<{ pages: IHocrPage[]; edits: ReadonlyMap<number, string> } | null> => {
        await ensureEarlyPrintModels(EARLY_PRINT_REREAD_LANGUAGES.longS);
        const longSResult = await input.runEngine(
            {
                image: raster.image,
                passes: [enginePass(EARLY_PRINT_REREAD_LANGUAGES.longS, LONG_S_OUTPUT_BASE, dpi, options, true)],
            },
            laneSignal,
        );
        throwIfAborted(laneSignal);
        const longSLines = readHocrLines(decodeHocr(longSResult.passes[0]!.outputs[0]));
        if (!confirmsEarlyPrintLongS(initialPages, longSLines)) {
            return null;
        }

        const reuseBaseAsLigatures = isSingleFraLanguage(languages);
        const confirmationModels: TOcrModelCode[] = [];
        if (!reuseBaseAsLigatures) {
            confirmationModels.push(...EARLY_PRINT_REREAD_LANGUAGES.ligatures);
        }
        if (languages.includes('lat')) {
            confirmationModels.push('lat_dictionary');
        }
        if (confirmationModels.length > 0) {
            await ensureEarlyPrintModels(confirmationModels);
        }

        const dictionaryKey = [...new Set(languages)].sort().join('+');
        let dictionary = dictionaries.get(dictionaryKey);
        if (!dictionary) {
            dictionary = readEarlyPrintDictionary(languages, (code) => input.readModel(code as TOcrModelCode));
            // Awaited after the engine runs; an early rejection is not an unhandled one,
            // and evicting it avoids poisoning later batches on a transient failure.
            dictionary.catch(() => {
                if (dictionaries.get(dictionaryKey) === dictionary) {
                    dictionaries.delete(dictionaryKey);
                }
            });
            dictionaries.set(dictionaryKey, dictionary);
        }

        const passes = [enginePass(languages, BROWSER_OCR_ENGINE_OUTPUT_BASE, dpi, options, true)];
        if (!reuseBaseAsLigatures) {
            // `fra` only supplies æ/œ and letter votes, so it omits `lstm_choice_mode=2`
            // and `hocr_char_boxes`, sharing the standard warm `fra` `initKey`.
            passes.push(enginePass(EARLY_PRINT_REREAD_LANGUAGES.ligatures, LIGATURES_OUTPUT_BASE, dpi, options, false));
        }
        const result = await input.runEngine(
            {
                image: raster.image,
                passes,
            },
            laneSignal,
        );
        throwIfAborted(laneSignal);
        const [base, ligatures] = result.passes;
        const hocr = decodeHocr(base!.outputs[0]);
        const baseLines = readHocrLines(hocr);
        const pages = readHocrPages(hocr);
        // Edits name words by their place among the character reading's words,
        // which the hierarchy lists in the same order.
        const characterWords = baseLines.flatMap((line) =>
            line.words.map((word) => stripTrailingBidiMarks(hocrWordText(word).trim()).normalize('NFC')),
        );
        const words = hocrPageWords(pages).map((word) => word.text.normalize('NFC'));
        if (characterWords.length !== words.length || characterWords.some((word, index) => word !== words[index])) {
            throw new Error('Tesseract listed different words in its hOCR hierarchy and characters');
        }
        const ligatureLines = reuseBaseAsLigatures
            ? hocrPagesToLines(initialPages)
            : hocrPagesToLines(readHocrPages(decodeHocr(ligatures!.outputs[0])));
        const edits = planEarlyPrintWordEdits(
            {
                base: baseLines,
                longS: longSLines,
                ligatures: ligatureLines,
            },
            await dictionary,
            { latin: languages.includes('lat') },
        );
        return { pages, edits: new Map(edits.map((edit) => [edit.word, edit.to])) };
    };

    const recognizePage = async (request: IOcrPageRequest, laneState: IOcrLaneState): Promise<IOcrRecognizedPage> => {
        const pageNumber = requirePageNumber(request.pageNumber);
        const plan = planMultilingualScriptPasses(request.languages as readonly TOcrLanguageCode[]);
        // Read while the engine runs; fusion only waits for what is still loading.
        const passLexicons = plan.passes.length > 1 ? Promise.all(plan.passes.map((pass) => readPassLexicon(pass.models))) : null;
        const fusePasses = async (passPages: readonly (IHocrPage[] | undefined)[]) => {
            const lexicons = (await passLexicons) ?? [];
            return fuseMultilingualHocrPages(
                plan.passes.map((pass, index) => {
                    const lexicon = lexicons[index];
                    return {
                        script: pass.script,
                        languages: pass.languages,
                        pages: passPages[index] ?? [],
                        ...(lexicon === undefined ? {} : { lexicon }),
                    };
                }),
            );
        };
        const pageDiagnostics: IOcrDiagnostic[] = [];
        let renderedRaster: IOcrPageRaster<TImage> | null = null;
        let raster: IOcrPageRaster<TImage> | null = null;
        let rotatedRelease: (() => unknown) | null = null;
        const releaseRotatedRaster = async () => {
            const releaseRotated = rotatedRelease;
            rotatedRelease = null;
            if (releaseRotated) {
                try {
                    await releaseRotated();
                } catch {
                    // Cleanup failures must not turn a recognized page into an OCR error.
                }
            }
        };
        const releaseCurrentRaster = async () => {
            await releaseRotatedRaster();
            const current = renderedRaster;
            renderedRaster = null;
            raster = null;
            if (!current) {
                return;
            }
            try {
                await input.releaseRaster?.(pageNumber, current);
            } catch {
                // Cleanup failures must not turn a recognized page into an OCR error.
            }
        };
        const applyDetectedRotation = async (
            source: IOcrPageRaster<TImage>,
            detectedDegrees: TQuarterTurnDegrees,
        ): Promise<IOcrPageRaster<TImage>> => {
            if (input.rotateRaster === undefined) {
                return source;
            }
            const correctionClockwise = ((360 - detectedDegrees) % 360) as TQuarterTurnDegrees;
            const rotated = await input.rotateRaster(pageNumber, source, correctionClockwise, laneSignal);
            if (rotated === null) {
                return source;
            }
            rotatedRelease = rotated.release ?? null;
            const rotInverse = quarterTurnInverseAffine(source.width, source.height, detectedDegrees);
            const combinedInverse = source.preprocessInverse ? composeOcrAffines(source.preprocessInverse, rotInverse) : rotInverse;
            return {
                image: rotated.image,
                width: rotated.width,
                height: rotated.height,
                renderedWidthPx: source.renderedWidthPx ?? source.width,
                renderedHeightPx: source.renderedHeightPx ?? source.height,
                preprocessInverse: combinedInverse,
                ...(source.diagnostic ? { diagnostic: source.diagnostic } : {}),
            };
        };
        let pendingLayout: {
            abort: AbortController;
            promise: Promise<{ ok: true; value: IOcrPageLayoutAnalysis | null } | { ok: false; error: unknown }>;
        } | null = null;
        const settlePendingLayout = async () => {
            const current = pendingLayout;
            pendingLayout = null;
            if (!current) {
                return;
            }
            current.abort.abort();
            await current.promise;
        };
        try {
            let dpi = resolvePageDpiWithDiagnostic(pageNumber, pageDiagnostics);
            const wantOrientation = input.detectOrientation !== undefined && input.rotateRaster !== undefined;
            const wantFusedLayout = input.analyzeLayout !== undefined && !canUpsampleOcrDpi(dpi);
            renderedRaster = await input.renderPage(pageNumber, dpi, laneSignal, {
                detectOrientation: wantOrientation,
                analyzeLayout: wantFusedLayout,
            });
            raster = renderedRaster;
            let detectedRotation: TQuarterTurnDegrees | null = null;
            if (wantOrientation) {
                try {
                    const orientation =
                        renderedRaster.orientation ?? (await input.detectOrientation!(pageNumber, renderedRaster, laneSignal));
                    if (
                        orientation !== null &&
                        orientation.detectedDegrees !== 0 &&
                        orientation.confidence >= OCR_ORIENTATION_CONFIDENCE_THRESHOLD &&
                        orientation.hasText >= OCR_ORIENTATION_HAS_TEXT_THRESHOLD
                    ) {
                        const rotatedCandidate = await applyDetectedRotation(renderedRaster, orientation.detectedDegrees);
                        if (rotatedCandidate !== renderedRaster) {
                            detectedRotation = orientation.detectedDegrees;
                            raster = rotatedCandidate;
                        }
                    }
                } catch (error) {
                    rethrowIfJobFatal(error);
                    throwIfAborted(laneSignal);
                }
            }
            const rasterIsFinal = detectedRotation === null && !canUpsampleOcrDpi(dpi);
            const hasPrecomputedLayout = detectedRotation === null && raster.layoutAnalysis !== undefined;
            if (input.overlapLayoutAnalysis === true && input.analyzeLayout !== undefined && rasterIsFinal && !hasPrecomputedLayout) {
                const layoutAbort = new AbortController();
                const layoutSignal = AbortSignal.any([laneSignal, layoutAbort.signal]);
                const layoutRaster = raster;
                pendingLayout = {
                    abort: layoutAbort,
                    promise: input.analyzeLayout(pageNumber, layoutRaster, layoutSignal).then(
                        (value) => ({ ok: true as const, value }),
                        (error: unknown) => ({ ok: false as const, error }),
                    ),
                };
            }
            const runSyriacReread = async (
                page: IHocrPage,
                passPlan: IOcrPassPlan,
                passSignal: AbortSignal,
            ): Promise<{ page: IHocrPage; region?: ISyriacRereadRegion } | undefined> => {
                try {
                    const reduced = { ...passPlan, runtime: { ...passPlan.runtime, reducedRaster: true as const } };
                    const cropBox = resolveSyriacRereadCropBox(page);
                    if (cropBox !== null && input.cropRaster !== undefined) {
                        const cropped = await input.cropRaster(pageNumber, raster!, cropBox, passSignal);
                        if (cropped !== null) {
                            try {
                                const reread = await input.runEngine({ image: cropped.image, passes: [reduced] }, passSignal);
                                throwIfAborted(passSignal);
                                const alternate = readHocrPages(decodeHocr(reread.passes[0]!.outputs[0]))[0];
                                return alternate
                                    ? {
                                          page: alternate,
                                          region: {
                                              left: cropped.left,
                                              top: cropped.top,
                                              width: cropped.width ?? cropBox[2] - cropBox[0],
                                              height: cropped.height ?? cropBox[3] - cropBox[1],
                                          },
                                      }
                                    : undefined;
                            } finally {
                                await cropped.release?.();
                            }
                        }
                    }
                    const reread = await input.runEngine({ image: raster!.image, passes: [reduced] }, passSignal);
                    throwIfAborted(passSignal);
                    const alternate = readHocrPages(decodeHocr(reread.passes[0]!.outputs[0]))[0];
                    return alternate ? { page: alternate } : undefined;
                } catch (error) {
                    rethrowIfJobFatal(error);
                    throwIfAborted(passSignal);
                    // The native reading is complete even when the optional reread fails.
                    return undefined;
                }
            };
            const isSyriacLatinSelection = plan.passes.length === 2 && plan.passes.some((pass) => pass.script === 'latin');
            let pages: IHocrPage[] = [];
            let edits: ReadonlyMap<number, string> = new Map();
            for (let attempt = 0; attempt < 2; attempt += 1) {
                const passPlans = plan.passes.map((pass) => enginePass(pass.languages, BROWSER_OCR_ENGINE_OUTPUT_BASE, dpi, options));
                const passPages: IHocrPage[][] = Array.from({ length: passPlans.length });
                let syriacReread: { page: IHocrPage; region?: ISyriacRereadRegion } | undefined;
                let upsampled = false;
                const canRunPassesInParallel =
                    passPlans.length > 1 && detectedRotation === null && !canUpsampleOcrDpi(dpi) && hasSpareEngineLanes();
                if (canRunPassesInParallel) {
                    // All passes share one immutable raster and write to distinct `passPages` slots,
                    // so canonical Primary-first fusion order and output stay identical. `allSettled`
                    // ensures every sibling pass exits before `finally` can release the raster.
                    const passAbort = new AbortController();
                    const passSignal = AbortSignal.any([laneSignal, passAbort.signal]);
                    let firstPassError: unknown;
                    let hasPassError = false;
                    await Promise.allSettled(
                        passPlans.map(async (passPlan, passIndex) => {
                            try {
                                throwIfAborted(passSignal);
                                const result = await input.runEngine({ image: raster!.image, passes: [passPlan] }, passSignal);
                                throwIfAborted(passSignal);
                                const recognized = readHocrPages(decodeHocr(result.passes[0]!.outputs[0]));
                                passPages[passIndex] = recognized;
                                const page = recognized[0];
                                if (
                                    plan.passes[passIndex]!.script === 'syriac' &&
                                    isSyriacLatinSelection &&
                                    page &&
                                    needsSyriacReread(page)
                                ) {
                                    syriacReread = await runSyriacReread(page, passPlan, passSignal);
                                }
                            } catch (error) {
                                if (!hasPassError) {
                                    hasPassError = true;
                                    firstPassError = error;
                                    passAbort.abort(error);
                                }
                                throw error;
                            }
                        }),
                    );
                    if (hasPassError) {
                        rethrowIfJobFatal(firstPassError);
                        throwIfAborted(laneSignal);
                        throw firstPassError;
                    }
                    laneState.lastPassInitKey = passPlans.at(-1)!.initKey;
                } else {
                    const executionOrder = planMultilingualPassExecutionOrder(passPlans, laneState);
                    for (let orderIndex = 0; orderIndex < executionOrder.length; orderIndex += 1) {
                        const passIndex = executionOrder[orderIndex]!;
                        throwIfAborted(laneSignal);
                        const passPlan = passPlans[passIndex]!;
                        const result = await input.runEngine({ image: raster.image, passes: [passPlan] }, laneSignal);
                        throwIfAborted(laneSignal);
                        laneState.lastPassInitKey = passPlan.initKey;
                        let recognized = readHocrPages(decodeHocr(result.passes[0]!.outputs[0]));
                        if (attempt === 0 && orderIndex === 0 && detectedRotation !== null) {
                            const rotatedScore = scoreHocrReadability(recognized);
                            const clearlyReadable =
                                rotatedScore.letterChars >= 12 && rotatedScore.weightedConf >= 82 && rotatedScore.letterRatio >= 0.8;
                            if (!clearlyReadable) {
                                const uprightResult = await input.runEngine(
                                    { image: renderedRaster.image, passes: [passPlan] },
                                    laneSignal,
                                );
                                throwIfAborted(laneSignal);
                                const uprightRecognized = readHocrPages(decodeHocr(uprightResult.passes[0]!.outputs[0]));
                                const uprightScore = scoreHocrReadability(uprightRecognized);
                                const rotationClearlyBetter =
                                    rotatedScore.qualityScore > uprightScore.qualityScore * 1.15 &&
                                    rotatedScore.weightedConf >= uprightScore.weightedConf + 5;
                                if (!rotationClearlyBetter) {
                                    await releaseRotatedRaster();
                                    detectedRotation = null;
                                    raster = renderedRaster;
                                    recognized = uprightRecognized;
                                }
                            }
                        }
                        if (attempt === 0 && passIndex === 0) {
                            const liftedDpi = resolveSmallTextUpsampleDpi(dpi, raster, recognized);
                            if (liftedDpi !== null) {
                                await releaseCurrentRaster();
                                dpi = liftedDpi;
                                renderedRaster = await input.renderPage(pageNumber, dpi, laneSignal, {
                                    detectOrientation: false,
                                    analyzeLayout: false,
                                });
                                raster =
                                    detectedRotation !== null
                                        ? await applyDetectedRotation(renderedRaster, detectedRotation)
                                        : renderedRaster;
                                upsampled = true;
                                break;
                            }
                        }
                        // Reuse the hot Syriac model and the same oriented, preprocessed raster.
                        const page = recognized[0];
                        if (plan.passes[passIndex]!.script === 'syriac' && isSyriacLatinSelection && page && needsSyriacReread(page)) {
                            syriacReread = await runSyriacReread(page, passPlan, laneSignal);
                        }
                        passPages[passIndex] = recognized;
                    }
                }
                if (upsampled) {
                    continue;
                }
                if (plan.passes.length === 1) {
                    pages = passPages[0]!;
                    const passLanguages = plan.passes[0]!.languages;
                    if (
                        canReadEarlyPrintForSelection(request.languages as readonly TOcrLanguageCode[]) &&
                        hasLongSSignature(hocrPageWords(pages).map((word) => word.text))
                    ) {
                        try {
                            const earlyPrint = await readEarlyPrint(raster, dpi, passLanguages, pages);
                            if (earlyPrint) {
                                ({ pages, edits } = earlyPrint);
                            }
                        } catch (error) {
                            rethrowIfJobFatal(error);
                            throwIfAborted(laneSignal);
                            pageDiagnostics.push({
                                code: 'OCR_EARLY_PRINT_UNAVAILABLE',
                                severity: 'warning',
                                pageNumber,
                                message: `The page looks like early print, but the early-print models could not run: ${errorMessage(error)}`,
                            });
                        }
                    }
                } else {
                    pages = await fusePasses(passPages);
                    if (syriacReread && pages[0]) {
                        applySyriacReread(pages[0], syriacReread.page, syriacReread.region);
                    }
                }
                break;
            }
            if (raster.diagnostic) {
                pageDiagnostics.push(raster.diagnostic);
            }
            let layoutAnalysis: IOcrPageLayoutAnalysis | null = null;
            if (pendingLayout !== null) {
                const currentLayout = pendingLayout;
                pendingLayout = null;
                if (hocrPageWords(pages).length > 0) {
                    const outcome = await currentLayout.promise;
                    if (outcome.ok) {
                        layoutAnalysis = outcome.value;
                    } else {
                        rethrowIfJobFatal(outcome.error);
                        throwIfAborted(laneSignal);
                        layoutAnalysis = null;
                    }
                } else {
                    currentLayout.abort.abort();
                    await currentLayout.promise;
                }
            } else if (detectedRotation === null && raster.layoutAnalysis !== undefined) {
                if (hocrPageWords(pages).length > 0) {
                    layoutAnalysis = raster.layoutAnalysis;
                }
            } else if (input.analyzeLayout !== undefined && hocrPageWords(pages).length > 0) {
                try {
                    layoutAnalysis = await input.analyzeLayout(pageNumber, raster, laneSignal);
                } catch (error) {
                    rethrowIfJobFatal(error);
                    throwIfAborted(laneSignal);
                    layoutAnalysis = null;
                }
            }
            if (layoutAnalysis !== null) {
                if (edits.size === 0 && input.cropRaster !== undefined) {
                    const bridgedGutter = findBridgedColumnGutter(pages, layoutAnalysis, raster.width, raster.height);
                    if (bridgedGutter !== null) {
                        const padX = Math.max(8, Math.round(raster.width * 0.008));
                        const padY = Math.max(8, Math.round(raster.height * 0.01));
                        const gx = Math.round(bridgedGutter.x * raster.width);
                        const y1 = Math.max(0, Math.floor(bridgedGutter.yTop * raster.height) - padY);
                        const y2 = Math.min(raster.height, Math.ceil(bridgedGutter.yBottom * raster.height) + padY);
                        const runColumnCrop = async (
                            cropBox: readonly [number, number, number, number],
                            cropSignal: AbortSignal,
                        ): Promise<IHocrPage[] | null> => {
                            const cropped = await input.cropRaster!(pageNumber, raster!, cropBox, cropSignal);
                            if (cropped === null) {
                                return null;
                            }
                            try {
                                const cropPassPlans = plan.passes.map((pass) =>
                                    enginePass(pass.languages, BROWSER_OCR_ENGINE_OUTPUT_BASE, dpi, options),
                                );
                                const cropPassPages: IHocrPage[][] = Array.from({ length: cropPassPlans.length });
                                if (cropPassPlans.length > 1 && hasSpareEngineLanes()) {
                                    const passAbort = new AbortController();
                                    const passSignal = AbortSignal.any([cropSignal, passAbort.signal]);
                                    let firstCropPassError: unknown;
                                    let hasCropPassError = false;
                                    await Promise.allSettled(
                                        cropPassPlans.map(async (cropPassPlan, index) => {
                                            try {
                                                throwIfAborted(passSignal);
                                                const cropResult = await input.runEngine(
                                                    { image: cropped.image, passes: [cropPassPlan] },
                                                    passSignal,
                                                );
                                                throwIfAborted(passSignal);
                                                cropPassPages[index] = readHocrPages(decodeHocr(cropResult.passes[0]!.outputs[0]));
                                            } catch (error) {
                                                if (!hasCropPassError) {
                                                    hasCropPassError = true;
                                                    firstCropPassError = error;
                                                    passAbort.abort(error);
                                                }
                                                throw error;
                                            }
                                        }),
                                    );
                                    if (hasCropPassError) {
                                        throw firstCropPassError;
                                    }
                                    laneState.lastPassInitKey = cropPassPlans.at(-1)!.initKey;
                                } else {
                                    for (let index = 0; index < cropPassPlans.length; index += 1) {
                                        const cropPassPlan = cropPassPlans[index]!;
                                        throwIfAborted(cropSignal);
                                        const cropResult = await input.runEngine(
                                            { image: cropped.image, passes: [cropPassPlan] },
                                            cropSignal,
                                        );
                                        throwIfAborted(cropSignal);
                                        laneState.lastPassInitKey = cropPassPlan.initKey;
                                        cropPassPages[index] = readHocrPages(decodeHocr(cropResult.passes[0]!.outputs[0]));
                                    }
                                }
                                const recognized = cropPassPages.length === 1 ? cropPassPages[0]! : await fusePasses(cropPassPages);
                                return offsetHocrPages(recognized, cropped.left, cropped.top);
                            } finally {
                                await cropped.release?.();
                            }
                        };
                        try {
                            const leftBox: readonly [number, number, number, number] = [0, y1, Math.min(raster.width, gx + padX), y2];
                            const rightBox: readonly [number, number, number, number] = [Math.max(0, gx - padX), y1, raster.width, y2];
                            let leftPages: IHocrPage[] | null = null;
                            let rightPages: IHocrPage[] | null = null;
                            if (hasSpareEngineLanes()) {
                                const cropAbort = new AbortController();
                                const cropSignal = AbortSignal.any([laneSignal, cropAbort.signal]);
                                let firstCropError: unknown;
                                let hasCropError = false;
                                const runSide = async (box: readonly [number, number, number, number]) => {
                                    try {
                                        return await runColumnCrop(box, cropSignal);
                                    } catch (error) {
                                        if (!hasCropError) {
                                            hasCropError = true;
                                            firstCropError = error;
                                            cropAbort.abort(error);
                                        }
                                        throw error;
                                    }
                                };
                                const [leftResult, rightResult] = await Promise.allSettled([runSide(leftBox), runSide(rightBox)]);
                                if (hasCropError) {
                                    throw firstCropError;
                                }
                                leftPages = leftResult.status === 'fulfilled' ? leftResult.value : null;
                                rightPages = rightResult.status === 'fulfilled' ? rightResult.value : null;
                            } else {
                                leftPages = await runColumnCrop(leftBox, laneSignal);
                                rightPages = leftPages ? await runColumnCrop(rightBox, laneSignal) : null;
                            }
                            if (leftPages !== null && rightPages !== null) {
                                pages = replaceBridgedGutterLines(pages, leftPages, rightPages, bridgedGutter, raster.width, raster.height);
                            }
                        } catch (error) {
                            rethrowIfJobFatal(error);
                            throwIfAborted(laneSignal);
                        }
                    }
                }
                const filtered = filterFigureNoiseHocrPagesWithEdits(pages, edits, layoutAnalysis, raster.width, raster.height);
                pages = filtered.pages;
                edits = filtered.edits;
            }
            const baseLayer = buildOcrPageLayer(pages, raster, edits, request.paintedTextBoxes);
            let layer = layoutAnalysis !== null ? applyPageLayoutToStructuredLayer(baseLayer, layoutAnalysis) : baseLayer;
            if (layoutAnalysis !== null && layoutAnalysis.tableBoxes.length > 0 && input.analyzeTableGrid !== undefined) {
                const roleGrid = decodeOcrLayoutRoleGrid(layoutAnalysis);
                const candidateTables = layoutAnalysis.tableBoxes
                    .filter((box) => {
                        if (box.confidence < 0.55) {
                            return false;
                        }
                        if (roleGrid !== null) {
                            const scores = sampleLayoutRoleScores(
                                roleGrid,
                                layoutAnalysis.gridWidth,
                                layoutAnalysis.gridHeight,
                                [box.bbox[0], box.bbox[1], box.bbox[2], box.bbox[3]],
                                1,
                                1,
                            );
                            // Require table signal to clearly dominate body prose; avoids turning
                            // two-column prose pages into multi-row grid tables.
                            if (scores.table < 0.5 || scores.table < scores.body * 1.15) {
                                return false;
                            }
                            const hasSpanningBodyGutter = layoutAnalysis.columnGutters.some(
                                (gutter) =>
                                    gutter.confidence >= 0.55 &&
                                    gutter.x > box.bbox[0] + 0.15 * (box.bbox[2] - box.bbox[0]) &&
                                    gutter.x < box.bbox[2] - 0.15 * (box.bbox[2] - box.bbox[0]) &&
                                    Math.min(gutter.yBottom, box.bbox[3]) - Math.max(gutter.yTop, box.bbox[1]) >=
                                        0.6 * (box.bbox[3] - box.bbox[1]),
                            );
                            if (hasSpanningBodyGutter && scores.body >= 0.4 && scores.table < 0.8) {
                                return false;
                            }
                        }
                        return true;
                    })
                    .slice(0, 8);
                const assignments: ITableRegionAssignment[] = [];
                const rw = Math.max(1, layer.rasterWidthPx);
                const rh = Math.max(1, layer.rasterHeightPx);
                for (let tableIdx = 0; tableIdx < candidateTables.length; tableIdx += 1) {
                    const tableBox = candidateTables[tableIdx]!;
                    const [nx1, ny1, nx2, ny2] = tableBox.bbox;
                    const tx1 = nx1 * rw;
                    const ty1 = ny1 * rh;
                    const tw = Math.max(1, (nx2 - nx1) * rw);
                    const th = Math.max(1, (ny2 - ny1) * rh);
                    const tableWords: IOcrTableWordBox[] = [];
                    for (const word of tableRegionWords(layer, tableBox.bbox)) {
                        const [wx1, wy1, wx2, wy2] = word.bbox;
                        const rx1 = Math.max(0, Math.min(1, (wx1 - tx1) / tw));
                        const ry1 = Math.max(0, Math.min(1, (wy1 - ty1) / th));
                        const rx2 = Math.max(0, Math.min(1, (wx2 - tx1) / tw));
                        const ry2 = Math.max(0, Math.min(1, (wy2 - ty1) / th));
                        if (rx1 < rx2 && ry1 < ry2) {
                            tableWords.push({ bbox: [rx1, ry1, rx2, ry2] });
                        }
                    }
                    if (tableWords.length < 2) {
                        continue;
                    }
                    try {
                        throwIfAborted(laneSignal);
                        const grid = await input.analyzeTableGrid(pageNumber, raster, tableBox.bbox, tableWords, laneSignal);
                        if (grid !== null) {
                            assignments.push({ tableId: tableIdx + 1, tableBbox: tableBox.bbox, grid });
                        }
                    } catch (error) {
                        rethrowIfJobFatal(error);
                        throwIfAborted(laneSignal);
                    }
                }
                if (assignments.length > 0) {
                    layer = applyTableGridsToStructuredLayer(layer, assignments);
                }
            }
            encodeOcrStructuredPageLayer(layer);
            return { pageNumber, layer, diagnostics: pageDiagnostics };
        } catch (error) {
            diagnostics.push(...pageDiagnostics);
            throw error;
        } finally {
            await settlePendingLayout();
            await releaseCurrentRaster();
        }
    };

    const runPage = async (request: IOcrPageRequest, laneState: IOcrLaneState) => {
        startPage(request.pageNumber);
        try {
            const restored = (await input.restorePage?.(request.pageNumber)) ?? null;
            const page = restored ?? (await recognizePage(request, laneState));
            await acceptOrReportEmpty(page, restored !== null);
        } catch (error) {
            rethrowIfJobFatal(error);
            errors.push(`Page ${request.pageNumber}: ${errorMessage(error)}`);
        } finally {
            finishPage(request.pageNumber);
        }
    };

    await runWithLanes(input.pages, runPage);
    throwIfAborted(signal);
    if (hasFatalError) {
        throw fatalError;
    }
    return {
        acceptedPages,
        errors,
        diagnostics,
    };
}
