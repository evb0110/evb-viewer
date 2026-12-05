import {describe, expect, it} from 'vitest';
import * as v from 'valibot';
import {DOCUMENT_FILES_PLATFORM_FEATURE} from '@contracts/documentsPlatformFeature';
import {
    PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS,
    PDF_OPTIMIZE_PRESETS,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
    PDF_OPTIMIZE_PROGRESS_SCHEMA,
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
    tool: 'qpdf',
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
    linearizeRequested: true,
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

    it('accepts every preset, with or without setting overrides', () => {
        for (const preset of PDF_OPTIMIZE_PRESETS) {
            expect(decodeArgs(['/tmp/fixture.pdf', {preset}])).toEqual(['/tmp/fixture.pdf', {preset}, undefined, undefined]);
        }
        const settings = {
            mode: 'lossy',
            maxDpi: null,
            imageScale: 0.75,
            jpegQuality: 70,
            colorMode: 'blackAndWhite',
            scope: 'embeddedImagesOnly',
            recompressFlateImages: false,
            losslessImageOptimization: true,
            stripThumbnails: true,
            linearize: true,
        };
        expect(decodeArgs(['/tmp/fixture.pdf', {preset: 'custom', settings}, 'optimize-1'])).toEqual([
            '/tmp/fixture.pdf',
            {preset: 'custom', settings},
            'optimize-1',
            undefined,
        ]);
        expect(decodeArgs(['/tmp/fixture.pdf', {preset: 'custom', settings: {maxDpi: 5000}}])[1]).toEqual({
            preset: 'custom',
            settings: {maxDpi: 5000},
        });
    });

    it.each([
        {preset: 'ultra'},
        {preset: 'custom', settings: {colorMode: 'sepia'}},
        {preset: 'custom', settings: {maxDpi: Number.NaN}},
        {preset: 'custom', settings: {imageScale: '0.5'}},
        {preset: 'custom', settings: {jpegQuality: '80'}},
        {preset: 'custom', settings: {linearize: 1}},
        {preset: 'custom', settings: {maxDpi: undefined}},
        {preset: 'custom', settings: {unexpected: true}},
        {preset: 'custom', settings: null},
    ])('refuses malformed options %#', (options) => {
        expect(accepts(() => decodeArgs(['/tmp/fixture.pdf', options]))).toBe(false);
    });

    it('keeps the existing optimize-as-copy arguments', () => {
        expect(codec('optimizePdfAsCopy').decodeArgs(['/tmp/fixture.pdf', {preset: 'balancedScanned'}])).toEqual([
            '/tmp/fixture.pdf',
            {preset: 'balancedScanned'},
            undefined,
            undefined,
        ]);
    });
});

describe('optimize candidate results', () => {
    const decodeResult = codec('prepareOptimizedPdfCandidate').decodeResult;

    it('accepts a ready candidate with its id, validation and diagnostics', () => {
        const ready = {outcome: 'ready', candidateId: 'candidate-1', validation, ...sizes, diagnostics};
        expect(decodeResult(ready)).toEqual(ready);
    });

    it('accepts results that staged nothing', () => {
        for (const outcome of ['not-smaller', 'invalid', 'cancelled']) {
            const result = {outcome, validation: null, ...sizes};
            expect(decodeResult(result)).toEqual(result);
        }
    });

    it.each([
        {outcome: 'ready', validation, ...sizes},
        {outcome: 'ready', candidateId: '', validation, ...sizes},
        {outcome: 'ready', candidateId: 'c'.repeat(129), validation, ...sizes},
        {outcome: 'ready', candidateId: 'candidate-1', validation: null, ...sizes},
        {outcome: 'saved', validation, ...sizes},
        {outcome: 'not-smaller', validation: null, ...sizes, preset: 'ultra'},
        {outcome: 'not-smaller', validation: null, ...sizes, diagnostics: {...diagnostics, replacedPages: -1}},
        {
            outcome: 'not-smaller',
            validation: null,
            ...sizes,
            diagnostics: {
                ...diagnostics,
                changedPageNumbers: Array.from({length: PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS + 1}, (_, index) => index + 1),
            },
        },
        {outcome: 'not-smaller', validation: null, ...sizes, diagnostics: {...diagnostics, changedPageNumbers: [0]}},
    ])('refuses a malformed candidate result %#', (result) => {
        expect(accepts(() => decodeResult(result))).toBe(false);
    });

    it('extends the saved result with diagnostics and an adoption failure, keeping old results valid', () => {
        const decodeSaved = codec('saveOptimizedPdfCandidate').decodeResult;
        const saved = {outcome: 'saved', path: '/tmp/optimized.pdf', validation, ...sizes};
        expect(decodeSaved(saved)).toEqual(saved);
        expect(decodeSaved({...saved, diagnostics, adoptionFailed: true})).toEqual({...saved, diagnostics, adoptionFailed: true});
        expect(codec('optimizePdfAsCopy').decodeResult(saved)).toEqual(saved);
        expect(accepts(() => decodeSaved({...saved, adoptionFailed: 'yes'}))).toBe(false);
    });
});

