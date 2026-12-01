import {BROWSER_OCR_ENGINE_OUTPUT_BASE} from '@contracts/browserOcrEngine';
import type {IOcrDiagnostic, IOcrSearchablePdfOptions, TOcrErrorCode} from '@contracts/electronApiOcr';
import type {TOcrModelCode} from '@contracts/ocrLanguages';
import {encodeOcrStructuredPageLayer, type IOcrStructuredPageLayer, type TOcrAffine} from '@contracts/ocrStructuredPageLayer';
import {requirePageNumber} from '@contracts/pageNumbers';
import {
    canReadEarlyPrint,
    confirmsEarlyPrintLongS,
    hasLongSSignature,
    planEarlyPrintWordEdits,
    readEarlyPrintDictionary,
} from '@ocr-core/earlyPrintReading';
import {hocrPagesToLines, hocrWordText, readHocrLines, readHocrPages, stripTrailingBidiMarks, type IHocrPage} from '@ocr-core/hocrReading';
import {buildOcrPageLayer, ocrPageLayerWords} from '@ocr-core/ocrPageLayer';
import {resolveOcrPageDpi} from '@ocr-core/ocrRenderDpi';
import type {IOcrEngineRequest, IOcrEngineResult} from '@ocr-core/tesseractEngine';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';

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

/** The raster Tesseract reads and how its pixels map back to the rendered page. */
export interface IOcrPageRaster<TImage> {
    image: TImage;
    /** The rendered page's size, which the raster Tesseract reads keeps. */
    width: number;
    height: number;
    /** Maps the pixels Tesseract read back to the rendered raster's, when preprocessing moved them. */
    preprocessInverse?: TOcrAffine;
    /** Why the page is recognized from its render rather than the cleaned page. */
    diagnostic?: IOcrDiagnostic;
}

/** One recognized page, as the text-layer writer appends it. */
export interface IOcrRecognizedPage {
    pageNumber: number;
    /** What recognition read on the page, early-print reading included. */
    layer: IOcrStructuredPageLayer;
    diagnostics: IOcrDiagnostic[];
}

/**
 * The ports a host gives the OCR job: page rasters (PDF.js in the browser,
 * Poppler on desktop), the engine pool (Web Workers or Node worker threads
 * running `createTesseractEngine`), and where recognized pages go.
 */
/** A page to recognize, in the languages chosen for it. */
interface IOcrPageRequest {
    pageNumber: number;
    languages: readonly string[];
}

export interface IRecognizeOcrPagesInput<TImage> {
    pages: readonly IOcrPageRequest[];
    /** The job's render resolution; a page renders no finer than its own image. */
    extractionDpi: number;
    sourceDpiByPage: ReadonlyMap<number, number>;
    options: IOcrSearchablePdfOptions;
    lanes: number;
    signal: AbortSignal;
    /**
     * Renders a page once: its raster serves every engine request on the page
     * and is released when the page settles. `runEngine` must leave the image
     * usable for the page's next request.
     */
    renderPage: (pageNumber: number, dpi: number, signal: AbortSignal) => Promise<IOcrPageRaster<TImage>>;
    /** Releases a page's raster once the page has settled, recognized, failed or canceled. */
    releaseRaster?: (pageNumber: number, raster: IOcrPageRaster<TImage>) => void;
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

