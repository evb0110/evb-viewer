import {
    OCR_LANGUAGE_MODEL_SHA256,
    OCR_MODEL_CODES,
    OCR_MODEL_SUBLANGUAGES,
    type TOcrModelCode,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';
import type { TOcrScanCleanupMode } from '@contracts/scan-cleanup/ocrPreprocessing';
import {
    OCR_ORIENTATION_PREDICTION_SCHEMA,
    OCR_PAGE_LAYOUT_ANALYSIS_SCHEMA,
    OCR_TABLE_GRID_ANALYSIS_SCHEMA,
    OCR_TABLE_WORD_BOX_SCHEMA,
} from '@contracts/ocrPageLayout';
import { createBrowserPdfRasterTilesSchema } from '@contracts/browserPdfRaster';
import * as v from 'valibot';

/** Where a pass reads its page and models inside the engine's file system. */
export const BROWSER_OCR_ENGINE_IMAGE_PATH = '/work/page.ppm';
/** The pinned engine build; it names the browser's engine files (TESSERACT_ENGINE_REVISION in scripts/wasm-artifacts.mjs). */
export const BROWSER_OCR_ENGINE_REVISION = '5.5.3-r5';
export const BROWSER_OCR_ENGINE_OUTPUT_BASE = '/work/out';
export const BROWSER_OCR_ENGINE_TESSDATA_PATH = '/tessdata';
/** Tesseract's stderr bound on desktop, kept for every pass. */
export const BROWSER_OCR_ENGINE_MAX_STDERR_CHARACTERS = 262_144;
/** The largest raster a page may send: 45 megapixels of RGB plus its PPM header. */
export const BROWSER_OCR_MAX_RASTER_PIXELS = 45_000_000;
export const BROWSER_OCR_MAX_RASTER_DIMENSION_PX = 40_000;
export const BROWSER_OCR_ENGINE_MAX_IMAGE_BYTES = BROWSER_OCR_MAX_RASTER_PIXELS * 3 + 64;

const requestIdSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const rasterIdSchema = v.pipe(v.string(), v.minLength(1), v.maxLength(128));
const bytesSchema = v.custom<Uint8Array>((value) => value instanceof Uint8Array);
const modelCodeSchema = v.custom<TOcrModelCode>((value) => typeof value === 'string' && Object.hasOwn(OCR_LANGUAGE_MODEL_SHA256, value));
const enginePathSchema = v.pipe(v.string(), v.startsWith('/work/'), v.maxLength(256));
const rasterSchema = createBrowserPdfRasterTilesSchema(BROWSER_OCR_MAX_RASTER_PIXELS, BROWSER_OCR_MAX_RASTER_DIMENSION_PX);

/**
 * The Tesseract variables the `-r3` CLI sets on every call of a warm
 * instance, each to the call's value or Tesseract's default
 * (`scripts/patches/tesseract-5.5.3-reuse-wasm-engine.patch`), with the page
 * segmentation mode it sets the same way. A pass varies only these between
 * calls on one instance. Every other variable is read once, by Init, and
 * `SetVariable` would not reach sub-languages (`ell` reads `grc` too), so it
 * belongs to the pass's `initKey`.
 */
export const OCR_ENGINE_PER_CALL_VARIABLES: ReadonlySet<string> = new Set([
    'user_defined_dpi',
    'tessedit_pageseg_mode',
    'thresholding_method',
    'tessedit_create_pdf',
    'textonly_pdf',
    'tessedit_create_tsv',
    'tessedit_create_hocr',
    'hocr_char_boxes',
    'evb_num_threads',
]);

/**
 * What a warm engine instance is initialized with: its `-l` languages, the
 * model files mounted for them, and its Init-time variables. Passes with one
 * key share an instance whatever their per-call parameters.
 */
export function createOcrPassInitKey(pass: Pick<IOcrPassPlan, 'languages' | 'models' | 'initVariables'>) {
    return JSON.stringify([pass.languages, pass.models, pass.initVariables]);
}

const languageTokenSchema = v.pipe(v.string(), v.regex(/^~?[a-z][a-z_]{0,63}$/u));
/**
 * A pass mounts each pinned model at most once, whatever sub-languages its
 * languages add (`ell` mounts `grc`), and its `-l` list adds the
 * sub-languages those models exclude (`~srp_latn`).
 */
const MAX_PASS_MODELS = OCR_MODEL_CODES.length;
const MAX_PASS_LANGUAGE_TOKENS =
    MAX_PASS_MODELS + Object.values(OCR_MODEL_SUBLANGUAGES).flatMap((entries) => entries.filter((entry) => entry.startsWith('~'))).length;
const variableSchema = v.tuple([
    v.pipe(
        v.string(),
        v.regex(/^[a-z][a-z0-9_]{0,63}$/u),
        v.check((name) => !OCR_ENGINE_PER_CALL_VARIABLES.has(name), 'A per-call variable is not an Init variable'),
    ),
    v.pipe(v.string(), v.regex(/^[^\s]{1,256}$/u)),
]);

const passObjectSchema = v.object({
    /** The `-l` languages in recognition order, with the sub-languages they exclude (`~srp_latn`). */
    languages: v.pipe(v.array(languageTokenSchema), v.minLength(1), v.maxLength(MAX_PASS_LANGUAGE_TOKENS)),
    /** The model files the pass mounts: its languages and their sub-languages, sorted. */
    models: v.pipe(v.array(modelCodeSchema), v.minLength(1), v.maxLength(MAX_PASS_MODELS)),
    /** Variables Init reads once per instance, as `-c name=value`. */
    initVariables: v.pipe(v.array(variableSchema), v.maxLength(64)),
    initKey: v.pipe(v.string(), v.maxLength(16_384)),
    /** What may change between calls on one warm instance; every pass writes hOCR and nothing else. */
    runtime: v.strictObject({
        dpi: v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(10_000)),
        psm: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(13))),
        /** Sauvola adaptive thresholding; a page raster that is already bilevel is read without it. */
        thresholdingMethod: v.optional(v.literal('sauvola')),
        /** Each character's box in the hOCR (`hocr_char_boxes`), besides its words. */
        hocrCharBoxes: v.boolean(),
        /** Reread the retained page at four fifths size without changing its source pixels. */
        reducedRaster: v.optional(v.literal(true)),
    }),
    /** Tesseract writes its hOCR to `<outputBase>.hocr`, the pass's one output. */
    outputBase: enginePathSchema,
});

