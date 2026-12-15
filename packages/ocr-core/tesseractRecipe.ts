import {
    BROWSER_OCR_ENGINE_IMAGE_PATH,
    BROWSER_OCR_ENGINE_TESSDATA_PATH,
    createOcrPassInitKey,
    type IOcrPassPlan,
} from '@contracts/browserOcrEngine';
import type { IOcrSearchablePdfOptions } from '@contracts/electronApiOcr';
import { AGENT_OCR_PAGE_SEGMENTATION_MODES, isSupportedPageSegmentationMode } from '@contracts/agentOcr';
import { withOcrModelSublanguages, type TOcrModelCode } from '@contracts/ocrLanguages';
import { resolveTesseractLanguageConfig, type TTesseractVariable } from '@ocr-core/resolveTesseractLanguageConfig';

/**
 * The Tesseract command line every OCR pass runs, on desktop and in the
 * browser: the same program compiled to WebAssembly, run by
 * `createTesseractEngine`. Both hosts plan their passes here so they recognize
 * with identical settings: Tesseract's library defaults differ from its
 * command line's, so a host that configured the engine itself would read
 * differently.
 */

export interface ITesseractPassRequest {
    /** Tesseract writes its hOCR to `<outputBase>.hocr`. */
    outputBase: string;
    languages: readonly string[];
    dpi: number;
    options?: IOcrSearchablePdfOptions | undefined;
    /**
     * Each character's box and the alternatives Tesseract weighed for it, as
     * early-print reading needs them; otherwise the hOCR stops at words.
     */
    characters?: boolean;
}

function shouldPreserveDictionaries(options: IOcrSearchablePdfOptions | undefined) {
    return options?.qualityProfile === 'accurate';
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
        ...(psm === undefined ? {} : { psm }),
        ...(options?.qualityProfile === 'poor-scan' ? { thresholdingMethod: 'sauvola' as const } : {}),
    };
}

/**
 * One pass as the engine runs it: every pass writes hOCR. Its languages,
 * mounted models and Init variables make its `initKey`: a worker keeps one
 * warm instance per key and changes only the per-call parameters (`runtime`)
 * between calls on it. The character alternatives (`lstm_choice_mode`) must
 * reach every sub-language, which only Init does, so a pass that reads
 * characters has its own key; its character boxes are a per-call switch.
 */
export function createTesseractPassPlan(request: ITesseractPassRequest): IOcrPassPlan {
    const recipe = resolveTesseractRecipe(request.languages, request.options);
    const initVariables: TTesseractVariable[] = [
        ...recipe.initVariables,
        ...(request.characters ? [['lstm_choice_mode', '2'] as const] : []),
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
            ...(recipe.psm === undefined ? {} : { psm: recipe.psm }),
            ...(recipe.thresholdingMethod === undefined ? {} : { thresholdingMethod: recipe.thresholdingMethod }),
            hocrCharBoxes: request.characters === true,
        },
        outputBase: request.outputBase,
    };
}

/** The file a pass writes, whose bytes the engine returns as the pass's one output. */
export function tesseractPassOutputPath(plan: Pick<IOcrPassPlan, 'outputBase'>) {
    return `${plan.outputBase}.hocr`;
}

/**
 * The command line for one pass over the page raster the engine has read.
 * Sauvola thresholding binarizes a gray or color page; a page the cleanup
 * already made bilevel is read as it is.
 */
export function buildTesseractPassArgv(plan: IOcrPassPlan, raster: { bilevel: boolean; threads?: number | undefined }) {
    const { runtime } = plan;
    const threads = typeof raster.threads === 'number' && Number.isSafeInteger(raster.threads) && raster.threads > 1 ? raster.threads : 1;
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
        '-c',
        'tessedit_create_hocr=1',
        '-c',
        `hocr_char_boxes=${runtime.hocrCharBoxes ? 1 : 0}`,
        ...(threads > 1 ? ['-c', `evb_num_threads=${threads}`] : []),
    ];
}
