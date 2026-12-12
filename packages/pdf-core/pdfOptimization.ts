import type {
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizeProgress,
    IPdfOptimizeSettings,
    TPdfOptimizePreset,
} from '@contracts/electronApiDocuments';
import { clamp } from 'es-toolkit';

/**
 * Optimize PDF's policy, shared by desktop and the browser: what each preset
 * does, how far a reader's settings may go, what a page renders at, how it
 * re-encodes pages and images, when a re-encoding is worth keeping, how long
 * each step may take, and how far the bar has moved.
 */

/**
 * How a raster preset re-encodes a page. Pages are rendered as Netpbm so the
 * image combiner, not the renderer, chooses the stored encoding: JPEG pages
 * are written as one gray channel when the render is gray, and black-and-white
 * pages are binarized with scan cleanup's illumination normalization and
 * Sauvola threshold and stored as lossless 1-bit.
 */
export type TRasterPageEncoding =
    | {
          kind: 'jpeg';
          quality: number;
          grayscale: boolean;
      }
    | { kind: 'black-and-white' };

/** DPI a reader may ask pages and images to keep. */
export const PDF_OPTIMIZE_DPI_BOUNDS = {
    min: 72,
    max: 600,
} as const;
/** JPEG quality a reader may ask for. */
export const PDF_OPTIMIZE_QUALITY_BOUNDS = {
    min: 30,
    max: 95,
} as const;
/** Uniform pixel downscale factor a reader may ask for. */
export const PDF_OPTIMIZE_SCALE_BOUNDS = {
    min: 0.25,
    max: 1,
} as const;

/** A lossless rewrite replaces its source only when strictly smaller. */
export const LOSSLESS_MAX_BYTE_RATIO = 1;
/**
 * A lossy re-encoding replaces a page or image only when that saves at least
 * a tenth of its bytes: a smaller gain is not worth replacing its own image
 * with a lossy one.
 */
export const LOSSY_MAX_BYTE_RATIO = 0.9;
/** The lossy ratio, under the name the page and image passes read it by. */
export const MAX_BYTE_RATIO = LOSSY_MAX_BYTE_RATIO;

/** Every named preset's settings; `custom` starts from one of them. */
export const PDF_OPTIMIZE_PRESET_SETTINGS: Readonly<Record<Exclude<TPdfOptimizePreset, 'custom'>, Readonly<IPdfOptimizeSettings>>> = {
    lossless: {
        mode: 'lossless',
        maxDpi: null,
        imageScale: 1,
        jpegQuality: 78,
        colorMode: 'original',
        scope: 'all',
        recompressFlateImages: false,
        losslessImageOptimization: true,
        stripThumbnails: false,
        linearize: false,
    },
    highQuality: {
        mode: 'lossy',
        maxDpi: 300,
        imageScale: 1,
        jpegQuality: 78,
        colorMode: 'original',
        scope: 'all',
        recompressFlateImages: true,
        losslessImageOptimization: true,
        stripThumbnails: false,
        linearize: false,
    },
    balancedScanned: {
        mode: 'lossy',
        maxDpi: 200,
        imageScale: 1,
        jpegQuality: 72,
        colorMode: 'original',
        scope: 'all',
        recompressFlateImages: true,
        losslessImageOptimization: true,
        stripThumbnails: false,
        linearize: false,
    },
    smallScanned: {
        mode: 'lossy',
        maxDpi: 150,
        imageScale: 1,
        jpegQuality: 58,
        colorMode: 'grayscale',
        scope: 'all',
        recompressFlateImages: true,
        losslessImageOptimization: true,
        stripThumbnails: false,
        linearize: false,
    },
    // One DPI for 1-bit scan pages and the images other pages draw.
    blackAndWhite: {
        mode: 'lossy',
        maxDpi: 300,
        imageScale: 1,
        jpegQuality: 65,
        colorMode: 'blackAndWhite',
        scope: 'all',
        recompressFlateImages: true,
        losslessImageOptimization: true,
        stripThumbnails: false,
        linearize: false,
    },
};

/** An Optimize run's settings, expanded from its preset, bounded, and turned into what each pass reads. */
export interface IResolvedPdfOptimizeSettings extends IPdfOptimizeSettings {
    preset: TPdfOptimizePreset;
    /** The byte ratio a replacement page or image must reach. */
    maxByteRatio: number;
    /** How embedded images are recompressed: a black-and-white run keeps photos in gray rather than binarizing them. */
    imageColorMode: 'original' | 'grayscale';
    /**
     * How scan pages are rendered again: their DPI cap (see
     * `resolveEffectiveRenderDpi`) and encoding. Null when no page is
     * rendered: lossless runs and runs limited to embedded images.
     */
    pageRaster: {
        maxDpi: number | null;
        encoding: TRasterPageEncoding;
    } | null;
    /** The closing qpdf pass (`getQpdfOptimizeRewriteArgs`). */
    qpdf: {
        compressStreams: boolean;
        linearize: boolean;
    };
}