/**
 * One Tesseract pass as both hosts send it to an engine worker. The worker
 * builds the command line from it; it never parses one.
 */
export interface IOcrPassPlan extends v.InferOutput<typeof passObjectSchema> {}

const passSchema = v.pipe(
    passObjectSchema,
    v.check((pass) => {
        if (new Set(pass.languages).size !== pass.languages.length) {
            return false;
        }
        const recognized = pass.languages.filter((token) => !token.startsWith('~'));
        if (!recognized.every((token) => Object.hasOwn(OCR_LANGUAGE_MODEL_SHA256, token))) {
            return false;
        }
        // The `-l` list excludes exactly the sub-languages its languages declare excluded.
        const declaredExclusions = new Set<string>(
            recognized.flatMap((code) => (OCR_MODEL_SUBLANGUAGES[code as TOcrModelCode] ?? []).filter((entry) => entry.startsWith('~'))),
        );
        const exclusions = pass.languages.filter((token) => token.startsWith('~'));
        return exclusions.length === declaredExclusions.size && exclusions.every((token) => declaredExclusions.has(token));
    }, 'An OCR pass reads each of its pinned languages once and excludes only the sub-languages they declare'),
    v.check((pass) => {
        const recognized = pass.languages.filter((token) => !token.startsWith('~'));
        const closure = [...withOcrModelSublanguages(recognized as TOcrModelCode[])].sort();
        return closure.length === pass.models.length && closure.every((code, index) => code === pass.models[index]);
    }, 'An OCR pass mounts exactly its languages and their sub-languages'),
    v.check((pass) => pass.initKey === createOcrPassInitKey(pass), 'An OCR pass names the instance its Init values make'),
);

/** Validates the passes a host sends across a worker or process boundary. */
export const OCR_PASS_PLANS_SCHEMA = v.pipe(v.array(passSchema), v.minLength(1), v.maxLength(8));

/** A PNM page (the assembled PPM, or a cleaned page as PGM/PPM) or the rendered tiles to assemble. */
const imageSchema = v.union([
    v.pipe(
        bytesSchema,
        v.check((image) => image.byteLength <= BROWSER_OCR_ENGINE_MAX_IMAGE_BYTES),
    ),
    rasterSchema,
]);
export type TBrowserOcrImage = v.InferOutput<typeof imageSchema>;

