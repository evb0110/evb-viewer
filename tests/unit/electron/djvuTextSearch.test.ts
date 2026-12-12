import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createDjvuLibreEngine, type TDjvuLibreModuleFactory } from '@djvu-core/djvuLibreEngine';
import { mainJobBroker } from '@electron/resources/jobBroker';

const mocks = vi.hoisted(() => ({ runDjvuEngine: vi.fn() }));

vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({ runDjvuEngine: mocks.runDjvuEngine }));

const { addDjvuMatchGeometry, detectDjvuHasText, djvuSearchDocument, readDjvuPageText } =
    await import('@electron/features/djvu/main/textSearch');

describe('DjVu text search (DjVuLibre WASM)', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('attaches word boxes mapped into top-left page coordinates', async () => {
        mocks.runDjvuEngine.mockResolvedValueOnce({
            text: 'Late Needle',
            pageWidth: 1000,
            pageHeight: 2000,
            zones: [
                {
                    type: 'word',
                    lineId: 1,
                    xmin: 10,
                    ymin: 1500,
                    xmax: 130,
                    ymax: 1600,
                    text: 'Late',
                },
                {
                    type: 'word',
                    lineId: 1,
                    xmin: 150,
                    ymin: 1500,
                    xmax: 350,
                    ymax: 1600,
                    text: 'Needle',
                },
            ],
        });
        mocks.runDjvuEngine.mockResolvedValueOnce({
            width: 1000,
            height: 2000,
            rawWidth: 1000,
            rawHeight: 2000,
            dpi: 300,
            rotation: 0,
            pageType: 'bitonal',
        });

        const results = await addDjvuMatchGeometry('/library/book.djvu', [
            {
                pageNumber: requirePageNumber(2),
                pageMatchIndex: 0,
                matchIndex: 0,
                startOffset: 5,
                endOffset: 11,
                excerpt: {
                    prefix: false,
                    suffix: false,
                    before: 'Late ',
                    match: 'Needle',
                    after: '',
                },
            },
        ]);

        expect(mocks.runDjvuEngine).toHaveBeenCalledWith(
            {
                type: 'getPageText',
                djvuPath: '/library/book.djvu',
                pageNumber: 2,
                includeZones: true,
            },
            expect.anything(),
        );
        expect(mocks.runDjvuEngine).toHaveBeenCalledWith(
            {
                type: 'getPageInfo',
                djvuPath: '/library/book.djvu',
                pageNumber: 2,
            },
            expect.anything(),
        );
        expect(results).toMatchObject([
            {
                pageNumber: 2,
                pageWidth: 1000,
                pageHeight: 2000,
                rotation: 0,
                words: [
                    {
                        text: 'Needle',
                        x: 150,
                        y: 400,
                        width: 200,
                        height: 100,
                    },
                ],
            },
        ]);
    });

    it('detects source text and propagates errors instead of treating unreadable text as empty', async () => {
        mocks.runDjvuEngine.mockResolvedValueOnce(true);
        await expect(detectDjvuHasText('/library/book.djvu', undefined, undefined, { memoryAdmissionTimeoutMs: null })).resolves.toBe(true);

        mocks.runDjvuEngine.mockResolvedValueOnce(false);
        await expect(detectDjvuHasText('/library/empty.djvu', undefined, undefined, { memoryAdmissionTimeoutMs: null })).resolves.toBe(
            false,
        );

        mocks.runDjvuEngine.mockRejectedValueOnce(new Error('DjVuText.corrupt_chunk'));
        await expect(detectDjvuHasText('/library/corrupt.djvu', undefined, undefined, { memoryAdmissionTimeoutMs: null })).rejects.toThrow(
            'DjVuText.corrupt_chunk',
        );
    });

    it('reads single-page text under mainJobBroker and preserves line breaks and Unicode', async () => {
        let activeDuringCall = -1;
        mocks.runDjvuEngine.mockImplementationOnce(async () => {
            activeDuringCall = mainJobBroker.getSnapshot().active;
            return {
                text: 'Third Привет\nNextLine',
                pageWidth: 1000,
                pageHeight: 2000,
                zones: [
                    {
                        type: 'word',
                        lineId: 1,
                        xmin: 0,
                        ymin: 1800,
                        xmax: 200,
                        ymax: 1900,
                        text: 'Third',
                    },
                    {
                        type: 'word',
                        lineId: 1,
                        xmin: 220,
                        ymin: 1800,
                        xmax: 500,
                        ymax: 1900,
                        text: 'Привет',
                    },
                    {
                        type: 'word',
                        lineId: 2,
                        xmin: 0,
                        ymin: 1600,
                        xmax: 300,
                        ymax: 1700,
                        text: 'NextLine',
                    },
                ],
            };
        });

        const text = await readDjvuPageText('/library/book.djvu', 3);
        expect(text).toBe('Third Привет\nNextLine');
        expect(activeDuringCall).toBe(1);
        expect(mainJobBroker.getSnapshot().active).toBe(0);
    });

    it('handles invalid, empty, out-of-range, corrupt, and aborted single-page reads', async () => {
        await expect(readDjvuPageText('/library/book.djvu', 0)).resolves.toBe('');
        await expect(readDjvuPageText('/library/book.djvu', -2)).resolves.toBe('');
        await expect(readDjvuPageText('/library/book.djvu', 1.5)).resolves.toBe('');
        await expect(readDjvuPageText('/library/book.djvu', Number.NaN)).resolves.toBe('');
        await expect(readDjvuPageText('/library/book.djvu', 2_147_483_648)).resolves.toBe('');
        await expect(readDjvuPageText('/library/book.djvu', Number.MAX_SAFE_INTEGER)).resolves.toBe('');
        expect(mocks.runDjvuEngine).not.toHaveBeenCalled();

        mocks.runDjvuEngine.mockResolvedValueOnce({
            text: '',
            pageWidth: 0,
            pageHeight: 0,
            zones: [],
        });
        await expect(readDjvuPageText('/library/book.djvu', 2)).resolves.toBe('');

        mocks.runDjvuEngine.mockRejectedValueOnce(new Error('Page 99 is out of bounds'));
        await expect(readDjvuPageText('/library/book.djvu', 99)).resolves.toBe('');

        mocks.runDjvuEngine.mockRejectedValueOnce(new Error('Failed to open document'));
        await expect(readDjvuPageText('/library/corrupt.djvu', 1)).rejects.toThrow('Failed to open document');

        const controller = new AbortController();
        controller.abort();
        await expect(readDjvuPageText('/library/book.djvu', 1, controller.signal)).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('matches full-stream djvuSearchDocument output on a real multi-page DjVu fixture via WASM', async () => {
        const engine = createDjvuLibreEngine({
            loadEngine: async () => {
                const [imported, wasmBytes] = await Promise.all([
                    import(pathToFileURL(resolve(process.cwd(), 'public/wasm/evb-djvulibre.mjs')).href) as Promise<{
                        default: TDjvuLibreModuleFactory;
                    }>,
                    readFile(resolve(process.cwd(), 'public/wasm/evb-djvulibre.wasm')),
                ]);
                return {
                    factory: imported.default,
                    module: await WebAssembly.compile(wasmBytes),
                };
            },
        });
        const fixturePath = resolve('tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu');
        const fixtureBytes = new Uint8Array(await readFile(fixturePath));
        const docHandle = await engine.openDocument({ initBytes: fixtureBytes });

        try {
            mocks.runDjvuEngine.mockImplementation(async (request: { type: string; pageNumber?: number; includeZones?: boolean }) => {
                if (request.type === 'getDocInfo') {
                    return {
                        ...(await docHandle.getDocInfo()),
                        sourceDpi: 72,
                    };
                }
                if (request.type === 'getPageText') {
                    return docHandle.getPageText(request.pageNumber!, { includeZones: Boolean(request.includeZones) });
                }
                if (request.type === 'hasText') {
                    return docHandle.hasText();
                }
                throw new Error(`Unexpected request: ${request.type}`);
            });

            const searchDoc = await djvuSearchDocument(fixturePath);
            const streamedPages = new Map<number, string>();
            for await (const page of searchDoc.readPages(new AbortController().signal, undefined, () => {})) {
                streamedPages.set(page.pageNumber, page.text);
            }

            const page1 = await readDjvuPageText(fixturePath, 1);
            const page2 = await readDjvuPageText(fixturePath, 2);
            const page3OutOfRange = await readDjvuPageText(fixturePath, 3);

            expect(page1).toBe(streamedPages.get(1));
            expect(page1).toBe('djvuwin');
            expect(page2).toBe(streamedPages.get(2));
            expect(page2).toBe('');
            expect(page3OutOfRange).toBe('');
            expect(await detectDjvuHasText(fixturePath, undefined, undefined, { memoryAdmissionTimeoutMs: null })).toBe(true);
        } finally {
            docHandle.close();
        }
    });

    it('handles mixed-orientation pages, empty/reversed boxes, plain-text fallback, non-cancel info errors, and abort', async () => {
        mocks.runDjvuEngine.mockImplementation(async (request: { type: string; pageNumber?: number }) => {
            if (request.type === 'getPageText' && request.pageNumber === 1) {
                return {
                    text: 'bad MARKER tail',
                    pageWidth: 280,
                    pageHeight: 110,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 40,
                            ymin: 20,
                            xmax: 20,
                            ymax: 30,
                            text: 'bad',
                        },
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 45,
                            ymin: 94,
                            xmax: 105,
                            ymax: 116,
                            text: 'MARKER',
                        },
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 110,
                            ymin: 94,
                            xmax: 110,
                            ymax: 116,
                            text: 'tail',
                        },
                    ],
                };
            }
            if (request.type === 'getPageInfo' && request.pageNumber === 1) {
                return {
                    width: 140,
                    height: 300,
                    rawWidth: 300,
                    rawHeight: 140,
                    dpi: 100,
                    rotation: 270,
                    pageType: 'compound',
                };
            }
            if (request.type === 'getPageText' && request.pageNumber === 2) {
                return {
                    text: 'Plain fallback hit',
                    pageWidth: 0,
                    pageHeight: 0,
                    zones: [],
                };
            }
            if (request.type === 'getPageText' && request.pageNumber === 3) {
                return {
                    text: 'Unreadable info',
                    pageWidth: 300,
                    pageHeight: 140,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 10,
                            ymin: 10,
                            xmax: 50,
                            ymax: 30,
                            text: 'Unreadable',
                        },
                    ],
                };
            }
            if (request.type === 'getPageInfo' && request.pageNumber === 3) {
                throw new Error('corrupt INFO chunk');
            }
            throw new Error(`Unexpected request: ${JSON.stringify(request)}`);
        });

        const baseResults = [
            {
                pageNumber: requirePageNumber(1),
                pageMatchIndex: 0,
                matchIndex: 0,
                startOffset: 0,
                endOffset: 15,
                excerpt: {
                    prefix: false,
                    suffix: false,
                    before: '',
                    match: 'bad MARKER tail',
                    after: '',
                },
            },
            {
                pageNumber: requirePageNumber(1),
                pageMatchIndex: 1,
                matchIndex: 1,
                startOffset: 4,
                endOffset: 10,
                excerpt: {
                    prefix: false,
                    suffix: false,
                    before: 'bad ',
                    match: 'MARKER',
                    after: ' tail',
                },
            },
            {
                pageNumber: requirePageNumber(2),
                pageMatchIndex: 0,
                matchIndex: 2,
                startOffset: 0,
                endOffset: 5,
                excerpt: {
                    prefix: false,
                    suffix: false,
                    before: '',
                    match: 'Plain',
                    after: ' fallback hit',
                },
            },
            {
                pageNumber: requirePageNumber(3),
                pageMatchIndex: 0,
                matchIndex: 3,
                startOffset: 0,
                endOffset: 10,
                excerpt: {
                    prefix: false,
                    suffix: false,
                    before: '',
                    match: 'Unreadable',
                    after: ' info',
                },
            },
        ];

        const results = await addDjvuMatchGeometry('/library/mixed.djvu', baseResults);
        // Page 1 gets one getPageInfo call for both matches; page 2 has no zones so skips getPageInfo.
        expect(mocks.runDjvuEngine.mock.calls.filter(([req]) => req.type === 'getPageInfo').map(([req]) => req.pageNumber)).toEqual([1, 3]);
        // Reversed ('bad') and zero-width ('tail') boxes are skipped while MARKER stays aligned.
        expect(results[0]?.words).toEqual([
            {
                text: 'MARKER',
                x: 45,
                y: 24,
                width: 60,
                height: 22,
            },
        ]);
        expect(results[0]?.rotation).toBe(90);
        expect(results[1]?.words).toEqual(results[0]?.words);
        // Page 2 plain-text fallback and page 3 corrupt INFO preserve textual hits without geometry.
        expect(results[2]).toEqual(baseResults[2]);
        expect(results[3]).toEqual(baseResults[3]);

        // Abort during getPageInfo propagates instead of falling back to geometry-less hits.
        const controller = new AbortController();
        mocks.runDjvuEngine.mockImplementation(async (request: { type: string }) => {
            if (request.type === 'getPageText') {
                return {
                    text: 'MARKER',
                    pageWidth: 300,
                    pageHeight: 140,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 45,
                            ymin: 94,
                            xmax: 105,
                            ymax: 116,
                            text: 'MARKER',
                        },
                    ],
                };
            }
            controller.abort();
            throw new DOMException('Aborted', 'AbortError');
        });
        await expect(addDjvuMatchGeometry('/library/abort.djvu', [baseResults[0]!], controller.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });

        // Pages whose only zones are wholly left of the image keep textual hits and skip getPageInfo.
        const offPageRequests: string[] = [];
        mocks.runDjvuEngine.mockImplementation(async (request: { type: string }) => {
            offPageRequests.push(request.type);
            if (request.type === 'getPageText') {
                return {
                    text: 'MARKER',
                    pageWidth: 300,
                    pageHeight: 140,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: -100,
                            ymin: 94,
                            xmax: -40,
                            ymax: 116,
                            text: 'MARKER',
                        },
                    ],
                };
            }
            throw new Error(`Unexpected request: ${request.type}`);
        });
        const offPageResults = await addDjvuMatchGeometry('/library/off-page.djvu', [baseResults[0]!]);
        expect(offPageResults).toEqual([baseResults[0]!]);
        expect(offPageRequests).toEqual(['getPageText']);
    });
});