function resolveRasterPageEncoding(settings: Pick<IPdfOptimizeSettings, 'colorMode' | 'jpegQuality'>): TRasterPageEncoding {
    if (settings.colorMode === 'blackAndWhite') {
        return { kind: 'black-and-white' };
    }
    return {
        kind: 'jpeg',
        quality: settings.jpegQuality,
        grayscale: settings.colorMode === 'grayscale',
    };
}

function boundDpi(value: number | null | undefined, fallback: number | null) {
    if (value === null) {
        return null;
    }
    if (value === undefined || !Number.isFinite(value)) {
        return fallback;
    }
    return clamp(Math.round(value), PDF_OPTIMIZE_DPI_BOUNDS.min, PDF_OPTIMIZE_DPI_BOUNDS.max);
}

function boundQuality(value: number | undefined, fallback: number) {
    if (value === undefined || !Number.isFinite(value)) {
        return fallback;
    }
    return clamp(Math.round(value), PDF_OPTIMIZE_QUALITY_BOUNDS.min, PDF_OPTIMIZE_QUALITY_BOUNDS.max);
}

function boundScale(value: number | undefined, fallback: number) {
    if (value === undefined || !Number.isFinite(value)) {
        return fallback;
    }
    return clamp(Math.round(value * 100) / 100, PDF_OPTIMIZE_SCALE_BOUNDS.min, PDF_OPTIMIZE_SCALE_BOUNDS.max);
}

/**
 * The one place Optimize options become settings: the preset's settings with
 * the reader's overrides on top, DPI and quality held to their bounds, and
 * lossless runs cleared of what only a lossy run uses. `custom` starts from
 * `highQuality`, or from `lossless` when its settings ask for lossless.
 */
export function resolvePdfOptimizeSettings(options: IPdfOptimizeOptions): IResolvedPdfOptimizeSettings {
    const overrides = options.settings ?? {};
    const base =
        options.preset === 'custom'
            ? PDF_OPTIMIZE_PRESET_SETTINGS[overrides.mode === 'lossless' ? 'lossless' : 'highQuality']
            : PDF_OPTIMIZE_PRESET_SETTINGS[options.preset];
    const merged: IPdfOptimizeSettings = {
        ...base,
        ...overrides,
        maxDpi: boundDpi(overrides.maxDpi, base.maxDpi),
        imageScale: boundScale(overrides.imageScale, base.imageScale),
        jpegQuality: boundQuality(overrides.jpegQuality, base.jpegQuality),
    };
    const settings: IPdfOptimizeSettings =
        merged.mode === 'lossless'
            ? {
                  ...merged,
                  maxDpi: null,
                  imageScale: 1,
                  colorMode: 'original',
                  recompressFlateImages: false,
              }
            : merged;
    return {
        ...settings,
        preset: options.preset,
        maxByteRatio: settings.mode === 'lossless' ? LOSSLESS_MAX_BYTE_RATIO : LOSSY_MAX_BYTE_RATIO,
        imageColorMode: settings.colorMode === 'original' ? 'original' : 'grayscale',
        pageRaster:
            settings.mode === 'lossy' && settings.scope === 'all'
                ? {
                      maxDpi: settings.maxDpi,
                      encoding: resolveRasterPageEncoding(settings),
                  }
                : null,
        qpdf: {
            compressStreams: true,
            linearize: settings.linearize,
        },
    };
}

/**
 * The DPI to render a scan page at: its source DPI capped at `targetMaxDpi`,
 * so a page is never rendered finer than it was scanned. User-entered caps are
 * bounded to `PDF_OPTIMIZE_DPI_BOUNDS`, while a measured source DPI is kept as
 * is so low-DPI scans are never upscaled and high-DPI scans are not resampled
 * under Keep original (oversized renders remain bounded by the raster host's
 * pixel and dimension limits). Null when neither is known: the page keeps its
 * content.
 */
export function resolveEffectiveRenderDpi(targetMaxDpi: number | null, sourceDpi: number | null | undefined, imageScale = 1) {
    const source = typeof sourceDpi === 'number' && Number.isFinite(sourceDpi) && sourceDpi > 0 ? sourceDpi : null;
    const target =
        targetMaxDpi !== null && Number.isFinite(targetMaxDpi) && targetMaxDpi > 0
            ? clamp(Math.round(targetMaxDpi), PDF_OPTIMIZE_DPI_BOUNDS.min, PDF_OPTIMIZE_DPI_BOUNDS.max)
            : null;
    const scale = boundScale(imageScale, 1);
    const dpi = source !== null && target !== null ? Math.min(source * scale, target) : source !== null ? source * scale : target;
    if (dpi === null) {
        return null;
    }
    const floored = Math.floor(dpi);
    return floored >= 1 ? floored : null;
}

