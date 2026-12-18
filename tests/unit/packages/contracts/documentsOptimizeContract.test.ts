import { describe, expect, it } from 'vitest';
import { DOCUMENT_FILES_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import {
    PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
} from '@contracts/electronApiDocuments';

const feature = DOCUMENT_FILES_PLATFORM_FEATURE;
const codec = (method: keyof typeof feature.invokeChannels) => {
    const channel = feature.invokeChannels[method];
    const found = feature.ipcCodecs[channel];
    if (!found) {
        throw new Error(`no codec for ${method}`);
    }
    return found;
};
const accepts = (run: () => unknown) => {
    try {
        run();
        return true;
    } catch {
        return false;
    }
};

const validation = {
    isValid: true,
    tool: 'native',
    errors: [],
    warnings: [],
};
const diagnostics = {
    replacedPages: 2,
    recompressedImages: 3,
    flateConvertedImages: 1,
    losslessJpegStripped: 0,
    losslessBilevelReencoded: 4,
    thumbnailsStripped: 0,
    changedPageNumbers: [1, 4],
};
const sizes = {
    preset: 'custom',
    originalBytes: 2000,
    optimizedBytes: 1200,
    optimizedPages: 2,
    pageCount: 5,
};

describe('optimize options across IPC', () => {
    const decodeArgs = codec('prepareOptimizedPdfCandidate').decodeArgs;

    it.each([
        { preset: 'ultra' },
        { preset: 'custom', settings: { colorMode: 'sepia' } },
        { preset: 'custom', settings: { maxDpi: Number.NaN } },
        { preset: 'custom', settings: { imageScale: '0.5' } },
        { preset: 'custom', settings: { jpegQuality: '80' } },
        { preset: 'custom', settings: { stripThumbnails: 1 } },
        { preset: 'custom', settings: { linearize: true } },
        { preset: 'custom', settings: { maxDpi: undefined } },
        { preset: 'custom', settings: { unexpected: true } },
        { preset: 'custom', settings: null },
    ])('refuses malformed options %#', (options) => {
        expect(accepts(() => decodeArgs(['/tmp/fixture.pdf', options]))).toBe(false);
    });
});

describe('optimize candidate results', () => {
    const decodeResult = codec('prepareOptimizedPdfCandidate').decodeResult;

    it.each([
        { outcome: 'ready', validation, ...sizes },
        { outcome: 'ready', candidateId: '', validation, ...sizes },
        { outcome: 'ready', candidateId: 'c'.repeat(129), validation, ...sizes },
        { outcome: 'ready', candidateId: 'candidate-1', validation: null, ...sizes },
        { outcome: 'saved', validation, ...sizes },
        { outcome: 'not-smaller', validation: null, ...sizes, preset: 'ultra' },
        { outcome: 'not-smaller', validation: null, ...sizes, diagnostics: { ...diagnostics, replacedPages: -1 } },
        {
            outcome: 'not-smaller',
            validation: null,
            ...sizes,
            diagnostics: {
                ...diagnostics,
                changedPageNumbers: Array.from({ length: PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS + 1 }, (_, index) => index + 1),
            },
        },
        { outcome: 'not-smaller', validation: null, ...sizes, diagnostics: { ...diagnostics, changedPageNumbers: [0] } },
    ])('refuses a malformed candidate result %#', (result) => {
        expect(accepts(() => decodeResult(result))).toBe(false);
    });
});

describe('optimize inspection, save, discard, cancel and preview', () => {
    it('requires a source revision and scopes cancellation to a draft request ID', () => {
        const capture = codec('capturePdfOptimizeDraftSample');
        const cancel = codec('cancelPdfOptimizeDraftSample');
        const args = ['/tmp/fixture.pdf', 2, 'optimize-draft-1', 'revision-1'];
        expect(capture.decodeArgs(args)).toEqual(args);
        for (const invalid of [args.slice(0, 3), [args[0], 0, ...args.slice(2)], [...args.slice(0, 2), '', args[3]]]) {
            expect(accepts(() => capture.decodeArgs(invalid))).toBe(false);
        }
        expect(cancel.decodeArgs([args[2]])).toEqual([args[2]]);
        expect(accepts(() => cancel.decodeArgs([args[2], args[0]]))).toBe(false);

        const sample = { pageNumber: 2, dpi: 96, width: 768, height: 512, png: new Uint8Array(8) };
        expect(capture.decodeResult(sample)).toEqual(sample);
        expect(accepts(() => capture.decodeResult({ ...sample, width: 769 }))).toBe(false);
        expect(accepts(() => capture.decodeResult({ ...sample, png: new Uint8Array(PDF_OPTIMIZE_PREVIEW_MAX_BYTES + 1) }))).toBe(false);
    });

    it('bounds a preview pair by dimension and total bytes', () => {
        const decode = codec('renderOptimizedPdfPreviewPair').decodeResult;
        const pair = {
            pageNumber: 1,
            width: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
            height: 800,
            originalPng: new Uint8Array(16),
            optimizedPng: new Uint8Array(8),
        };
        expect(decode(pair)).toEqual(pair);
        expect(decode(null)).toBeNull();
        expect(accepts(() => decode({ ...pair, width: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION + 1 }))).toBe(false);
        expect(accepts(() => decode({ ...pair, height: 0 }))).toBe(false);
        expect(accepts(() => decode({ ...pair, optimizedPng: [1, 2] }))).toBe(false);
        expect(
            accepts(() =>
                decode({
                    ...pair,
                    originalPng: new Uint8Array(PDF_OPTIMIZE_PREVIEW_MAX_BYTES / 2),
                    optimizedPng: new Uint8Array(PDF_OPTIMIZE_PREVIEW_MAX_BYTES / 2 + 1),
                }),
            ),
        ).toBe(false);
    });
});