describe('optimize inspection, save, discard, cancel and preview', () => {
    const inspection = {
        fileBytes: 4096,
        pageCount: 2,
        bytesBreakdown: {
            jpegImages: 2000,
            flateOrRawImages: 0,
            monochromeImages: 0,
            otherImages: 0,
            fonts: 500,
            contentStreams: 100,
            thumbnails: 0,
            other: 50,
        },
        isPartial: false,
        imageSummary: {
            imageCount: 2,
            jpegCount: 2,
            flateOrRawCount: 0,
            monochromeCount: 0,
            minDpi: 200,
            maxDpi: 300,
            medianDpi: 250,
        },
        pageSummary: {
            scannedEligiblePages: 2,
            mixedPages: 0,
            vectorOrTextOnlyPages: 0,
        },
    };

    it('reads an inspection as the page-ops report without its format, plus the file size', () => {
        const decode = codec('inspectPdfForOptimization');
        expect(decode.decodeArgs(['/tmp/fixture.pdf'])).toEqual(['/tmp/fixture.pdf', undefined]);
        expect(decode.decodeResult(inspection)).toEqual(inspection);
        expect(decode.decodeResult({...inspection, samplePageNumber: 2})).toEqual({...inspection, samplePageNumber: 2});
        expect(accepts(() => decode.decodeResult({...inspection, samplePageNumber: 0}))).toBe(false);
        expect(accepts(() => decode.decodeResult({...inspection, fileBytes: -1}))).toBe(false);
        expect(accepts(() => decode.decodeResult({pageCount: 2}))).toBe(false);
    });

    it('takes a candidate id for save, discard and preview, and a request id for cancel', () => {
        expect(codec('saveOptimizedPdfCandidate').decodeArgs(['/tmp/fixture.pdf', 'candidate-1'])).toEqual([
            '/tmp/fixture.pdf',
            'candidate-1',
            undefined,
        ]);
        expect(codec('discardOptimizedPdfCandidate').decodeArgs(['candidate-1'])).toEqual(['candidate-1']);
        expect(codec('discardOptimizedPdfCandidate').decodeResult(true)).toBe(true);
        expect(codec('cancelPdfOptimize').decodeArgs(['optimize-1'])).toEqual(['optimize-1']);
        expect(codec('cancelPdfOptimize').decodeResult({canceled: true})).toEqual({canceled: true});
        expect(codec('renderOptimizedPdfPreviewPair').decodeArgs(['/tmp/fixture.pdf', 'candidate-1', 3])).toEqual([
            '/tmp/fixture.pdf',
            'candidate-1',
            3,
        ]);
        for (const args of [
            ['/tmp/fixture.pdf', '', 3],
            ['/tmp/fixture.pdf', 'candidate-1', 0],
            ['/tmp/fixture.pdf', 'candidate-1', 1.5],
            ['relative.pdf', 'candidate-1', 1],
        ]) {
            expect(accepts(() => codec('renderOptimizedPdfPreviewPair').decodeArgs(args))).toBe(false);
        }
        expect(accepts(() => codec('discardOptimizedPdfCandidate').decodeArgs([42]))).toBe(false);
    });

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

        const sample = {pageNumber: 2, dpi: 96, width: 768, height: 512, png: new Uint8Array(8)};
        expect(capture.decodeResult(sample)).toEqual(sample);
        expect(accepts(() => capture.decodeResult({...sample, width: 769}))).toBe(false);
        expect(accepts(() => capture.decodeResult({...sample, png: new Uint8Array(PDF_OPTIMIZE_PREVIEW_MAX_BYTES + 1)}))).toBe(false);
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
        expect(accepts(() => decode({...pair, width: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION + 1}))).toBe(false);
        expect(accepts(() => decode({...pair, height: 0}))).toBe(false);
        expect(accepts(() => decode({...pair, optimizedPng: [1, 2]}))).toBe(false);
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

    it('declares the browser save preparation as a direct local method and the rest as optional where implemented', () => {
        const methods = feature.methods;
        expect(methods.prepareSaveOptimizedPdfCandidate).toMatchObject({lazy: 'direct', optionalWhenImplemented: true});
        expect(methods.prepareSaveOptimizedPdfCandidate).toHaveProperty('local');
        for (const name of [
            'inspectPdfForOptimization',
            'prepareOptimizedPdfCandidate',
            'saveOptimizedPdfCandidate',
            'discardOptimizedPdfCandidate',
            'cancelPdfOptimize',
            'renderOptimizedPdfPreviewPair',
        ] as const) {
            expect(methods[name]).toMatchObject({
                optionalWhenImplemented: true,
                lazy: 'forwarded',
                browser: {method: name},
                main: {method: name, context: 'sender'},
            });
        }
    });
});

describe('optimize progress', () => {
    it('accepts every preset and phase', () => {
        for (const preset of PDF_OPTIMIZE_PRESETS) {
            for (const phase of ['preparing', 'rendering', 'assembling', 'compressingImages', 'optimizing', 'validating', 'complete']) {
                const progress = {requestId: 'optimize-1', preset, phase, processed: 1, total: 2, percent: 50};
                expect(v.parse(PDF_OPTIMIZE_PROGRESS_SCHEMA, progress)).toEqual(progress);
            }
        }
    });
});
