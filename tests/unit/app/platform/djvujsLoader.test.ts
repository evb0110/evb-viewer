import {readFileSync} from 'node:fs';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {requireDocumentRef} from '@contracts/documentRef';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createRequestId} from '@contracts/shared';
import {createDjvuLibreEngine, type TDjvuLibreModuleFactory} from '@djvu-core/djvuLibreEngine';
import {matchPdfSearchPageWindow} from '@pdf-core/pdfSearchCore';
import {
    createFileSystemFileHandle,
    FakeIndexedDbFactory,
    FakeLockManager,
    MemoryStorage,
} from '@tests/unit/app/platform/browserPlatformTestDoubles';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {createBrowserDocumentRef} from '@app/platform/browser/browserDocumentRefs';
import {onBrowserDocumentPersistenceWarning} from '@app/platform/browser/browserDocumentPersistenceWarnings';
import {fileHandleStore} from '@app/platform/browser/browserFileHandleStore';
import {
    BrowserDjvuComponentStorageError,
    computeDjvuIndexDigest,
    DJVU_COMPONENT_DB_NAME,
    DJVU_COMPONENT_STORE_NAME,
    getBrowserDjvuComponentGroup,
    listBrowserDjvuComponentGroupKeys,
    putBrowserDjvuComponentGroup,
} from '@app/platform/browser/browserDjvuComponentStore';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import {
    createDjvuPagePreviewSourceFromPath,
    createDjvuWorkerFromPath,
    getDjvuWorkerPageSizes,
    searchDjvuWorkerText,
} from '@app/platform/browser-api/createDjvuWorkerFromPath';
import {parseDjvuPageHead, readBrowserDjvuSourceLayout, setDjvuWorkerPageSizes} from '@app/platform/browser-api/browserDjvuSource';
import {
    completeBrowserDjvuOpeningLease,
    failBrowserDjvuOpeningLease,
    findIndirectDjvuSelection,
    getBrowserDjvuComponentFiles,
    openPickedIndirectDjvu,
    setBrowserDjvuComponentFiles,
} from '@app/platform/browser-api/browserDjvuComponents';
import {resolveDocumentPageSourceSearchHighlights} from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceSearchHighlights';
import {
    buildSearchMarkerDjvu,
    MEASURED_SEARCH_MARKER_ORIENTATIONS,
    SEARCH_MARKER_RAW_HEIGHT,
    SEARCH_MARKER_RAW_WIDTH,
} from '@tests/helpers/djvuSearchFixture';
import type {IDjvuWorker} from '@app/platform/browser-api/browserDjvuWorkerClient';
import {afterEach, describe, expect, it, vi} from 'vitest';

const workerMocks = vi.hoisted(() => ({createBrowserDjvuWorker: vi.fn()}));

vi.mock('@app/platform/browser-api/browserDjvuWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserDjvuWorkerClient')>()),
    createBrowserDjvuWorker: workerMocks.createBrowserDjvuWorker,
}));

vi.mock('@app/platform/browser-api/matchBrowserSearchPageWindow', () => ({
    matchBrowserSearchPageWindow: vi.fn(async (text, query, options, maxMatches, resultOffset, _budget, signal: AbortSignal) => {
        signal.throwIfAborted();
        return matchPdfSearchPageWindow(text, query, options, maxMatches, resultOffset);
    }),
}));