    public constructor(message: string, options?: {code?: TOcrErrorCode; cause?: unknown}) {
        super(message, options?.cause === undefined ? undefined : {cause: options.cause});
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

/**
 * The OCR job's page work, the same in the browser and on desktop: each page
 * renders at its resolution, the engine reads it into hOCR with the recipe's
 * arguments, a page with the long-s signature is read again with the
 * early-print models, and the page's structured layer goes to the host's
 * text-layer writer. Pages run in
 * `lanes` parallel lanes; a page that fails is reported and the job goes on.
 * A page read without words is reported and keeps its existing text layer;
 * only `acceptedPages` reach the writer.
 */
export async function recognizeOcrPages<TImage>(input: IRecognizeOcrPagesInput<TImage>) {
    const {signal, options} = input;
    const fatalAbort = new AbortController();
    const laneSignal = AbortSignal.any([signal, fatalAbort.signal]);
    let hasFatalError = false;
    let fatalError: unknown = null;
    const errors = new OcrJobMessages<string>();
    const diagnostics = new OcrJobMessages<IOcrDiagnostic>();
    const queue = [...input.pages];
    const activePages = new Set<number>();
    let processedCount = 0;
    /** Pages this run accepted, recognized now or restored, in the order they settled. */
    const acceptedPages: number[] = [];
    const preparedEarlyPrintModels = input.earlyPrintModels ?? new Map<TOcrModelCode, Promise<void>>();
    const dictionaries = input.earlyPrintDictionaries ?? new Map<string, Promise<ReadonlySet<string>>>();

    const ensureEarlyPrintModels = async (codes: readonly TOcrModelCode[]) => {
        const uniqueCodes = [...new Set(codes)];
        const pending: Promise<void>[] = [];
        for (const code of uniqueCodes) {
            let loading = preparedEarlyPrintModels.get(code);
            if (!loading) {
                const tracked = input.prepareEarlyPrintModels([code], laneSignal);
                tracked.catch(() => {
                    if (preparedEarlyPrintModels.get(code) === tracked) {
                        preparedEarlyPrintModels.delete(code);
                    }
                });
                preparedEarlyPrintModels.set(code, tracked);
                loading = tracked;
            }
            pending.push(loading);
        }
        await Promise.all(pending);
        throwIfAborted(laneSignal);
    };

    const recordFatalError = (error: unknown) => {
        if (!hasFatalError) {
            hasFatalError = true;
            fatalError = error;
            queue.length = 0;
            fatalAbort.abort(error);
        }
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
    ): Promise<{pages: IHocrPage[]; edits: ReadonlyMap<number, string>} | null> => {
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
            {latin: languages.includes('lat')},
        );
        return {pages, edits: new Map(edits.map((edit) => [edit.word, edit.to]))};
    };

    const recognizePage = async (request: IOcrPageRequest): Promise<IOcrRecognizedPage> => {
        const pageNumber = requirePageNumber(request.pageNumber);
        const pageDiagnostics: IOcrDiagnostic[] = [];
        let raster: IOcrPageRaster<TImage> | null = null;
        try {
            const dpi = resolveOcrPageDpi(input.extractionDpi, input.sourceDpiByPage.get(pageNumber));
            if (dpi < input.extractionDpi) {
                pageDiagnostics.push({
                    code: 'OCR_SOURCE_DPI_LIMITED',
                    severity: 'info',
                    pageNumber,
                    message: `Used ${dpi} DPI instead of ${input.extractionDpi} DPI to avoid upscaling the embedded page image`,
                });
            }
            raster = await input.renderPage(pageNumber, dpi, laneSignal);
            if (raster.diagnostic) {
                pageDiagnostics.push(raster.diagnostic);
            }
            const result = await input.runEngine(
                {
                    image: raster.image,
                    passes: [enginePass(request.languages, BROWSER_OCR_ENGINE_OUTPUT_BASE, dpi, options)],
                },
                laneSignal,
            );
            throwIfAborted(laneSignal);
            let pages = readHocrPages(decodeHocr(result.passes[0]!.outputs[0]));
            let edits: ReadonlyMap<number, string> = new Map();
            if (canReadEarlyPrint(request.languages) && hasLongSSignature(hocrPageWords(pages).map((word) => word.text))) {
                try {
                    const earlyPrint = await readEarlyPrint(raster, dpi, request.languages, pages);
                    if (earlyPrint) {
                        ({pages, edits} = earlyPrint);
                    }
                } catch (error) {
                    if (isOcrFatalJobError(error)) {
                        throw error;
                    }
                    throwIfAborted(laneSignal);
                    pageDiagnostics.push({
                        code: 'OCR_EARLY_PRINT_UNAVAILABLE',
                        severity: 'warning',
                        pageNumber,
                        message: `The page looks like early print, but the early-print models could not run: ${errorMessage(error)}`,
                    });
                }
            }
            const layer = buildOcrPageLayer(
                pages,
                {
                    width: raster.width,
                    height: raster.height,
                    ...(raster.preprocessInverse ? {preprocessInverse: raster.preprocessInverse} : {}),
                },
                edits,
            );
            // Enforce the writer's serialized byte ceiling per page before handing the page to checkpointing.
            encodeOcrStructuredPageLayer(layer);
            return {
                pageNumber,
                layer,
                diagnostics: pageDiagnostics,
            };
        } catch (error) {
            diagnostics.push(...pageDiagnostics);
            throw error;
        } finally {
            if (raster) {
                input.releaseRaster?.(pageNumber, raster);
            }
        }
    };

    const runPage = async (request: IOcrPageRequest) => {
        activePages.add(request.pageNumber);
        input.onPageStart?.(request.pageNumber, [...activePages]);
        try {
            const restored = (await input.restorePage?.(request.pageNumber)) ?? null;
            const page = restored ?? (await recognizePage(request));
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
        } catch (error) {
            if (signal.aborted) {
                throwIfAborted(signal);
            }
            if (isOcrFatalJobError(error)) {
                recordFatalError(error);
                throw error;
            }
            if (hasFatalError) {
                throw fatalError;
            }
            errors.push(`Page ${request.pageNumber}: ${errorMessage(error)}`);
        } finally {
            activePages.delete(request.pageNumber);
            processedCount += 1;
            input.onPageDone?.(request.pageNumber, [...activePages], processedCount);
        }
    };

    const lanes = await Promise.allSettled(
        Array.from({length: Math.max(1, Math.min(input.lanes, queue.length))}, async () => {
            for (let request = queue.shift(); request; request = queue.shift()) {
                throwIfAborted(laneSignal);
                await runPage(request);
            }
        }),
    );
    if (signal.aborted) {
        throwIfAborted(signal);
    }
    if (hasFatalError) {
        throw fatalError;
    }
    const failed = lanes.find((lane) => lane.status === 'rejected');
    if (failed?.status === 'rejected') {
        throw failed.reason;
    }
    return {
        acceptedPages,
        errors,
        diagnostics,
    };
}