const recognizeWithImagePayloadSchema = v.object({
    image: imageSchema,
    /** On the 1-lane path, retains the assembled canonical PNM in the worker under this token for subsequent passes. */
    retainRasterId: v.optional(rasterIdSchema),
    passes: OCR_PASS_PLANS_SCHEMA,
});

const recognizeWithCachedRasterPayloadSchema = v.object({
    /** Reuses the canonical PNM already retained in the 1-lane worker under this token. */
    cachedRasterId: rasterIdSchema,
    passes: OCR_PASS_PLANS_SCHEMA,
});

const recognizeRequestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('recognize'),
    payload: v.union([recognizeWithImagePayloadSchema, recognizeWithCachedRasterPayloadSchema]),
});

/** Transfers the 1-lane worker's retained canonical PNM back to the caller (zero-copy) and clears the slot. */
const takeRasterRequestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('take-raster'),
    payload: v.object({
        rasterId: rasterIdSchema,
    }),
});

/** Fire-and-forget control message dropping the 1-lane worker's retained canonical PNM. */
const releaseRasterControlSchema = v.object({
    type: v.literal('release-raster'),
    payload: v.object({
        rasterId: v.optional(rasterIdSchema),
    }),
});

/** Cleans the page raster with the scan-cleanup engine before recognition, as desktop OCR does. */
const preprocessRequestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('preprocess'),
    payload: v.object({
        image: imageSchema,
        mode: v.picklist(['clean', 'polarity-only'] as const satisfies readonly TOcrScanCleanupMode[]),
        dpi: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
        detectOrientation: v.optional(v.boolean()),
    }),
});

/** Runs `PageLayoutNet` layout analysis on an OCR page raster in the cleanup worker. */
const analyzeLayoutRequestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('analyze-layout'),
    payload: v.object({
        image: imageSchema,
        sourcePageIndex: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    }),
});

/** Runs `TableGridNet` split-and-merge analysis on one table crop in the cleanup worker. */
const analyzeTableGridRequestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('analyze-table-grid'),
    payload: v.object({
        image: imageSchema,
        sourcePageIndex: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
        tableBbox: v.strictTuple([
            v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1)),
            v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1)),
            v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1)),
            v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1)),
        ]),
        words: v.array(OCR_TABLE_WORD_BOX_SCHEMA),
    }),
});

/** Runs `OrientationNet` 4-way orientation detection on one OCR page raster. */
const detectOrientationRequestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('detect-orientation'),
    payload: v.object({
        image: imageSchema,
        sourcePageIndex: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    }),
});

const requestSchema = v.variant('type', [
    recognizeRequestSchema,
    takeRasterRequestSchema,
    preprocessRequestSchema,
    analyzeLayoutRequestSchema,
    analyzeTableGridRequestSchema,
    detectOrientationRequestSchema,
]);

const passResultSchema = v.object({
    stderr: v.pipe(v.string(), v.maxLength(BROWSER_OCR_ENGINE_MAX_STDERR_CHARACTERS)),
    outputs: v.array(bytesSchema),
});

export const BROWSER_OCR_ENGINE_RESULT_SCHEMA = v.object({ passes: v.array(passResultSchema) });

const finiteSchema = v.pipe(v.number(), v.finite());
const dimensionSchema = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(BROWSER_OCR_MAX_RASTER_DIMENSION_PX));

/**
 * The page Tesseract reads. A cleaned page keeps the rendered raster's size;
 * `inverseMatrix` maps its pixels back to the rendered raster when cleanup
 * moved them. With `failure` the cleanup was unusable and `image` is the
 * rendered raster itself, recognized as on desktop with a diagnostic.
 */
export const BROWSER_OCR_PREPROCESS_RESULT_SCHEMA = v.object({
    image: v.pipe(
        bytesSchema,
        v.check((image) => image.byteLength <= BROWSER_OCR_ENGINE_MAX_IMAGE_BYTES),
    ),
    width: dimensionSchema,
    height: dimensionSchema,
    inverseMatrix: v.optional(v.pipe(v.array(v.pipe(v.array(finiteSchema), v.length(3))), v.length(3))),
    orientation: v.optional(OCR_ORIENTATION_PREDICTION_SCHEMA),
    failure: v.optional(v.pipe(v.string(), v.maxLength(4096))),
    /** The cleaned page's size when it differs from the render's; the image is then the render. */
    preprocessedSize: v.optional(
        v.object({
            width: v.pipe(v.number(), v.integer(), v.minValue(1)),
            height: v.pipe(v.number(), v.integer(), v.minValue(1)),
        }),
    ),
});

