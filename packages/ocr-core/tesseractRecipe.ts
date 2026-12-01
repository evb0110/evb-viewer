import {
    BROWSER_OCR_ENGINE_IMAGE_PATH,
    BROWSER_OCR_ENGINE_TESSDATA_PATH,
    createOcrPassInitKey,
    type IOcrPassPlan,
} from '@contracts/browserOcrEngine';
import type {IOcrSearchablePdfOptions} from '@contracts/electronApiOcr';
import {AGENT_OCR_PAGE_SEGMENTATION_MODES, isSupportedPageSegmentationMode} from '@contracts/agentOcr';
import {isGreekOcrLanguage, withOcrModelSublanguages, type TOcrModelCode} from '@contracts/ocrLanguages';
import {resolveTesseractLanguageConfig, type TTesseractVariable} from '@ocr-core/resolveTesseractLanguageConfig';

/**
 * The Tesseract command line every OCR pass runs, on desktop and in the
 * browser: the same program compiled to WebAssembly, run by
 * `createTesseractEngine`. Both hosts plan their passes here so they recognize
 * with identical settings: Tesseract's library defaults differ from its
 * command line's, so a host that configured the engine itself would read
 * differently.
 */

export interface ITesseractOutputs {
    pdf?: boolean;
    tsv?: boolean;
    /** hOCR with each character's box and the alternatives Tesseract weighed. */
    hocr?: boolean;
}

export interface ITesseractPassRequest {
    /** Tesseract writes `<outputBase>.pdf`, `.tsv` and `.hocr`. */
    outputBase: string;
    languages: readonly string[];
    dpi: number;
    options?: IOcrSearchablePdfOptions | undefined;
    outputs: ITesseractOutputs;
}

const TESSERACT_OUTPUT_KINDS = ['pdf', 'tsv', 'hocr'] as const;
type TTesseractOutputKind = (typeof TESSERACT_OUTPUT_KINDS)[number];

function shouldPreserveDictionaries(options: IOcrSearchablePdfOptions | undefined) {
    return options?.qualityProfile === 'accurate';
}

export function shouldNormalizeGreekMicroSign(languages: readonly string[]) {
    return languages.some(isGreekOcrLanguage);
}

function resolvePageSegmentationMode(options: IOcrSearchablePdfOptions | undefined) {
    if (typeof options?.pageSegmentationMode !== 'number') {
        return undefined;
    }
    if (!isSupportedPageSegmentationMode(options.pageSegmentationMode)) {
        throw new Error(`Tesseract page segmentation mode must be one of: ${AGENT_OCR_PAGE_SEGMENTATION_MODES.join(', ')}`);
    }
    return options.pageSegmentationMode;
}

/**
 * What a pass recognizes with, apart from its files and resolution: the
 * ordered languages, the variables Init reads, the page segmentation mode and
 * the thresholding the profile asks for. A recipe that changes here changes
 * what the engine reads, so OCR checkpoints are keyed by it.
 */
export function resolveTesseractRecipe(languages: readonly string[], options: IOcrSearchablePdfOptions | undefined) {
    const languageConfig = resolveTesseractLanguageConfig([...languages], {
        preserveDictionaries: shouldPreserveDictionaries(options),
    });
    const psm = resolvePageSegmentationMode(options);
    return {
        languages: languageConfig.orderedLanguages,
        initVariables: languageConfig.initVariables,
        ...(psm === undefined ? {} : {psm}),
        ...(options?.qualityProfile === 'poor-scan' ? {thresholdingMethod: 'sauvola' as const} : {}),
    };
}

/**
 * One pass as the engine runs it. Its languages, mounted models and Init
 * variables make its `initKey`: a worker keeps one warm instance per key and
 * changes only the per-call parameters (`runtime`) between calls on it. The
 * hOCR alternatives (`lstm_choice_mode`) must reach every sub-language, which
 * only Init does, so an hOCR pass has its own key; its character boxes are a
 * per-call switch.
 */
export function createTesseractPassPlan(request: ITesseractPassRequest): IOcrPassPlan {
    const recipe = resolveTesseractRecipe(request.languages, request.options);
    const initVariables: TTesseractVariable[] = [
        ...recipe.initVariables,
        ...(request.outputs.hocr ? [['lstm_choice_mode', '2'] as const] : []),
    ];
    const recognized = recipe.languages.filter((token) => !token.startsWith('~')) as TOcrModelCode[];
    const init = {
        languages: recipe.languages,
        models: [...withOcrModelSublanguages(recognized)].sort(),
        initVariables: initVariables.map(([name, value]): [string, string] => [name, value]),
    };
    return {
        ...init,
        initKey: createOcrPassInitKey(init),
        runtime: {
            dpi: request.dpi,
            ...(recipe.psm === undefined ? {} : {psm: recipe.psm}),
            ...(recipe.thresholdingMethod === undefined ? {} : {thresholdingMethod: recipe.thresholdingMethod}),
            outputs: {
                pdf: request.outputs.pdf === true,
                tsv: request.outputs.tsv === true,
                hocr: request.outputs.hocr === true,
            },
            ...(request.outputs.hocr ? {hocrCharBoxes: true} : {}),
        },
        outputBase: request.outputBase,
    };
}

/** The files a pass writes, in the order the engine returns their bytes. */
export function listTesseractPassOutputs(plan: Pick<IOcrPassPlan, 'outputBase' | 'runtime'>) {
    return TESSERACT_OUTPUT_KINDS.filter((kind) => plan.runtime.outputs[kind]).map((kind) => `${plan.outputBase}.${kind}`);
}

/** Where a pass's `kind` output sits among the bytes the engine returns for it, or -1 when the pass does not write it. */
export function findTesseractPassOutput(plan: Pick<IOcrPassPlan, 'outputBase' | 'runtime'>, kind: TTesseractOutputKind) {
    return listTesseractPassOutputs(plan).indexOf(`${plan.outputBase}.${kind}`);
}

/**
 * The command line for one pass over the page raster the engine has read.
 * Sauvola thresholding binarizes a gray or color page; a page the cleanup
 * already made bilevel is read as it is.
 */
export function buildTesseractPassArgv(plan: IOcrPassPlan, raster: {bilevel: boolean}) {
    const {runtime} = plan;
    return [
        BROWSER_OCR_ENGINE_IMAGE_PATH,
        plan.outputBase,
        '-l',
        plan.languages.join('+'),
        '--tessdata-dir',
        BROWSER_OCR_ENGINE_TESSDATA_PATH,
        '--dpi',
        String(runtime.dpi),
        ...(runtime.psm === undefined ? [] : ['--psm', String(runtime.psm)]),
        ...plan.initVariables.flatMap(([name, value]) => ['-c', `${name}=${value}`]),
        ...(runtime.thresholdingMethod === 'sauvola' && !raster.bilevel ? ['-c', 'thresholding_method=2'] : []),
        ...(runtime.outputs.tsv ? ['-c', 'tessedit_create_tsv=1'] : []),
        ...(runtime.outputs.pdf ? ['-c', 'tessedit_create_pdf=1', '-c', 'textonly_pdf=1'] : []),
        ...(runtime.outputs.hocr ? ['-c', 'tessedit_create_hocr=1', '-c', `hocr_char_boxes=${runtime.hocrCharBoxes ? 1 : 0}`] : []),
    ];
}
