import type { IPdfOptimizeOptions, IPdfOptimizeProgress, IPdfOptimizeSettings, TPdfOptimizePreset } from '@contracts/electronApiDocuments';
import type { IPdfValidationResult } from '@contracts/pdfConformance';

// Initial form values for the dialog and its draft preview. The engine applies
// presets and bounds independently to the request when producing a candidate.
export const PDF_OPTIMIZE_DPI_BOUNDS = { min: 72, max: 600 } as const;
export const PDF_OPTIMIZE_QUALITY_BOUNDS = { min: 30, max: 95 } as const;
const highQuality = {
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
} as const satisfies Readonly<IPdfOptimizeSettings>;

export const PDF_OPTIMIZE_PRESET_SETTINGS = {
    lossless: { ...highQuality, mode: 'lossless', maxDpi: null, recompressFlateImages: false },
    highQuality,
    balancedScanned: { ...highQuality, maxDpi: 200, jpegQuality: 72 },
    smallScanned: { ...highQuality, maxDpi: 150, jpegQuality: 58, colorMode: 'grayscale' },
    blackAndWhite: { ...highQuality, jpegQuality: 65, colorMode: 'blackAndWhite' },
} as const satisfies Readonly<Record<Exclude<TPdfOptimizePreset, 'custom'>, Readonly<IPdfOptimizeSettings>>>;

export function resolvePdfOptimizeSettings({ preset, settings }: IPdfOptimizeOptions): IPdfOptimizeSettings {
    const base = preset === 'custom' ? (settings?.mode === 'lossless' ? 'lossless' : 'highQuality') : preset;
    return { ...PDF_OPTIMIZE_PRESET_SETTINGS[base], ...settings };
}

export const PDF_OPTIMIZE_PASS_TIMEOUT_MS = 30 * 60 * 1000;

export function optimizeValidation(error: string | null, warnings: string[]): IPdfValidationResult {
    return { isValid: error === null, tool: 'native', errors: error === null ? [] : [error], warnings };
}

/** Translate the engine's two ticks per page and four closing steps into dialog phases. */
export function optimizeProgress(
    context: Pick<IPdfOptimizeProgress, 'preset' | 'requestId'>,
    emit?: (progress: IPdfOptimizeProgress) => void,
) {
    let last = -1;
    function send(phase: IPdfOptimizeProgress['phase'], processed: number, total: number, percent: number) {
        emit?.({ requestId: context.requestId, preset: context.preset, phase, processed, total, percent });
    }
    send('preparing', 0, 1, 0);
    return (completed: number, total: number) => {
        if (completed <= last) {
            return;
        }
        last = completed;
        const pages = (total - 4) / 2;
        if (completed <= total - 4) {
            send(
                completed % 2 === 1 || completed === 0 ? 'rendering' : 'assembling',
                Math.ceil(completed / 2),
                pages,
                pages > 0 ? Math.floor((80 * (3 * Math.ceil(completed / 2) + Math.floor(completed / 2))) / (4 * pages)) : 0,
            );
        } else if (completed === total - 3) {
            send('compressingImages', pages, pages, 80);
        } else if (completed === total - 2) {
            send('optimizing', pages, pages, 85);
        } else if (completed === total - 1) {
            send('validating', pages, pages, 90);
        } else {
            send('complete', 1, 1, 100);
        }
    };
}
