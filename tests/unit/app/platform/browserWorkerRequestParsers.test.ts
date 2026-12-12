import { describe, expect, it } from 'vitest';
import * as v from 'valibot';
import { parseBrowserSearchWorkerRequest } from '@app/platform/browser-api/browserSearchWorker.types';
import { parseBrowserPdfCombineWorkerRequest } from '@contracts/browserPdfCombineWorker';
import { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS, parseBrowserPageOpsWorkerRequest } from '@contracts/browserPageOpsWorker';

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

    it('parses and rejects browser page operation worker requests', () => {
        const data = new Uint8Array([1, 2, 3]);
        const blobSource = new Blob([data]);

        // Whole-PDF rotate/crop/removeCrop byte-buffer ops were replaced by incremental OPFS mutations.
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 6,
                type: 'rotate',
                payload: {
                    data,
                    pages: [1],
                    angle: 90,
                },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 7,
                type: 'crop',
                payload: {
                    data,
                    pages: [1],
                    margins: {
                        top: 1,
                        bottom: 2,
                        left: 3,
                        right: 4,
                    },
                },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 8,
                type: 'removeCrop',
                payload: {
                    data,
                    pages: [1],
                },
            }),
        ).toBeNull();

        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 19,
                type: 'appendAdmission',
                payload: { source: blobSource },
            }),
        ).toEqual({
            id: 19,
            type: 'appendAdmission',
            payload: { source: blobSource },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 20,
                type: 'appendAdmission',
                payload: { source: data },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 201,
                type: 'repairPageTree',
                payload: { source: blobSource },
            }),
        ).toEqual({
            id: 201,
            type: 'repairPageTree',
            payload: { source: blobSource },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 202,
                type: 'repairPageTree',
                payload: { source: data },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 203,
                type: 'printAppearances',
                payload: { source: blobSource },
            }),
        ).toEqual({
            id: 203,
            type: 'printAppearances',
            payload: { source: blobSource },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 204,
                type: 'printAppearances',
                payload: { source: data },
            }),
        ).toBeNull();
        const rasterRequest = { pageNumber: 3, dpi: 150, renderBox: 'cropBox', maxPixels: 4_000_000 } as const;
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 21,
                type: 'renderScanCleanupRaster',
                payload: { source: blobSource, sessionId: 9, request: rasterRequest },
            }),
        ).toEqual({
            id: 21,
            type: 'renderScanCleanupRaster',
            payload: { source: blobSource, sessionId: 9, request: rasterRequest },
        });
        const ocrRaster = {
            id: 24,
            type: 'renderScanCleanupRaster',
            payload: {
                source: blobSource,
                request: { ...rasterRequest, renderBox: 'viewport', includeAnnotations: true, nativeSamplesOnly: true },
            },
        };
        expect(parseBrowserPageOpsWorkerRequest(ocrRaster)).toEqual(ocrRaster);
        // A raster reads its document by range: session 0 is the engine's one-shot open, never named, and
        // a document in the request buffer is refused.
        for (const [id, payload] of [
            [22, { source: blobSource, sessionId: 0, request: rasterRequest }],
            [23, { data, request: rasterRequest }],
        ] as const) {
            expect(parseBrowserPageOpsWorkerRequest({ id, type: 'renderScanCleanupRaster', payload })).toBeNull();
        }

        expect(
            parseBrowserPdfCombineWorkerRequest({
                id: 13,
                type: 'combinePdfs',
                payload: {
                    inputs: [
                        {
                            fileName: 'page.ppm',
                            data,
                        },
                    ],
                    wasmImagePreprocessing: {
                        pageSpecs: [
                            {
                                kind: 'image',
                                pageSize: {
                                    widthPoints: 72,
                                    heightPoints: 72,
                                },
                                image: {
                                    fileName: 'page.ppm',
                                    data,
                                },
                            },
                        ],
                    },
                },
            }),
        ).toMatchObject({
            id: 13,
            type: 'combinePdfs',
            payload: { wasmImagePreprocessing: { pageSpecs: [{ kind: 'image' }] } },
        });

        const catalogSource = new Blob([data]);
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 9,
                type: 'readCatalog',
                payload: { source: catalogSource },
            }),
        ).toEqual({
            id: 9,
            type: 'readCatalog',
            payload: { source: catalogSource },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 10,
                type: 'conformance',
                payload: { source: catalogSource },
            }),
        ).toEqual({
            id: 10,
            type: 'conformance',
            payload: { source: catalogSource },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 14,
                type: 'readPageSizes',
                payload: { source: catalogSource },
            }),
        ).toEqual({
            id: 14,
            type: 'readPageSizes',
            payload: { source: catalogSource },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 15,
                type: 'readPageSizes',
                payload: { source: data },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 16,
                type: 'getPageGeometry',
                payload: {
                    source: catalogSource,
                    pageNumber: 2,
                },
            }),
        ).toEqual({
            id: 16,
            type: 'getPageGeometry',
            payload: {
                source: catalogSource,
                pageNumber: 2,
            },
        });
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 17,
                type: 'getPageGeometry',
                payload: {
                    data,
                    pageNumber: 2,
                },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 18,
                type: 'getPageGeometry',
                payload: {
                    source: catalogSource,
                    pageNumber: 0,
                },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 181,
                type: 'readPageDisplayList',
                payload: {
                    source: catalogSource,
                    pageNumber: 2,
                },
            }),
        ).toEqual({
            id: 181,
            type: 'readPageDisplayList',
            payload: {
                source: catalogSource,
                pageNumber: 2,
            },
        });
        for (const badPayload of [
            { data, pageNumber: 2 },
            { source: data, pageNumber: 2 },
            { source: catalogSource, pageNumber: 0 },
            { source: catalogSource, pageNumber: -1 },
            { source: catalogSource, pageNumber: 1.5 },
            { source: catalogSource, pageNumber: Number.NaN },
            { source: catalogSource },
            { source: catalogSource, pageNumber: 2, extra: true },
        ]) {
            expect(
                parseBrowserPageOpsWorkerRequest({
                    id: 182,
                    type: 'readPageDisplayList',
                    payload: badPayload,
                }),
            ).toBeNull();
        }
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, { commands: [] }).success).toBe(true);
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, { commands: null }).success).toBe(true);
        expect(
            v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, {
                status: 'failed',
                error: { code: 'too-large', message: 'display list exceeded budget' },
            }).success,
        ).toBe(true);
        for (const malformedResult of [
            null,
            [],
            {},
            { commands: undefined },
            { commands: 'not-a-list' },
            { commands: {} },
            { commands: null, extra: true },
            { commands: null, status: 'failed' },
        ]) {
            expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, malformedResult).success).toBe(false);
        }
        const validDecodeRequest = {
            id: 183,
            type: 'decodePageImage' as const,
            payload: {
                source: catalogSource,
                request: { pageNumber: 2, resource: 'Im0', width: 16, height: 8 },
            },
        };
        expect(parseBrowserPageOpsWorkerRequest(validDecodeRequest)).toEqual(validDecodeRequest);
        const bound = { ...validDecodeRequest, viewerSourceId: 42 };
        expect(parseBrowserPageOpsWorkerRequest(bound)).toEqual(bound);
        expect(parseBrowserPageOpsWorkerRequest({ ...bound, viewerSourceId: -1 })).toBeNull();
        // Resource decodes never participate in a page tile render.
        expect(parseBrowserPageOpsWorkerRequest({ ...validDecodeRequest, tileRenderId: 1 })).toBeNull();
        const tile = {
            ...validDecodeRequest,
            tileRenderId: 7,
            payload: {
                source: catalogSource,
                request: { pageNumber: 2, width: 16, height: 8, matrix: [1, 0, 0, 1, 0, 0], opaque: true, intent: 'print' },
            },
        };
        expect(parseBrowserPageOpsWorkerRequest(tile)).toEqual(tile);
        for (const tileRenderId of [0, 1.5, -1, Number.NaN, '7']) {
            expect(parseBrowserPageOpsWorkerRequest({ ...tile, tileRenderId })).toBeNull();
        }
        for (const badPayload of [
            { data, request: { pageNumber: 2, resource: 'Im0', width: 16, height: 8 } },
            { source: data, request: { pageNumber: 2, resource: 'Im0', width: 16, height: 8 } },
            { source: catalogSource, request: { pageNumber: 0, resource: 'Im0', width: 16, height: 8 } },
            { source: catalogSource, request: { pageNumber: 2, resource: '', width: 16, height: 8 } },
            { source: catalogSource, request: { pageNumber: 2, resource: 'Im0', width: 0, height: 8 } },
            { source: catalogSource, request: { pageNumber: 2, resource: 'Im0', width: 4097, height: 4097 } },
            { source: catalogSource, request: { pageNumber: 2, resource: 'Im0', width: 16, height: 8, extra: true } },
            { source: catalogSource, request: { pageNumber: 2, resource: 'Im0', width: 16, height: 8 }, extra: true },
        ]) {
            expect(
                parseBrowserPageOpsWorkerRequest({
                    id: 184,
                    type: 'decodePageImage',
                    payload: badPayload,
                }),
            ).toBeNull();
        }
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.decodePageImage, { pixels: new Uint8Array(16) }).success).toBe(true);
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.decodePageImage, { pixels: null }).success).toBe(true);
        expect(
            v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.decodePageImage, {
                status: 'failed',
                error: { code: 'too-large', message: 'image exceeded budget' },
            }).success,
        ).toBe(true);
        for (const malformedResult of [
            null,
            [],
            {},
            { pixels: new Uint8Array(0) },
            { pixels: new Uint8Array(5) },
            { pixels: 'not-bytes' },
            { pixels: null, extra: true },
            { pixels: null, status: 'failed' },
        ]) {
            expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.decodePageImage, malformedResult).success).toBe(false);
        }
        const validViewerDataRequest = {
            id: 185,
            type: 'readViewerData' as const,
            payload: {
                source: catalogSource,
                query: { kind: 'page' as const, pageNumber: 2 },
            },
        };
        expect(parseBrowserPageOpsWorkerRequest(validViewerDataRequest)).toEqual(validViewerDataRequest);
        for (const badPayload of [
            { data, query: { kind: 'document' } },
            { source: data, query: { kind: 'document' } },
            { source: catalogSource, query: { kind: 'page', pageNumber: 0 } },
            { source: catalogSource, query: { kind: 'unknown' } },
            { source: catalogSource, query: { kind: 'document', extra: true } },
            { source: catalogSource, query: { kind: 'document' }, extra: true },
        ]) {
            expect(
                parseBrowserPageOpsWorkerRequest({
                    id: 186,
                    type: 'readViewerData',
                    payload: badPayload,
                }),
            ).toBeNull();
        }
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readViewerData, { kind: 'unsupported' }).success).toBe(true);
        expect(
            v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readViewerData, {
                kind: 'document',
                pageCount: 3,
                hasLabels: false,
                hasDestinations: true,
            }).success,
        ).toBe(true);
        expect(
            v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readViewerData, {
                status: 'failed',
                error: { code: 'too-large', message: 'viewer data exceeded budget' },
            }).success,
        ).toBe(true);
        for (const malformedResult of [
            null,
            [],
            {},
            { kind: 'document', pageCount: 0, hasLabels: false, hasDestinations: false },
            { kind: 'unsupported', extra: true },
        ]) {
            expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readViewerData, malformedResult).success).toBe(false);
        }
        const source = new Blob([data]);
        const merge = {
            id: 11,
            type: 'pageStructure',
            payload: {
                edit: { kind: 'merge' },
                sources: [source, source],
                output: 'documents/a/r2.pdf',
            },
        };
        expect(parseBrowserPageOpsWorkerRequest(merge)).toEqual(merge);
        expect(
            parseBrowserPageOpsWorkerRequest({
                ...merge,
                payload: { ...merge.payload, sources: [] },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                ...merge,
                payload: { ...merge.payload, edit: { kind: 'delete', pages: [0] } },
            }),
        ).toBeNull();
    });
    it('validates password and print inputs with the shared native contracts', () => {
        const data = new Uint8Array([1]);
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 91,
                type: 'decrypt',
                payload: {
                    source: new Blob([data]),
                    password: '秘密'.repeat(4096),
                },
            }),
        ).toBeNull();
        expect(
            parseBrowserPageOpsWorkerRequest({
                id: 92,
                type: 'printLayout',
                payload: {
                    data,
                    pageNumbers: [0],
                    viewMode: 'facing',
                    orientation: 'landscape',
                },
            }),
        ).toBeNull();
    });
});
