import { describe, expect, it } from 'vitest';
import { parseBrowserSearchWorkerRequest } from '@app/platform/browser-api/browserSearchWorker.types';
import { parseBrowserPdfCombineWorkerRequest } from '@contracts/browserPdfCombineWorker';

describe('browser worker request parsers', () => {
    it('parses and rejects browser search worker requests', () => {
        const request = {
            id: 1,
            type: 'matchPageText',
            payload: {
                text: 'alpha beta',
                query: 'beta',
                options: {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
                maxMatches: 2,
            },
        };
        expect(parseBrowserSearchWorkerRequest(request)).toEqual(request);

        expect(
            parseBrowserSearchWorkerRequest({
                ...request,
                payload: {
                    ...request.payload,
                    maxMatches: 0,
                },
            }),
        ).toBeNull();
        // The worker opens no documents.
        expect(
            parseBrowserSearchWorkerRequest({
                id: 3,
                type: 'streamDocumentText',
                payload: { pdfPath: '/tmp/stream.pdf' },
            }),
        ).toBeNull();
    });

    it('parses and rejects browser PDF combine worker requests', () => {
        const data = new Uint8Array([1, 2, 3]);
        expect(
            parseBrowserPdfCombineWorkerRequest({
                id: 4,
                type: 'combinePdfs',
                payload: {
                    inputs: [
                        {
                            fileName: 'a.pdf',
                            data,
                        },
                    ],
                    wasmImagePreprocessing: {
                        jpegQuality: 75,
                        ppiCap: 300,
                        pageSpecs: [
                            {
                                kind: 'layered-color',
                                pageSize: {
                                    widthPoints: 310.32,
                                    heightPoints: 471.84,
                                },
                                background: {
                                    fileName: 'background.ppm',
                                    data,
                                },
                                mask: {
                                    fileName: 'mask.pbm',
                                    data,
                                },
                                foregroundColor: [128, 16, 16],
                            },
                        ],
                    },
                },
            }),
        ).toEqual({
            id: 4,
            type: 'combinePdfs',
            payload: {
                inputs: [
                    {
                        fileName: 'a.pdf',
                        data,
                    },
                ],
                wasmImagePreprocessing: {
                    jpegQuality: 75,
                    ppiCap: 300,
                    pageSpecs: [
                        {
                            kind: 'layered-color',
                            pageSize: {
                                widthPoints: 310.32,
                                heightPoints: 471.84,
                            },
                            background: {
                                fileName: 'background.ppm',
                                data,
                            },
                            mask: {
                                fileName: 'mask.pbm',
                                data,
                            },
                            foregroundColor: [128, 16, 16],
                        },
                    ],
                },
            },
        });

        expect(
            parseBrowserPdfCombineWorkerRequest({
                id: 5,
                type: 'combinePdfs',
                payload: {
                    inputs: [
                        {
                            fileName: 'a.pdf',
                            data: [1, 2, 3],
                        },
                    ],
                },
            }),
        ).toBeNull();

        expect(
            parseBrowserPdfCombineWorkerRequest({
                id: 6,
                type: 'combinePdfs',
                payload: {
                    inputs: [
                        {
                            fileName: 'a.pdf',
                            data,
                        },
                    ],
                    wasmImagePreprocessing: {
                        pageSpecs: [
                            {
                                kind: 'layered-color',
                                pageSize: {
                                    widthPoints: 72,
                                    heightPoints: 72,
                                },
                                background: {
                                    fileName: 'background.ppm',
                                    data,
                                },
                                mask: {
                                    fileName: 'mask.pbm',
                                    data,
                                },
                            },
                        ],
                    },
                },
            }),
        ).toBeNull();
    });

    it('parses the Optimize page kinds only with the options desktop gives them', () => {
        const image = {
            fileName: 'page.pgm',
            data: new Uint8Array([1]),
        };
        const pageSize = {
            widthPoints: 72,
            heightPoints: 72,
        };
        const parse = (spec: Record<string, unknown>) =>
            parseBrowserPdfCombineWorkerRequest({
                id: 7,
                type: 'combinePdfs',
                payload: {
                    inputs: [],
                    wasmImagePreprocessing: {
                        pageSpecs: [
                            {
                                pageSize,
                                image,
                                ...spec,
                            },
                        ],
                    },
                },
            });

        expect(parse({ kind: 'image-bw' })).not.toBeNull();
        expect(
            parse({
                kind: 'image-bw',
                ppiCap: 0,
            }),
        ).not.toBeNull();
        expect(
            parse({
                kind: 'image-jpeg-with-flate-fallback',
                jpegQuality: 82,
            }),
        ).not.toBeNull();
        for (const spec of [
            {
                kind: 'image-bw',
                jpegQuality: 60,
            },
            {
                kind: 'image-bw',
                ppiCap: 300,
            },
            { kind: 'image-jpeg-with-flate-fallback' },
            {
                kind: 'image-jpeg-with-flate-fallback',
                jpegQuality: 0,
            },
            {
                kind: 'image-jpeg-with-flate-fallback',
                jpegQuality: 82,
                ppiCap: 200,
            },
            {
                kind: 'image-bw',
                image: undefined,
            },
        ]) {
            expect(parse(spec)).toBeNull();
        }
    });
});