/** Images below this share of the bytes leave little for a lossy preset to save. */
const RECOMMEND_MIN_IMAGE_BYTE_SHARE = 0.4;
/** One-bit images at or above this share of the image bytes gain most from lossless JBIG2. */
const RECOMMEND_MONOCHROME_IMAGE_BYTE_SHARE = 0.5;
/** Scan pages at or above this share of the pages make a scanned document. */
const RECOMMEND_SCANNED_PAGE_SHARE = 0.5;

/**
 * The preset to suggest for an inspected document. It never suggests one that
 * changes color (`smallScanned`, `blackAndWhite`): that is the reader's call.
 * Documents whose bytes are mostly text, fonts or one-bit images get
 * `lossless`; mostly scanned ones `balancedScanned`; and other documents with
 * images `highQuality`.
 */
export function recommendPdfOptimizePreset(inspection: IPdfOptimizeInspection): TPdfOptimizePreset {
    const { bytesBreakdown, imageSummary, pageSummary, pageCount } = inspection;
    const imageBytes =
        bytesBreakdown.jpegImages + bytesBreakdown.flateOrRawImages + bytesBreakdown.monochromeImages + bytesBreakdown.otherImages;
    const totalBytes = imageBytes + bytesBreakdown.fonts + bytesBreakdown.contentStreams + bytesBreakdown.thumbnails + bytesBreakdown.other;
    if (pageCount === 0 || imageSummary.imageCount === 0 || imageBytes === 0) {
        return 'lossless';
    }
    if (imageBytes < totalBytes * RECOMMEND_MIN_IMAGE_BYTE_SHARE) {
        return 'lossless';
    }
    if (bytesBreakdown.monochromeImages >= imageBytes * RECOMMEND_MONOCHROME_IMAGE_BYTE_SHARE) {
        return 'lossless';
    }
    if (pageSummary.scannedEligiblePages >= pageCount * RECOMMEND_SCANNED_PAGE_SHARE) {
        return 'balancedScanned';
    }
    return 'highQuality';
}

/** Desktop renders ten pages per pdftoppm run; the browser renders one page per step. */
export const PDF_OPTIMIZE_RENDER_TIMEOUT_MS = 15 * 60 * 1000;
/** One image-combine encode of rendered pages. */
export const PDF_OPTIMIZE_ENCODE_TIMEOUT_MS = 5 * 60 * 1000;
/** One page-replacement or image-recompression pass over the document. */
export const PDF_OPTIMIZE_PASS_TIMEOUT_MS = 30 * 60 * 1000;

/**
 * The bar's share for each stage. Rendering and assembling pages is most of
 * the work and advances per page; placing the pages, the structure pass and
 * the validity check that follow have no count, so the dialog shows their
 * elapsed time instead.
 */
const OPTIMIZE_PAGE_WORK_PERCENT = 80;
const OPTIMIZE_RENDER_WEIGHT = 3;
const OPTIMIZE_ASSEMBLE_WEIGHT = 1;
const OPTIMIZE_STAGE_PERCENT = {
    preparing: 0,
    compressingImages: OPTIMIZE_PAGE_WORK_PERCENT,
    optimizing: 85,
    validating: 90,
    complete: 100,
} as const;

/** Pages rendered and assembled so far; they only grow, so the bar only moves forward. */
export interface IPdfOptimizePageWork {
    total: number;
    rendered: number;
    assembled: number;
}

/** Percent of the whole optimization, not of the current stage. */
export function resolvePdfOptimizePercent(phase: IPdfOptimizeProgress['phase'], pages?: IPdfOptimizePageWork) {
    if (phase !== 'rendering' && phase !== 'assembling') {
        return OPTIMIZE_STAGE_PERCENT[phase];
    }
    if (pages === undefined || pages.total <= 0) {
        return OPTIMIZE_STAGE_PERCENT.preparing;
    }
    const work = OPTIMIZE_RENDER_WEIGHT * pages.rendered + OPTIMIZE_ASSEMBLE_WEIGHT * pages.assembled;
    const totalWork = (OPTIMIZE_RENDER_WEIGHT + OPTIMIZE_ASSEMBLE_WEIGHT) * pages.total;
    return Math.min(OPTIMIZE_PAGE_WORK_PERCENT, Math.floor((OPTIMIZE_PAGE_WORK_PERCENT * work) / totalWork));
}
