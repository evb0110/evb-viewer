import { existsSync } from 'node:fs';
import { join, sep, resolve } from 'node:path';
import type { IPdfPageTextOptions, IPdfPageTextSource, IPdfRawTextContent } from '@pdf-core/pdfPageText';

// Differential tests read the pinned development dependency directly. These
// fonts and decoders are never resolved by the application.
const PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES = 128 * 1024 * 1024;

interface IPdfjsOraclePageLike {
    readonly view?: unknown;
    getTextContent(params?: {
        includeMarkedContent?: boolean | undefined;
        disableNormalization?: boolean | undefined;
        textBox?: 'view' | 'media' | undefined;
        applyActualText?: boolean | undefined;
        includeAnnotationText?: boolean | undefined;
        includeCharMetrics?: boolean | undefined;
    }): Promise<unknown>;
    getStructTree?(): Promise<unknown>;
}

/**
 * Adapts a test-only PDF.js `PDFPageProxy` to `IPdfPageTextSource`: PDF.js only
 * accepts `'view'` and `'media'` for `textBox`, whereas our native engine also
 * supports `'visible'` (OCG and clip filtering).
 */
export function asPdfjsOracleTextSource(page: IPdfjsOraclePageLike): IPdfPageTextSource {
    return {
        get view() {
            return page.view;
        },
        getTextContent(options?: IPdfPageTextOptions) {
            if (!options) {
                return page.getTextContent() as Promise<IPdfRawTextContent>;
            }
            const mappedTextBox: 'view' | 'media' | undefined = options.textBox === 'visible' ? 'view' : options.textBox;
            return page.getTextContent({
                ...(options.includeMarkedContent !== undefined ? { includeMarkedContent: options.includeMarkedContent } : {}),
                ...(options.disableNormalization !== undefined ? { disableNormalization: options.disableNormalization } : {}),
                ...(mappedTextBox !== undefined ? { textBox: mappedTextBox } : {}),
                ...(options.applyActualText !== undefined ? { applyActualText: options.applyActualText } : {}),
                ...(options.includeAnnotationText !== undefined ? { includeAnnotationText: options.includeAnnotationText } : {}),
                ...(options.includeCharMetrics !== undefined ? { includeCharMetrics: options.includeCharMetrics } : {}),
            }) as Promise<IPdfRawTextContent>;
        },
        ...(page.getStructTree ? { getStructTree: () => page.getStructTree!() } : {}),
    };
}

function resolvePdfjsNodeOracleAssetUrls(assetRoot: string) {
    const directory = (name: string) => {
        const assetDir = join(assetRoot, name);
        if (!existsSync(assetDir)) {
            throw new Error(`PDF.js asset directory is missing: ${assetDir}`);
        }
        return assetDir.endsWith(sep) ? `${assetDir.slice(0, -1)}/` : `${assetDir}/`;
    };
    return {
        standardFontDataUrl: directory('standard_fonts'),
        cMapUrl: directory('cmaps'),
        wasmUrl: directory('wasm'),
        iccUrl: directory('iccs'),
    };
}

export function createPdfjsNodeDocumentOptions(assetRoot = resolve('node_modules/pdfjs-dist')) {
    return {
        verbosity: 0,
        ...resolvePdfjsNodeOracleAssetUrls(assetRoot),
        cMapPacked: true,
        useSystemFonts: false,
        useWorkerFetch: false,
        canvasMaxAreaInBytes: PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES,
    };
}