describe('DjVu document components (DjVuLibre WASM worker source)', () => {
    afterEach(() => {
        vi.clearAllMocks();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    const sizes = [
        {
            width: 640,
            height: 480,
            dpi: 72,
        },
        {
            width: 512,
            height: 512,
            dpi: 300,
        },
    ];
    const index = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/indirect/index.djvu'));
    const bundled = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu'));

    const bundledDirectory = {
        names: ['low-dpi.djvu', 'high-dpi.djvu'],
        flags: [1, 1],
    };

    function installWorkerMock(directory = bundledDirectory) {
        const opened: Array<{
            documentBytes: Uint8Array;
            hasComponents: boolean;
        }> = [];
        const createWorkerInstance = () => ({
            open: vi.fn(async (documentBytes: ArrayBuffer, hasComponents: boolean) => {
                opened.push({
                    documentBytes: new Uint8Array(documentBytes),
                    hasComponents,
                });
            }),
            getComponentDirectory: vi.fn(async () => directory),
            getDocInfo: vi.fn(async () => ({
                pageCount: directory.flags.filter((flag) => (flag & 0x3f) === 1).length,
                isIndirect: true,
                files: [],
            })),
            getPageInfo: vi.fn(async () => ({
                width: 640,
                height: 480,
                dpi: 72,
                rotation: 0,
            })),
            getOutline: vi.fn(async () => []),
            getMetadata: vi.fn(async () => ({})),
            hasText: vi.fn(async () => false),
            getPageText: vi.fn(async () => ({
                text: '',
                pageWidth: 640,
                pageHeight: 480,
                zones: [],
            })),
            renderPageRgba: vi.fn(),
            renderPagePpm: vi.fn(),
            renderPageCompactLayer: vi.fn(),
            terminate: vi.fn(),
        });
        const worker = createWorkerInstance();
        let calls = 0;
        workerMocks.createBrowserDjvuWorker.mockImplementation(() => {
            calls += 1;
            return calls === 1 ? worker : createWorkerInstance();
        });
        return {
            opened,
            worker,
        };
    }

    function stubBrowserSource(bytes: Uint8Array) {
        vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: bytes.length,
            modifiedAt: 1,
        });
        return vi
            .spyOn(browserDocumentStore, 'readRange')
            .mockImplementation(async (_ref, offset, length) => bytes.slice(offset, offset + length));
    }

    it.each([
        {
            name: 'indirect',
            bytes: index,
        },
        {
            name: 'bundled',
            bytes: bundled,
        },
    ])('supplies both $name desktop page geometries', async ({bytes}) => {
        installWorkerMock();
        const electronAPI = createElectronPlatformApiFixture({
            documentFiles: {
                statFile: async () => ({size: bytes.byteLength}),
                readFile: async () => bytes,
                readFileRange: async (_path, start, length) => bytes.slice(start, start + length),
            },
            djvu: {
                getInfo: async () => ({
                    pageCount: 2,
                    sourceDpi: 72,
                    hasBookmarks: false,
                    hasText: true,
                    metadata: {},
                }),
                getPageSourceInfo: async (_path, pageNumber) => ({
                    pageCount: 2,
                    pageNumber: requirePageNumber(pageNumber),
                    pageSize: sizes[pageNumber - 1]!,
                }),
            },
        });
        vi.stubGlobal('window', {electronAPI});
        const source = await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/books/Гиргас.djvu'));
        try {
            for (const pageNumber of [1, 2]) {
                await expect(source.getPageSourceInfo(pageNumber)).resolves.toEqual({
                    pageCount: 2,
                    pageNumber: requirePageNumber(pageNumber),
                    pageSize: sizes[pageNumber - 1],
                });
            }
        } finally {
            source.terminate();
        }
    });

    it('exposes native outline and page text for an indirect desktop DjVu source', async () => {
        const path = requireDocumentRef('/books/indirect/index.djvu');
        const outline = [
            {
                title: 'Глава café',
                pageNumber: requirePageNumber(2),
                children: [],
            },
        ];
        const electronAPI = createElectronPlatformApiFixture({
            documentFiles: {
                statFile: async () => ({size: index.byteLength}),
                readFileRange: async (_path, start, length) => index.slice(start, start + length),
            },
            djvu: {
                getOutline: async (documentRef) => (documentRef === path ? outline : []),
                getPageText: async (documentRef, pageNumber) => (documentRef === path && pageNumber === 2 ? 'Native page text: 続き' : ''),
            },
        });
        vi.stubGlobal('window', {electronAPI});

        const source = await createDjvuPagePreviewSourceFromPath(path);
        try {
            expect(source.getOutline).toBeTypeOf('function');
            expect(source.getPageText).toBeTypeOf('function');
            await expect(source.getOutline!()).resolves.toEqual(outline);
            await expect(source.getPageText!(2)).resolves.toBe('Native page text: 続き');
            expect(() => source.getPageText!(0)).toThrow();
        } finally {
            source.terminate();
        }
    });

    it('refuses a browser index without a sibling-file grant before missing page geometry escapes', async () => {
        installWorkerMock();
        stubBrowserSource(index);
        await expect(createDjvuWorkerFromPath(requireDocumentRef('browser://documents/index.djvu'))).rejects.toMatchObject({
            errorEnvelope: {code: 'djvu-components-required'},
        });
    });

    it('opens a browser index with the sibling files selected beside it', async () => {
        const {opened} = installWorkerMock();
        stubBrowserSource(index);
        const indexRef = requireDocumentRef('browser://documents/index-with-components.djvu');
        const siblings = ['low-dpi.djvu', 'high-dpi.djvu'].map(
            (name) => new File([readFileSync(`tests/fixtures/djvu/sources/indirect/${name}`)], name),
        );
        setBrowserDjvuComponentFiles(indexRef, siblings);
        const worker = await createDjvuWorkerFromPath(indexRef);
        try {
            await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(sizes);
            expect(opened[0]!.documentBytes).toEqual(index);
            expect(opened[0]!.hasComponents).toBe(true);
        } finally {
            worker.terminate();
        }
        await expect(
            findIndirectDjvuSelection([{file: new File([index], 'index.djvu')}, ...siblings.map((file) => ({file}))]),
        ).resolves.toMatchObject({components: siblings});
        await expect(findIndirectDjvuSelection(siblings.map((file) => ({file})))).resolves.toBeNull();
    });

    it.each(['report.pdf', 'photo.png'])('keeps %s out of an indirect DjVu component selection', async (name) => {
        await expect(
            findIndirectDjvuSelection([
                {file: new File([index], 'index.djvu')},
                {file: new File([bundled], 'low-dpi.djvu')},
                {file: new File([Uint8Array.of(1)], name)},
            ]),
        ).resolves.toBeNull();
    });

    it('releases selected component files when their index record is removed', async () => {
        const storage = new MemoryStorage();
        vi.stubGlobal('localStorage', storage);
        vi.stubGlobal('window', {localStorage: storage});
        const ref = await browserDocumentStore.createStoredDocument('index.djvu', index, {
            kind: 'source',
            mimeType: 'image/vnd.djvu',
            saveKind: 'generic',
        });
        const component = new File([bundled], 'low-dpi.djvu');
        setBrowserDjvuComponentFiles(ref, [component]);
        await expect(getBrowserDjvuComponentFiles(ref)?.readComponent(component.name)).resolves.toEqual(bundled);

        await browserDocumentStore.remove(ref);

        await expect(browserDocumentStore.stat(ref)).rejects.toThrow();
        expect(getBrowserDjvuComponentFiles(ref)).toBeNull();
    });

    it('opens a bundled browser DjVu as an index whose pages load by component', async () => {
        const {opened} = installWorkerMock();
        stubBrowserSource(bundled);
        const worker = await createDjvuWorkerFromPath(requireDocumentRef('browser://documents/bundled-components.djvu'));
        try {
            await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(sizes);
            const openCall = opened[0]!;
            expect(openCall.hasComponents).toBe(true);
            const ascii = new TextDecoder('ascii');
            expect(ascii.decode(openCall.documentBytes.subarray(0, 8))).toBe('AT&TFORM');
            expect(ascii.decode(openCall.documentBytes.subarray(12, 20))).toBe('DJVMDIRM');
            expect(openCall.documentBytes[24]! & 0x80).toBe(0);
            expect(openCall.documentBytes.byteLength).toBeLessThan(bundled.byteLength / 10);
        } finally {
            worker.terminate();
        }
    });

    it('reads each bundled component as a standalone DjVu file', async () => {
        const layout = await readBrowserDjvuSourceLayout({
            fileSize: bundled.byteLength,
            readRange: async (offset, length) => bundled.slice(offset, offset + length),
        });
        const second = await layout.readComponent({
            index: 1,
            name: 'high-dpi.djvu',
        });
        expect(second.byteLength).toBe(4 + 8 + 188);
        const ascii = new TextDecoder('ascii');
        expect(ascii.decode(second.subarray(0, 8))).toBe('AT&TFORM');
        expect(ascii.decode(second.subarray(12, 16))).toBe('DJVU');
        const [secondHead] = await layout.readComponentHeads([
            {
                index: 1,
                name: 'high-dpi.djvu',
            },
        ]);
        expect(parseDjvuPageHead(secondHead!, 2)).toEqual(sizes[1]);
    });

    it('reads every page of a document above the former browser page limits', async () => {
        const manyPages = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/browser-boundary-501-pages.djvu'));
        const readRange = vi.fn(async (offset: number, length: number) => manyPages.slice(offset, offset + length));
        const layout = await readBrowserDjvuSourceLayout({
            fileSize: manyPages.byteLength,
            readRange,
        });
        const readsAfterLayout = readRange.mock.calls.length;
        const heads = await layout.readComponentHeads(
            Array.from({length: 501}, (_, index) => ({
                index,
                name: '',
            })),
        );
        expect(readRange.mock.calls.length).toBe(readsAfterLayout);
        expect(heads.map((head, index) => parseDjvuPageHead(head, index + 1))).toEqual(
            Array.from({length: 501}, () => ({
                width: 512,
                height: 512,
                dpi: 300,
            })),
        );
    });

    function buildDjvuPageComponentBytes(
        size: {
            width: number;
            height: number;
            dpi: number;
        },
        includeMagic = false,
    ) {
        const prefix = includeMagic ? 4 : 0;
        const bytes = new Uint8Array(prefix + 30);
        const view = new DataView(bytes.buffer);
        const writeAscii = (offset: number, text: string) => {
            for (let index = 0; index < text.length; index += 1) {
                bytes[offset + index] = text.charCodeAt(index);
            }
        };
        if (includeMagic) {
            writeAscii(0, 'AT&T');
        }
        writeAscii(prefix, 'FORM');
        view.setUint32(prefix + 4, 22);
        writeAscii(prefix + 8, 'DJVUINFO');
        view.setUint32(prefix + 16, 10);
        view.setUint16(prefix + 20, size.width);
        view.setUint16(prefix + 22, size.height);
        bytes[prefix + 24] = 24;
        bytes[prefix + 25] = 0;
        view.setUint16(prefix + 26, size.dpi, true);
        bytes[prefix + 28] = 22;
        bytes[prefix + 29] = 1;
        return bytes;
    }

    function buildSyntheticBundledDjvu(
        components: Array<{
            offset: number;
            size?: {
                width: number;
                height: number;
                dpi: number;
            };
        }>,
        totalSize: number,
    ) {
        const dirmDataLength = 3 + components.length * 4 + 1;
        const dirmPadded = 8 + dirmDataLength + (dirmDataLength & 1);
        const headerBytes = new Uint8Array(16 + dirmPadded);
        const view = new DataView(headerBytes.buffer);
        const writeAscii = (offset: number, text: string) => {
            for (let index = 0; index < text.length; index += 1) {
                headerBytes[offset + index] = text.charCodeAt(index);
            }
        };
        writeAscii(0, 'AT&TFORM');
        view.setUint32(8, totalSize - 12);
        writeAscii(12, 'DJVMDIRM');
        view.setUint32(20, dirmDataLength);
        headerBytes[24] = 0x81;
        view.setUint16(25, components.length);
        for (const [index, component] of components.entries()) {
            view.setUint32(27 + index * 4, component.offset);
        }
        const componentHeads = new Map<number, Uint8Array>();
        for (const component of components) {
            if (component.size) {
                componentHeads.set(component.offset, buildDjvuPageComponentBytes(component.size));
            }
        }
        return {
            fileSize: totalSize,
            readRange(offset: number, length: number) {
                const output = new Uint8Array(length);
                if (offset < headerBytes.byteLength) {
                    const end = Math.min(headerBytes.byteLength, offset + length);
                    output.set(headerBytes.subarray(offset, end), 0);
                }
                for (const [headOffset, headBytes] of componentHeads) {
                    const start = Math.max(offset, headOffset);
                    const end = Math.min(offset + length, headOffset + headBytes.byteLength);
                    if (start < end) {
                        output.set(headBytes.subarray(start - headOffset, end - headOffset), start - offset);
                    }
                }
                return output;
            },
        };
    }

    it('batches multi-page bundled page-table reads, filters DIRM flags, preserves order, and caches results', async () => {
        const expectedSizes = [
            {
                width: 640,
                height: 480,
                dpi: 72,
            },
            {
                width: 800,
                height: 600,
                dpi: 150,
            },
            {
                width: 1024,
                height: 768,
                dpi: 300,
            },
        ];
        const fileSize = 12 * 1024 * 1024;
        const synthetic = buildSyntheticBundledDjvu(
            [
                {offset: 4_500_000},
                {
                    offset: 5_200_000,
                    size: expectedSizes[0]!,
                },
                {offset: 5_210_000},
                {
                    offset: 5_100_000,
                    size: expectedSizes[1]!,
                },
                {
                    offset: 9_800_000,
                    size: expectedSizes[2]!,
                },
            ],
            fileSize,
        );
        installWorkerMock({
            names: ['shared.djbz', 'page-1.djvu', 'thumb.djvu', 'page-2.djvu', 'page-3.djvu'],
            flags: [0, 1, 2, 0x81, 1],
        });
        vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: fileSize,
            modifiedAt: 42,
        });
        let inFlight = 0;
        let maxInFlight = 0;
        const rangeCalls: Array<{
            offset: number;
            length: number;
        }> = [];
        const readRangeSpy = vi.spyOn(browserDocumentStore, 'readRange').mockImplementation(async (_ref, offset, length) => {
            rangeCalls.push({
                offset,
                length,
            });
            inFlight += 1;
            maxInFlight = Math.max(maxInFlight, inFlight);
            await Promise.resolve();
            inFlight -= 1;
            return synthetic.readRange(offset, length);
        });

        const docRef = requireDocumentRef('browser://documents/batched-page-table.djvu');
        const worker = await createDjvuWorkerFromPath(docRef);
        try {
            await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(expectedSizes);
            expect(rangeCalls).toHaveLength(3);
            expect(rangeCalls.slice(1)).toEqual([
                {
                    offset: 5_100_000,
                    length: 100_030,
                },
                {
                    offset: 9_800_000,
                    length: 30,
                },
            ]);
            expect(maxInFlight).toBe(2);
        } finally {
            worker.terminate();
        }

        const callsBeforeCachedOpen = readRangeSpy.mock.calls.length;
        const cachedWorker = await createDjvuWorkerFromPath(docRef);
        try {
            await expect(getDjvuWorkerPageSizes(cachedWorker)).resolves.toEqual(expectedSizes);
            expect(readRangeSpy.mock.calls.length - callsBeforeCachedOpen).toBe(1);
        } finally {
            cachedWorker.terminate();
        }
    });

    async function openWasmSearchWorker(fixtureBytes: Uint8Array) {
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
        const docHandle = await engine.openDocument({initBytes: fixtureBytes});
        const info = await docHandle.getPageInfo(1);
        const getPageInfo = vi.fn((pageNumber: number) => docHandle.getPageInfo(pageNumber));
        const getPageText = vi.fn((pageNumber: number, options?: {includeZones?: boolean}) => docHandle.getPageText(pageNumber, options));
        const worker = {
            getPageInfo,
            getPageText,
            terminate: vi.fn(() => docHandle.close()),
        } as unknown as IDjvuWorker;
        // Browser page table carries upright display dimensions without rotation.
        setDjvuWorkerPageSizes(worker, [
            {
                width: info.width,
                height: info.height,
                dpi: info.dpi,
            },
        ]);
        return {
            docHandle,
            getPageInfo,
            worker,
        };
    }

    it.each(MEASURED_SEARCH_MARKER_ORIENTATIONS)(
        'aligns browser DjVu worker search highlights on real WASM fixture for INFO flag $infoFlag ($djvuRotation° CCW)',
        async ({infoFlag, overlayRotation, renderWidth, renderHeight, inkEdges}) => {
            const {docHandle, getPageInfo, worker} = await openWasmSearchWorker(buildSearchMarkerDjvu(infoFlag));
            try {
                const response = await searchDjvuWorkerText(worker, {
                    query: 'MARKER',
                    matchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: false,
                    },
                    pageCount: 1,
                    requestId: createRequestId(`browser-djvu-rot-${infoFlag}`),
                    signal: new AbortController().signal,
                });

                expect(getPageInfo).toHaveBeenCalledTimes(1);
                expect(getPageInfo).toHaveBeenCalledWith(1);
                expect(response.results).toHaveLength(1);
                const [hit] = response.results;
                expect(hit?.pageWidth).toBe(SEARCH_MARKER_RAW_WIDTH);
                expect(hit?.pageHeight).toBe(SEARCH_MARKER_RAW_HEIGHT);
                expect(hit?.rotation).toBe(overlayRotation);
                expect(hit?.words).toEqual([
                    {
                        text: 'MARKER',
                        x: 45,
                        y: 24,
                        width: 60,
                        height: 22,
                    },
                ]);

                const [highlight] = resolveDocumentPageSourceSearchHighlights({
                    currentResultIndex: 0,
                    pageNumber: 1,
                    results: [
                        {
                            pageIndex: 0,
                            matchIndex: 0,
                            startOffset: hit!.startOffset,
                            endOffset: hit!.endOffset,
                            words: hit!.words!,
                            pageWidth: hit!.pageWidth!,
                            pageHeight: hit!.pageHeight!,
                            rotation: hit!.rotation!,
                        },
                    ],
                });
                expect(highlight!.rect.left * renderWidth).toBeCloseTo(inkEdges.left, 6);
                expect(highlight!.rect.top * renderHeight).toBeCloseTo(inkEdges.top, 6);
                expect((highlight!.rect.left + highlight!.rect.width) * renderWidth).toBeCloseTo(inkEdges.right, 6);
                expect((highlight!.rect.top + highlight!.rect.height) * renderHeight).toBeCloseTo(inkEdges.bottom, 6);
            } finally {
                docHandle.close();
            }
        },
    );

    it.each([MEASURED_SEARCH_MARKER_ORIENTATIONS[0]!, MEASURED_SEARCH_MARKER_ORIENTATIONS[1]!])(
        'uses raw INFO dimensions in browser DjVu search when the text root is smaller than the image (INFO flag $infoFlag)',
        async ({infoFlag, overlayRotation, renderWidth, renderHeight, inkEdges}) => {
            const fixture = buildSearchMarkerDjvu(infoFlag, {
                textRoot: {
                    xmin: 10,
                    ymin: 20,
                    xmax: 290,
                    ymax: 130,
                },
            });
            const {docHandle, worker} = await openWasmSearchWorker(fixture);
            try {
                const rawText = await docHandle.getPageText(1, {includeZones: true});
                expect(rawText.pageWidth).toBe(280);
                expect(rawText.pageHeight).toBe(110);

                const response = await searchDjvuWorkerText(worker, {
                    query: 'MARKER',
                    matchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: false,
                    },
                    pageCount: 1,
                    requestId: createRequestId(`browser-djvu-subroot-${infoFlag}`),
                    signal: new AbortController().signal,
                });

                const [hit] = response.results;
                expect(hit?.pageWidth).toBe(SEARCH_MARKER_RAW_WIDTH);
                expect(hit?.pageHeight).toBe(SEARCH_MARKER_RAW_HEIGHT);
                expect(hit?.rotation).toBe(overlayRotation);
                const [highlight] = resolveDocumentPageSourceSearchHighlights({
                    currentResultIndex: 0,
                    pageNumber: 1,
                    results: [
                        {
                            pageIndex: 0,
                            matchIndex: 0,
                            startOffset: hit!.startOffset,
                            endOffset: hit!.endOffset,
                            words: hit!.words!,
                            pageWidth: hit!.pageWidth!,
                            pageHeight: hit!.pageHeight!,
                            rotation: hit!.rotation!,
                        },
                    ],
                });
                expect(highlight!.rect.left * renderWidth).toBeCloseTo(inkEdges.left, 6);
                expect(highlight!.rect.top * renderHeight).toBeCloseTo(inkEdges.top, 6);
                expect((highlight!.rect.left + highlight!.rect.width) * renderWidth).toBeCloseTo(inkEdges.right, 6);
                expect((highlight!.rect.top + highlight!.rect.height) * renderHeight).toBeCloseTo(inkEdges.bottom, 6);
            } finally {
                docHandle.close();
            }
        },
    );

    it('lazily fetches page info once per matched page, preserves geometry-less hits on unreadable metadata, and propagates abort', async () => {
        const getPageInfo = vi.fn(async (pageNumber: number) => {
            if (pageNumber === 2) {
                return {
                    width: 200,
                    height: 200,
                    rawWidth: 200,
                    rawHeight: 200,
                    dpi: 150,
                    rotation: 90 as const,
                    pageType: 'bitonal' as const,
                };
            }
            if (pageNumber === 4) {
                throw new Error('corrupt INFO header');
            }
            if (pageNumber === 5) {
                return {
                    width: 0,
                    height: 0,
                    rawWidth: 0,
                    rawHeight: 200,
                    dpi: 150,
                    rotation: 0 as const,
                    pageType: 'unknown' as const,
                };
            }
            throw new Error(`Unexpected getPageInfo(${pageNumber})`);
        });
        const getPageText = vi.fn(async (pageNumber: number, options?: {includeZones?: boolean}) => {
            if (pageNumber === 1) {
                return {
                    text: 'Unmatched page',
                    pageWidth: 200,
                    pageHeight: 200,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 10,
                            ymin: 10,
                            xmax: 50,
                            ymax: 30,
                            text: 'Unmatched',
                        },
                    ],
                };
            }
            if (pageNumber === 2) {
                return {
                    text: 'MARKER one\nMARKER two',
                    pageWidth: 180,
                    pageHeight: 180,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 0,
                            ymin: 0,
                            xmax: 0,
                            ymax: 0,
                            text: '',
                        },
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 20,
                            ymin: 140,
                            xmax: 80,
                            ymax: 170,
                            text: 'MARKER',
                        },
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 90,
                            ymin: 140,
                            xmax: 80,
                            ymax: 170,
                            text: 'one',
                        },
                        {
                            type: 'word',
                            lineId: 2,
                            xmin: 20,
                            ymin: 80,
                            xmax: 80,
                            ymax: 110,
                            text: 'MARKER',
                        },
                        {
                            type: 'word',
                            lineId: 2,
                            xmin: 90,
                            ymin: 80,
                            xmax: 130,
                            ymax: 110,
                            text: 'two',
                        },
                    ],
                };
            }
            if (pageNumber === 3) {
                if (options?.includeZones) {
                    throw new Error('zone limit exceeded');
                }
                return {
                    text: 'Plain MARKER fallback',
                    pageWidth: 0,
                    pageHeight: 0,
                    zones: [],
                };
            }
            if (pageNumber === 4 || pageNumber === 5) {
                return {
                    text: 'MARKER metadata',
                    pageWidth: 200,
                    pageHeight: 200,
                    zones: [
                        {
                            type: 'word',
                            lineId: 1,
                            xmin: 20,
                            ymin: 140,
                            xmax: 80,
                            ymax: 170,
                            text: 'MARKER',
                        },
                    ],
                };
            }
            throw new Error(`Unexpected getPageText(${pageNumber})`);
        });
        const worker = {
            getPageInfo,
            getPageText,
            terminate: vi.fn(),
        } as unknown as IDjvuWorker;
        setDjvuWorkerPageSizes(
            worker,
            Array.from({length: 5}, () => ({
                width: 200,
                height: 200,
                dpi: 150,
            })),
        );

        const response = await searchDjvuWorkerText(worker, {
            query: 'MARKER',
            matchOptions: {
                matchCase: false,
                wholeWord: false,
                useRegex: false,
            },
            pageCount: 5,
            requestId: createRequestId('browser-djvu-lazy-info'),
            signal: new AbortController().signal,
        });

        // Page 1 had no match and page 3 used plain-text fallback; page 2 had 2 matches but called getPageInfo once.
        expect(getPageInfo.mock.calls).toEqual([[2], [4], [5]]);
        expect(response.results).toHaveLength(5);

        // Page 2 square rotated matches have 270° CW overlay rotation and distinct top-left word boxes.
        expect(response.results[0]).toMatchObject({
            pageNumber: 2,
            pageWidth: 200,
            pageHeight: 200,
            rotation: 270,
            words: [
                {
                    text: 'MARKER',
                    x: 20,
                    y: 30,
                    width: 60,
                    height: 30,
                },
            ],
        });
        expect(response.results[1]).toMatchObject({
            pageNumber: 2,
            pageWidth: 200,
            pageHeight: 200,
            rotation: 270,
            words: [
                {
                    text: 'MARKER',
                    x: 20,
                    y: 90,
                    width: 60,
                    height: 30,
                },
            ],
        });
        // Multi-word query across a reversed box keeps searchable text while skipping the reversed box.
        const multiWordResponse = await searchDjvuWorkerText(worker, {
            query: 'MARKER one',
            matchOptions: {
                matchCase: false,
                wholeWord: false,
                useRegex: false,
            },
            pageCount: 2,
            requestId: createRequestId('browser-djvu-multiword'),
            signal: new AbortController().signal,
        });
        expect(multiWordResponse.results).toHaveLength(1);
        expect(multiWordResponse.results[0]?.words).toEqual([
            {
                text: 'MARKER',
                x: 20,
                y: 30,
                width: 60,
                height: 30,
            },
        ]);

        // Pages 3 (plain-text fallback), 4 (corrupt INFO), and 5 (invalid rawWidth) keep textual hits without geometry or guessed 0°.
        for (const index of [2, 3, 4]) {
            expect(response.results[index]?.words).toBeUndefined();
            expect(response.results[index]?.pageWidth).toBeUndefined();
            expect(response.results[index]?.pageHeight).toBeUndefined();
            expect(response.results[index]?.rotation).toBeUndefined();
        }

        // Abort while getPageInfo is still pending must reject immediately instead of waiting for metadata to settle.
        const abortController = new AbortController();
        let notifyInfoRequested: (() => void) | undefined;
        const infoRequested = new Promise<void>((resolve) => {
            notifyInfoRequested = resolve;
        });
        const abortingWorker = {
            getPageText: vi.fn(async () => ({
                text: 'MARKER',
                pageWidth: 200,
                pageHeight: 200,
                zones: [
                    {
                        type: 'word',
                        lineId: 1,
                        xmin: 20,
                        ymin: 140,
                        xmax: 80,
                        ymax: 170,
                        text: 'MARKER',
                    },
                ],
            })),
            getPageInfo: vi.fn(
                () =>
                    new Promise(() => {
                        notifyInfoRequested?.();
                    }),
            ),
            terminate: vi.fn(),
        } as unknown as IDjvuWorker;
        setDjvuWorkerPageSizes(abortingWorker, [
            {
                width: 200,
                height: 200,
                dpi: 150,
            },
        ]);
        const pendingSearch = searchDjvuWorkerText(abortingWorker, {
            query: 'MARKER',
            matchOptions: {
                matchCase: false,
                wholeWord: false,
                useRegex: false,
            },
            pageCount: 1,
            requestId: createRequestId('browser-djvu-abort'),
            signal: abortController.signal,
        });
        await infoRequested;
        abortController.abort();
        await expect(pendingSearch).rejects.toMatchObject({name: 'AbortError'});

        // Pages whose only zones are wholly left of the image keep textual hits and skip getPageInfo.
        const offPageInfo = vi.fn();
        const offPageWorker = {
            getPageText: vi.fn(async () => ({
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
            })),
            getPageInfo: offPageInfo,
            terminate: vi.fn(),
        } as unknown as IDjvuWorker;
        setDjvuWorkerPageSizes(offPageWorker, [{width: 300, height: 140, dpi: 100}]);
        const offPageResponse = await searchDjvuWorkerText(offPageWorker, {
            query: 'MARKER',
            matchOptions: {matchCase: false, wholeWord: false, useRegex: false},
            pageCount: 1,
            requestId: createRequestId('browser-djvu-off-page'),
            signal: new AbortController().signal,
        });
        expect(offPageResponse.results).toHaveLength(1);
        expect(offPageResponse.results[0]?.words).toBeUndefined();
        expect(offPageInfo).not.toHaveBeenCalled();
    });

    it('persists DIRM-referenced siblings in IndexedDB, excludes unrelated files, resolves duplicates/dictionaries, and hydrates lazily after release', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        const storage = new MemoryStorage();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        vi.stubGlobal('localStorage', storage);
        vi.stubGlobal('window', {localStorage: storage});

        const lowDpiBytes = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/indirect/low-dpi.djvu'));
        const highDpiBytes = new Uint8Array(readFileSync('tests/fixtures/djvu/sources/indirect/high-dpi.djvu'));
        const dictBytes = buildDjvuPageComponentBytes({width: 64, height: 64, dpi: 72}, true);

        const directoryWithDict = {
            names: ['Low.DJVU', 'High Page.djvu', 'shared%20dict.iff'],
            flags: [1, 1, 0],
        };
        const {opened} = installWorkerMock(directoryWithDict);

        const indexRef = createBrowserDocumentRef('index.djvu', 'indirect-persist-1');
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValue({ref: indexRef, created: true});
        vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValue({
            ref: indexRef,
            fileName: 'index.djvu',
            mimeType: 'image/vnd.djvu',
            kind: 'source',
            retention: 'durable',
            saveKind: 'pdf',
            saveName: 'index.djvu',
            saveHandle: null,
            memoryOnly: false,
            fileSize: index.byteLength,
            updatedAt: 100,
            doc: null,
            session: null,
            store: null,
            file: null,
            release: null,
            instance: Symbol('entry'),
        });
        stubBrowserSource(index);

        const firstLow = new File([lowDpiBytes], 'Low.DJVU');
        const duplicateLow = new File([highDpiBytes], 'Low.DJVU');
        const highFile = new File([highDpiBytes], 'High Page.djvu');
        const dictFile = new File([dictBytes], 'shared%20dict.iff');
        const unrelatedFile = new File([Uint8Array.of(9, 9, 9)], 'notes.txt');

        const openPaths = vi.fn(async (paths: string[]) => ({
            kind: 'djvu' as const,
            workingPath: '' as const,
            originalPath: requireDocumentRef(paths[0]!),
        }));
        const openResult = await openPickedIndirectDjvu(
            {file: new File([index], 'index.djvu'), handle: null},
            [firstLow, duplicateLow, highFile, dictFile, unrelatedFile],
            openPaths,
        );
        expect(openResult).toEqual({kind: 'djvu', workingPath: '', originalPath: indexRef});

        // Only DIRM-referenced files (plain mixed-case, spaces, literal %20, dictionary; first duplicate wins, no unrelated notes.txt) are persisted.
        const persisted = await getBrowserDjvuComponentGroup('indirect-persist-1');
        expect(persisted).not.toBeNull();
        expect(persisted?.indexDigest).toBe(await computeDjvuIndexDigest(index));
        expect(persisted?.files.map((file) => file.name)).toEqual(['Low.DJVU', 'High Page.djvu', 'shared%20dict.iff']);

        // Complete opening lease -> last local reader releases -> in-memory snapshot drops.
        completeBrowserDjvuOpeningLease(indexRef);
        expect(getBrowserDjvuComponentFiles(indexRef)).toBeNull();

        // Keep the entry in Recent so closing the reader does not delete the persisted IDB group.
        storage.setItem(
            'evb-viewer:browser:recentFiles',
            JSON.stringify([
                {originalPath: indexRef, backend: 'browser', fileName: 'index.djvu', timestamp: 1, fileSize: index.byteLength},
            ]),
        );

        // Reopen lazily from IDB (simulating a reloaded session with an empty in-memory map).
        const sliceSpy = vi.spyOn(persisted!.files[0]!, 'slice');
        const worker = await createDjvuWorkerFromPath(indexRef);
        try {
            await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(sizes);
            expect(opened.at(-1)?.documentBytes).toEqual(index);
            // Bounded read: readComponentHeads slices only the component head bytes, never the full file unnecessarily.
            expect(sliceSpy).toHaveBeenCalledWith(0, 34);
        } finally {
            worker.terminate();
        }
        // After the last reader terminates, in-memory snapshot drops again while Recent retains IDB group.
        expect(getBrowserDjvuComponentFiles(indexRef)).toBeNull();
        expect(await getBrowserDjvuComponentGroup('indirect-persist-1')).not.toBeNull();
    });

    it('never touches IndexedDB when opening a bundled DjVu', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const openSpy = vi.spyOn(fakeIdb, 'open');
        vi.stubGlobal('indexedDB', fakeIdb);
        installWorkerMock();
        stubBrowserSource(bundled);

        const worker = await createDjvuWorkerFromPath(createBrowserDocumentRef('bundled.djvu', 'bundled-no-idb'));
        try {
            await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(sizes);
            expect(openSpy).not.toHaveBeenCalled();
        } finally {
            worker.terminate();
        }
    });

    it('keeps two same-name indirect indexes isolated by ref id and rejects missing components with rollback', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        installWorkerMock();
        stubBrowserSource(index);

        const page1A = buildDjvuPageComponentBytes({width: 320, height: 240, dpi: 72}, true);
        const page2A = buildDjvuPageComponentBytes({width: 400, height: 300, dpi: 150}, true);
        const page1B = buildDjvuPageComponentBytes({width: 800, height: 600, dpi: 200}, true);
        const page2B = buildDjvuPageComponentBytes({width: 1024, height: 768, dpi: 300}, true);

        const refA = createBrowserDocumentRef('index.djvu', 'same-name-a');
        const refB = createBrowserDocumentRef('index.djvu', 'same-name-b');
        const digest = await computeDjvuIndexDigest(index);
        await putBrowserDjvuComponentGroup('same-name-a', {
            indexDigest: digest,
            files: [new File([page1A], 'low-dpi.djvu'), new File([page2A], 'high-dpi.djvu')],
        });
        await putBrowserDjvuComponentGroup('same-name-b', {
            indexDigest: digest,
            files: [new File([page1B], 'low-dpi.djvu'), new File([page2B], 'high-dpi.djvu')],
        });

        const workerA = await createDjvuWorkerFromPath(refA);
        const workerB = await createDjvuWorkerFromPath(refB);
        try {
            await expect(getDjvuWorkerPageSizes(workerA)).resolves.toEqual([
                {width: 320, height: 240, dpi: 72},
                {width: 400, height: 300, dpi: 150},
            ]);
            await expect(getDjvuWorkerPageSizes(workerB)).resolves.toEqual([
                {width: 800, height: 600, dpi: 200},
                {width: 1024, height: 768, dpi: 300},
            ]);
        } finally {
            workerA.terminate();
            workerB.terminate();
        }

        // Missing named component fails with typed djvu-components-required and rolls back newly registered index.
        const missingRef = createBrowserDocumentRef('index.djvu', 'missing-comp-1');
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValue({ref: missingRef, created: true});
        const removeSpy = vi.spyOn(browserDocumentStore, 'remove').mockResolvedValue(undefined);
        await expect(
            openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, [new File([page1A], 'low-dpi.djvu')], vi.fn()),
        ).rejects.toMatchObject({errorEnvelope: {code: 'djvu-components-required'}});
        expect(removeSpy).toHaveBeenCalledWith(missingRef);
        expect(await getBrowserDjvuComponentGroup('missing-comp-1')).toBeNull();
    });

    it('rejects a changed handle-backed index with digest mismatch and keeps storage errors distinct from confirmed absence', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        installWorkerMock();

        const indexRef = createBrowserDocumentRef('index.djvu', 'digest-mismatch-1');
        const siblings = ['low-dpi.djvu', 'high-dpi.djvu'].map(
            (name) => new File([readFileSync(`tests/fixtures/djvu/sources/indirect/${name}`)], name),
        );
        await putBrowserDjvuComponentGroup('digest-mismatch-1', {
            indexDigest: await computeDjvuIndexDigest(index),
            files: siblings,
        });

        // Simulate external index modification (same valid indirect header, altered tail byte -> different SHA-256).
        const modifiedIndex = index.slice();
        modifiedIndex[modifiedIndex.byteLength - 1] = (modifiedIndex[modifiedIndex.byteLength - 1]! ^ 0x01) & 0xff;
        stubBrowserSource(modifiedIndex);

        await expect(createDjvuWorkerFromPath(indexRef)).rejects.toMatchObject({
            errorEnvelope: {code: 'djvu-components-required'},
        });

        // Confirmed absence (legacy index-only entry) -> djvu-components-required.
        stubBrowserSource(index);
        await expect(createDjvuWorkerFromPath(createBrowserDocumentRef('index.djvu', 'legacy-absent-1'))).rejects.toMatchObject({
            errorEnvelope: {code: 'djvu-components-required'},
        });

        // Storage-access failure stays distinct from confirmed absence.
        fakeIdb.getDatabase(DJVU_COMPONENT_DB_NAME)!.rejectNextTransaction(new DOMException('IDB read failed', 'UnknownError'));
        await expect(createDjvuWorkerFromPath(indexRef)).rejects.toBeInstanceOf(BrowserDjvuComponentStorageError);
    });

    it('falls back to transient in-memory siblings with warning on IDB write refusal, and skips IDB for memory-only index', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        installWorkerMock();
        stubBrowserSource(index);

        const warnings: Array<{fileName: string; error: unknown}> = [];
        const stopWarnings = onBrowserDocumentPersistenceWarning((warning) => warnings.push(warning));
        try {
            const siblings = ['low-dpi.djvu', 'high-dpi.djvu'].map(
                (name) => new File([readFileSync(`tests/fixtures/djvu/sources/indirect/${name}`)], name),
            );
            // Seed DB so getDatabase exists, then fail the next readwrite transaction (quota/refusal).
            await listBrowserDjvuComponentGroupKeys();
            fakeIdb.getDatabase(DJVU_COMPONENT_DB_NAME)!.rejectNextTransaction(new DOMException('Quota exceeded', 'QuotaExceededError'));

            const fallbackRef = createBrowserDocumentRef('index.djvu', 'quota-fallback-1');
            vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref: fallbackRef, created: true});
            vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValueOnce({
                ref: fallbackRef,
                fileName: 'index.djvu',
                mimeType: 'image/vnd.djvu',
                kind: 'source',
                retention: 'durable',
                saveKind: 'pdf',
                saveName: 'index.djvu',
                saveHandle: null,
                memoryOnly: false,
                fileSize: index.byteLength,
                updatedAt: 1,
                doc: null,
                session: null,
                store: null,
                file: null,
                release: null,
                instance: Symbol('entry'),
            });
            const setRetentionSpy = vi.spyOn(browserDocumentStore, 'setRetention').mockResolvedValue(undefined);
            const openPaths = vi.fn(async (paths: string[]) => ({
                kind: 'djvu' as const,
                workingPath: '' as const,
                originalPath: requireDocumentRef(paths[0]!),
            }));

            await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, siblings, openPaths);
            expect(setRetentionSpy).toHaveBeenCalledWith(fallbackRef, 'transient');
            expect(warnings).toHaveLength(1);
            expect(warnings[0]?.fileName).toBe('index.djvu');
            expect(await getBrowserDjvuComponentGroup('quota-fallback-1')).toBeNull();

            // Active worker still opens using the live original picker Files while opening lease holds them.
            const worker = await createDjvuWorkerFromPath(fallbackRef);
            try {
                completeBrowserDjvuOpeningLease(fallbackRef);
                await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(sizes);
            } finally {
                worker.terminate();
            }

            // Memory-only index skips IDB write altogether.
            const memRef = createBrowserDocumentRef('index.djvu', 'memory-only-1');
            vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref: memRef, created: true});
            vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValueOnce({
                ref: memRef,
                fileName: 'index.djvu',
                mimeType: 'image/vnd.djvu',
                kind: 'source',
                retention: 'durable',
                saveKind: 'pdf',
                saveName: 'index.djvu',
                saveHandle: null,
                memoryOnly: true,
                fileSize: index.byteLength,
                updatedAt: 1,
                doc: null,
                session: null,
                store: null,
                file: null,
                release: null,
                instance: Symbol('entry'),
            });
            await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, siblings, openPaths);
            expect(await getBrowserDjvuComponentGroup('memory-only-1')).toBeNull();
            completeBrowserDjvuOpeningLease(memRef);
        } finally {
            stopWarnings();
        }
    });

    it('preserves committed group on failed replacement and invalidates pageTableCache on successful replacement', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        const storage = new MemoryStorage();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        vi.stubGlobal('localStorage', storage);
        vi.stubGlobal('window', {localStorage: storage});
        installWorkerMock();
        stubBrowserSource(index);

        const ref = createBrowserDocumentRef('index.djvu', 'repick-ref-1');
        storage.setItem(
            'evb-viewer:browser:recentFiles',
            JSON.stringify([{originalPath: ref, backend: 'browser', fileName: 'index.djvu', timestamp: 1, fileSize: index.byteLength}]),
        );

        const oldSizes = [
            {width: 300, height: 200, dpi: 72},
            {width: 320, height: 240, dpi: 100},
        ];
        const newSizes = [
            {width: 900, height: 700, dpi: 200},
            {width: 1000, height: 800, dpi: 300},
        ];
        const oldFiles = [
            new File([buildDjvuPageComponentBytes(oldSizes[0]!, true)], 'low-dpi.djvu'),
            new File([buildDjvuPageComponentBytes(oldSizes[1]!, true)], 'high-dpi.djvu'),
        ];
        const newFiles = [
            new File([buildDjvuPageComponentBytes(newSizes[0]!, true)], 'low-dpi.djvu'),
            new File([buildDjvuPageComponentBytes(newSizes[1]!, true)], 'high-dpi.djvu'),
        ];

        const durableEntry = {
            ref,
            fileName: 'index.djvu',
            mimeType: 'image/vnd.djvu',
            kind: 'source' as const,
            retention: 'durable' as const,
            saveKind: 'pdf' as const,
            saveName: 'index.djvu',
            saveHandle: null,
            memoryOnly: false,
            fileSize: index.byteLength,
            updatedAt: 1,
            doc: null,
            session: null,
            store: null,
            file: null,
            release: null,
            instance: Symbol('entry'),
        };
        vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValue(durableEntry);
        const setRetentionSpy = vi.spyOn(browserDocumentStore, 'setRetention').mockResolvedValue(undefined);
        const openPaths = vi.fn(async (paths: string[]) => ({
            kind: 'djvu' as const,
            workingPath: '' as const,
            originalPath: requireDocumentRef(paths[0]!),
        }));

        // Initial pick commits oldFiles.
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: true});
        await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, oldFiles, openPaths);
        const oldWorker = await createDjvuWorkerFromPath(ref);
        completeBrowserDjvuOpeningLease(ref);
        await expect(getDjvuWorkerPageSizes(oldWorker)).resolves.toEqual(oldSizes);

        // Failed replacement under existing ref (created: false) must NOT downgrade ref or overwrite committed group.
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: false});
        fakeIdb.getDatabase(DJVU_COMPONENT_DB_NAME)!.rejectNextTransaction(new DOMException('Quota exceeded', 'QuotaExceededError'));
        await expect(openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, newFiles, openPaths)).rejects.toThrow();
        expect(setRetentionSpy).not.toHaveBeenCalled();
        const storedAfterFail = await getBrowserDjvuComponentGroup('repick-ref-1');
        expect(storedAfterFail?.files).toEqual(oldFiles);

        // Successful replacement under same ref (same index size & modifiedAt) invalidates pageTableCache.
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: false});
        await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, newFiles, openPaths);
        const newWorker = await createDjvuWorkerFromPath(ref);
        completeBrowserDjvuOpeningLease(ref);
        try {
            await expect(getDjvuWorkerPageSizes(newWorker)).resolves.toEqual(newSizes);
            // Old worker still holds its own immutable snapshot until terminated.
            await expect(getDjvuWorkerPageSizes(oldWorker)).resolves.toEqual(oldSizes);
        } finally {
            oldWorker.terminate();
            newWorker.terminate();
        }
        expect(fakeIdb.getDatabase(DJVU_COMPONENT_DB_NAME)?.getStoreRecords(DJVU_COMPONENT_STORE_NAME).has('repick-ref-1')).toBe(true);
    });

    it('forgets newly admitted unusable Recent ref on post-open viewing admission failure', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        const storage = new MemoryStorage();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        vi.stubGlobal('localStorage', storage);
        vi.stubGlobal('window', {localStorage: storage});
        installWorkerMock();
        stubBrowserSource(index);

        const ref = createBrowserDocumentRef('index.djvu', 'late-fail-1');
        const siblings = ['low-dpi.djvu', 'high-dpi.djvu'].map(
            (name) => new File([readFileSync(`tests/fixtures/djvu/sources/indirect/${name}`)], name),
        );
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: true});
        vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValueOnce({
            ref,
            fileName: 'index.djvu',
            mimeType: 'image/vnd.djvu',
            kind: 'source',
            retention: 'durable',
            saveKind: 'pdf',
            saveName: 'index.djvu',
            saveHandle: null,
            memoryOnly: false,
            fileSize: index.byteLength,
            updatedAt: 1,
            doc: null,
            session: null,
            store: null,
            file: null,
            release: null,
            instance: Symbol('entry'),
        });
        const removeRecentSpy = vi.spyOn(browserDocumentStore, 'removeRecentFile').mockResolvedValue(true);
        const removeDocSpy = vi.spyOn(browserDocumentStore, 'remove').mockResolvedValue(undefined);
        await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, siblings, async (paths) => ({
            kind: 'djvu',
            workingPath: '' as const,
            originalPath: requireDocumentRef(paths[0]!),
        }));
        expect(await getBrowserDjvuComponentGroup('late-fail-1')).not.toBeNull();

        // Simulate post-open viewing decoder failure releasing the opening lease.
        await failBrowserDjvuOpeningLease(ref);
        expect(removeRecentSpy).toHaveBeenCalledWith(ref);
        expect(removeDocSpy).toHaveBeenCalledWith(ref);
        expect(await getBrowserDjvuComponentGroup('late-fail-1')).toBeNull();
    });

    it('restores the previous working group when a reused-ref replacement has a malformed page, fails openPaths, or fails post-open admission', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        const storage = new MemoryStorage();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        vi.stubGlobal('localStorage', storage);
        vi.stubGlobal('window', {localStorage: storage});
        installWorkerMock();
        stubBrowserSource(index);

        const ref = createBrowserDocumentRef('index.djvu', 'repick-rollback-1');
        storage.setItem(
            'evb-viewer:browser:recentFiles',
            JSON.stringify([{originalPath: ref, backend: 'browser', fileName: 'index.djvu', timestamp: 1, fileSize: index.byteLength}]),
        );
        const goodSizes = [
            {width: 300, height: 200, dpi: 72},
            {width: 320, height: 240, dpi: 100},
        ];
        const goodFiles = [
            new File([buildDjvuPageComponentBytes(goodSizes[0]!, true)], 'low-dpi.djvu'),
            new File([buildDjvuPageComponentBytes(goodSizes[1]!, true)], 'high-dpi.djvu'),
        ];
        const otherValidFiles = [
            new File([buildDjvuPageComponentBytes({width: 700, height: 500, dpi: 150}, true)], 'low-dpi.djvu'),
            new File([buildDjvuPageComponentBytes({width: 800, height: 600, dpi: 200}, true)], 'high-dpi.djvu'),
        ];
        const malformedFiles = [
            new File([new Uint8Array([0, 1, 2, 3, 4, 5])], 'low-dpi.djvu'),
            new File([buildDjvuPageComponentBytes(goodSizes[1]!, true)], 'high-dpi.djvu'),
        ];
        vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValue({
            ref,
            fileName: 'index.djvu',
            mimeType: 'image/vnd.djvu',
            kind: 'source',
            retention: 'durable',
            saveKind: 'pdf',
            saveName: 'index.djvu',
            saveHandle: null,
            memoryOnly: false,
            fileSize: index.byteLength,
            updatedAt: 1,
            doc: null,
            session: null,
            store: null,
            file: null,
            release: null,
            instance: Symbol('entry'),
        });
        const openOk = vi.fn(async (paths: string[]) => ({
            kind: 'djvu' as const,
            workingPath: '' as const,
            originalPath: requireDocumentRef(paths[0]!),
        }));

        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: true});
        await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, goodFiles, openOk);
        completeBrowserDjvuOpeningLease(ref);

        // 1. Malformed replacement page fails validation before touching IDB.
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: false});
        await expect(
            openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, malformedFiles, openOk),
        ).rejects.toThrow();
        expect((await getBrowserDjvuComponentGroup('repick-rollback-1'))?.files).toEqual(goodFiles);

        // 2. Failed openPaths (e.g. Recent write failure) rolls back IDB to goodFiles.
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: false});
        await expect(
            openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, otherValidFiles, async () =>
                Promise.reject(new Error('recent write failed')),
            ),
        ).rejects.toThrow('recent write failed');
        expect((await getBrowserDjvuComponentGroup('repick-rollback-1'))?.files).toEqual(goodFiles);

        // 3. Post-open viewing admission failure restores goodFiles.
        vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: false});
        await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, otherValidFiles, openOk);
        await failBrowserDjvuOpeningLease(ref);
        expect((await getBrowserDjvuComponentGroup('repick-rollback-1'))?.files).toEqual(goodFiles);
    });

    it.each(['nested/Low.DJVU', './Low.DJVU'])(
        'rejects relative DIRM component path %s at admission and worker open',
        async (relativeName) => {
            const fakeIdb = new FakeIndexedDbFactory();
            const fakeLocks = new FakeLockManager();
            vi.stubGlobal('indexedDB', fakeIdb);
            vi.stubGlobal('navigator', {locks: fakeLocks});
            installWorkerMock({
                names: [relativeName, 'high-dpi.djvu'],
                flags: [1, 1],
            });
            stubBrowserSource(index);

            const ref = createBrowserDocumentRef('index.djvu', 'relative-dirm-1');
            vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValue({ref, created: true});
            const removeSpy = vi.spyOn(browserDocumentStore, 'remove').mockResolvedValue(undefined);
            const lowFile = new File([readFileSync('tests/fixtures/djvu/sources/indirect/low-dpi.djvu')], 'Low.DJVU');
            const highFile = new File([readFileSync('tests/fixtures/djvu/sources/indirect/high-dpi.djvu')], 'high-dpi.djvu');

            await expect(
                openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle: null}, [lowFile, highFile], vi.fn()),
            ).rejects.toMatchObject({errorEnvelope: {code: 'invalid-djvu'}});
            expect(removeSpy).toHaveBeenCalledWith(ref);
            expect(await getBrowserDjvuComponentGroup('relative-dirm-1')).toBeNull();

            // Worker open also rejects relative DIRM paths before decoding.
            await putBrowserDjvuComponentGroup('relative-dirm-2', {
                indexDigest: await computeDjvuIndexDigest(index),
                files: [lowFile, highFile],
            });
            await expect(createDjvuWorkerFromPath(createBrowserDocumentRef('index.djvu', 'relative-dirm-2'))).rejects.toMatchObject({
                errorEnvelope: {code: 'invalid-djvu'},
            });
        },
    );

    it('falls back to transient with warning when handle-backed index persistence fails silently in fileHandleStore', async () => {
        const fakeIdb = new FakeIndexedDbFactory();
        const fakeLocks = new FakeLockManager();
        vi.stubGlobal('indexedDB', fakeIdb);
        vi.stubGlobal('navigator', {locks: fakeLocks});
        installWorkerMock();
        stubBrowserSource(index);

        const warnings: Array<{fileName: string; error: unknown}> = [];
        const stopWarnings = onBrowserDocumentPersistenceWarning((warning) => warnings.push(warning));
        try {
            const ref = createBrowserDocumentRef('index.djvu', 'handle-persist-fail-1');
            const handle = createFileSystemFileHandle({name: 'index.djvu'});
            vi.spyOn(browserDocumentStore, 'registerFileWithOwnership').mockResolvedValueOnce({ref, created: true});
            vi.spyOn(browserDocumentStore, 'ensureEntry').mockResolvedValueOnce({
                ref,
                fileName: 'index.djvu',
                mimeType: 'image/vnd.djvu',
                kind: 'source',
                retention: 'durable',
                saveKind: 'pdf',
                saveName: 'index.djvu',
                saveHandle: handle,
                memoryOnly: false,
                fileSize: index.byteLength,
                updatedAt: 1,
                doc: null,
                session: null,
                store: null,
                file: null,
                release: null,
                instance: Symbol('entry'),
            });
            // Simulate storeFileHandle catching a write failure so fileHandleStore has no persisted record.
            vi.spyOn(fileHandleStore, 'get').mockResolvedValueOnce(undefined);
            const setRetentionSpy = vi.spyOn(browserDocumentStore, 'setRetention').mockResolvedValue(undefined);
            const siblings = ['low-dpi.djvu', 'high-dpi.djvu'].map(
                (name) => new File([readFileSync(`tests/fixtures/djvu/sources/indirect/${name}`)], name),
            );

            await openPickedIndirectDjvu({file: new File([index], 'index.djvu'), handle}, siblings, async (paths) => ({
                kind: 'djvu',
                workingPath: '' as const,
                originalPath: requireDocumentRef(paths[0]!),
            }));

            expect(setRetentionSpy).toHaveBeenCalledWith(ref, 'transient');
            expect(warnings).toHaveLength(1);
            expect(await getBrowserDjvuComponentGroup('handle-persist-fail-1')).toBeNull();
            const worker = await createDjvuWorkerFromPath(ref);
            try {
                completeBrowserDjvuOpeningLease(ref);
                await expect(getDjvuWorkerPageSizes(worker)).resolves.toEqual(sizes);
            } finally {
                worker.terminate();
            }
        } finally {
            stopWarnings();
        }
    });

    it('reports unavailable IndexedDB as a storage error rather than a missing component selection', async () => {
        vi.stubGlobal('indexedDB', undefined);
        installWorkerMock();
        stubBrowserSource(index);

        await expect(createDjvuWorkerFromPath(createBrowserDocumentRef('index.djvu', 'no-idb-1'))).rejects.toBeInstanceOf(
            BrowserDjvuComponentStorageError,
        );
    });
});