export const BROWSER_OCR_ANALYZE_LAYOUT_RESULT_SCHEMA = v.object({
    analysis: v.nullable(OCR_PAGE_LAYOUT_ANALYSIS_SCHEMA),
});

export const BROWSER_OCR_ANALYZE_TABLE_GRID_RESULT_SCHEMA = v.object({
    grid: v.nullable(OCR_TABLE_GRID_ANALYSIS_SCHEMA),
});

export const BROWSER_OCR_DETECT_ORIENTATION_RESULT_SCHEMA = v.object({
    prediction: v.nullable(OCR_ORIENTATION_PREDICTION_SCHEMA),
});

export const BROWSER_OCR_TAKE_RASTER_RESULT_SCHEMA = v.object({
    image: v.nullable(
        v.pipe(
            bytesSchema,
            v.check((image) => image.byteLength <= BROWSER_OCR_ENGINE_MAX_IMAGE_BYTES),
        ),
    ),
});

export const BROWSER_OCR_CANONICAL_RASTER_MISSING_CODE = 'OCR_CANONICAL_RASTER_MISSING';
export type TBrowserOcrEngineRequest = v.InferOutput<typeof requestSchema>;
export type TBrowserOcrRecognizeRequest = v.InferOutput<typeof recognizeRequestSchema>;
export type TBrowserOcrRecognizeImagePayload = v.InferOutput<typeof recognizeWithImagePayloadSchema>;
export type TBrowserOcrRecognizeCachedPayload = v.InferOutput<typeof recognizeWithCachedRasterPayloadSchema>;
export type TBrowserOcrTakeRasterRequest = v.InferOutput<typeof takeRasterRequestSchema>;
export type TBrowserOcrReleaseRasterControl = v.InferOutput<typeof releaseRasterControlSchema>;
export type TBrowserOcrPreprocessRequest = v.InferOutput<typeof preprocessRequestSchema>;
export type TBrowserOcrAnalyzeLayoutRequest = v.InferOutput<typeof analyzeLayoutRequestSchema>;
export type TBrowserOcrAnalyzeTableGridRequest = v.InferOutput<typeof analyzeTableGridRequestSchema>;
export type TBrowserOcrDetectOrientationRequest = v.InferOutput<typeof detectOrientationRequestSchema>;
export type IBrowserOcrEngineResult = v.InferOutput<typeof BROWSER_OCR_ENGINE_RESULT_SCHEMA>;
export type IBrowserOcrPreprocessResult = v.InferOutput<typeof BROWSER_OCR_PREPROCESS_RESULT_SCHEMA>;
export type IBrowserOcrAnalyzeLayoutResult = v.InferOutput<typeof BROWSER_OCR_ANALYZE_LAYOUT_RESULT_SCHEMA>;
export type IBrowserOcrAnalyzeTableGridResult = v.InferOutput<typeof BROWSER_OCR_ANALYZE_TABLE_GRID_RESULT_SCHEMA>;
export type IBrowserOcrDetectOrientationResult = v.InferOutput<typeof BROWSER_OCR_DETECT_ORIENTATION_RESULT_SCHEMA>;
export type IBrowserOcrTakeRasterResult = v.InferOutput<typeof BROWSER_OCR_TAKE_RASTER_RESULT_SCHEMA>;

export function parseBrowserOcrEngineRequest(value: unknown) {
    const parsed = v.safeParse(requestSchema, value, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export function parseBrowserOcrReleaseRasterControl(value: unknown) {
    const parsed = v.safeParse(releaseRasterControlSchema, value, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

/** Validates optional retained WASM linear-memory telemetry attached to a worker reply envelope. */
export function readBrowserOcrWasmMemoryBytes(response: unknown): number | null {
    return readBrowserOcrMemoryBytes(response, 'wasmMemoryBytes');
}

/** Reads the worker lifetime heap peak plus its retained JS model backing. */
export function readBrowserOcrResidentBytes(response: unknown): number | null {
    return readBrowserOcrMemoryBytes(response, 'residentBytes');
}

export function readBrowserOcrRetainedRasterBytes(response: unknown): number | null {
    return readBrowserOcrMemoryBytes(response, 'retainedRasterBytes');
}

function readBrowserOcrMemoryBytes(response: unknown, key: string): number | null {
    if (typeof response !== 'object' || response === null) {
        return null;
    }
    const value: unknown = Reflect.get(response, key);
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? value : null;
}
