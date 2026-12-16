import type { IPdfTextContent } from '@app/types/pdfDocument';
import type * as TSearchContractsModule from '@contracts/search';
import type * as TViMockOriginalModule from '@app/utils/yieldToBrowser';

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { buildPdfSearchExcerpt, validateSearchQuery } from '@pdf-core';
import {
    decodePdfSearchIndexWasmOutput,
    decodePdfSearchJsonOutput,
    encodePdfSearchWasmRequest,
    isStaleSearchIndexAnswer,
    SEARCH_INDEX_TEXT_BUDGET,
} from '@contracts/searchIndexWire';
import { FakeIndexedDbFactory } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import { requireRequestId } from '@contracts/shared';

const pdfSearchWasmModule = new WebAssembly.Module(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-search.wasm')));
const testTextEncoder = new TextEncoder();
const testTextDecoder = new TextDecoder();

function createTestPdfSearchWasmExecutor() {
    const instance = new WebAssembly.Instance(pdfSearchWasmModule, {});
    const exports = instance.exports as {
        memory: WebAssembly.Memory;
        evb_pdf_search_alloc: (len: number) => number;
        evb_pdf_search_free: (ptr: number, len: number) => void;
        evb_pdf_search_run: (ptr: number, len: number) => number;
        evb_pdf_search_output_ptr: () => number;
        evb_pdf_search_output_len: () => number;
        evb_pdf_search_error_ptr: () => number;
        evb_pdf_search_error_len: () => number;
    };
    const runRaw = (request: Uint8Array): Uint8Array => {
        const ptr = exports.evb_pdf_search_alloc(request.byteLength);
        try {
            new Uint8Array(exports.memory.buffer, ptr, request.byteLength).set(request);
            const status = exports.evb_pdf_search_run(ptr, request.byteLength);
            if (status !== 0) {
                const errPtr = exports.evb_pdf_search_error_ptr();
                const errLen = exports.evb_pdf_search_error_len();
                const msg = testTextDecoder.decode(new Uint8Array(exports.memory.buffer, errPtr, errLen));
                throw new Error(msg);
            }
            const outPtr = exports.evb_pdf_search_output_ptr();
            const outLen = exports.evb_pdf_search_output_len();
            return new Uint8Array(exports.memory.buffer, outPtr, outLen).slice();
        } finally {
            exports.evb_pdf_search_free(ptr, request.byteLength);
        }
    };
    let nextRequestId = 1;
    const workerIndexCache = new Map<string, { documentRevision: string; indexBytes: Uint8Array }>();
    const evictCache = (documentKey?: string) => {
        if (documentKey === undefined) {
            workerIndexCache.clear();
        } else {
            workerIndexCache.delete(documentKey);
        }
    };
    const execute = (type: unknown, payload: unknown) => {
        const requestId = nextRequestId++;
        const promise = Promise.resolve().then(() => {
            if (type === 'index') {
                const p = payload as {
                    documentKey?: string;
                    documentRevision: string;
                    pageCount: number;
                    pagesBuffer: Uint8Array;
                    maxPageTextBytes?: number;
                    maxTotalTextBytes?: number;
                };
                if (p.documentKey !== undefined) {
                    workerIndexCache.delete(p.documentKey);
                }
                const output = runRaw(
                    encodePdfSearchWasmRequest(
                        {
                            op: 'index',
                            documentRevision: p.documentRevision,
                            pageCount: p.pageCount,
                            maxPageTextBytes: p.maxPageTextBytes ?? SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                            maxTotalTextBytes: p.maxTotalTextBytes ?? SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                        },
                        p.pagesBuffer,
                    ),
                );
                const decoded = decodePdfSearchIndexWasmOutput(output);
                if (p.documentKey !== undefined) {
                    workerIndexCache.set(p.documentKey, {
                        documentRevision: p.documentRevision,
                        indexBytes: decoded.indexBytes.slice(),
                    });
                }
                return decoded;
            }
            if (type === 'search') {
                const p = payload as {
                    documentKey?: string;
                    indexBytes?: Uint8Array;
                    documentRevision: string;
                    query: string;
                    options: {
                        matchCase: boolean;
                        wholeWord: boolean;
                        useRegex: boolean;
                    };
                    limit: number;
                    contextChars: number;
                    resultOffset?: number | 'last';
                };
                validateSearchQuery(p.query, p.options);
                const cachedEntry = p.documentKey === undefined ? undefined : workerIndexCache.get(p.documentKey);
                const effectiveIndexBytes =
                    p.indexBytes ?? (cachedEntry?.documentRevision === p.documentRevision ? cachedEntry.indexBytes : undefined);
                if (effectiveIndexBytes === undefined) {
                    return { cacheMiss: true };
                }
                const output = runRaw(
                    encodePdfSearchWasmRequest(
                        {
                            op: 'search',
                            documentRevision: p.documentRevision,
                            query: p.query,
                            limit: p.limit,
                            contextChars: p.contextChars,
                            ...(p.resultOffset === undefined ? {} : { resultOffset: p.resultOffset }),
                            matchCase: p.options.matchCase,
                            wholeWord: p.options.wholeWord,
                            useRegex: p.options.useRegex,
                        },
                        effectiveIndexBytes,
                    ),
                );
                const decoded = decodePdfSearchJsonOutput(output);
                if (isStaleSearchIndexAnswer(decoded)) {
                    if (p.documentKey !== undefined) {
                        workerIndexCache.delete(p.documentKey);
                    }
                    return { stale: true };
                }
                if (p.indexBytes !== undefined && p.documentKey !== undefined) {
                    workerIndexCache.set(p.documentKey, {
                        documentRevision: p.documentRevision,
                        indexBytes: p.indexBytes,
                    });
                }
                return decoded;
            }
            if (type === 'matchPageText') {
                const p = payload as {
                    text: string;
                    query: string;
                    options: {
                        matchCase: boolean;
                        wholeWord: boolean;
                        useRegex: boolean;
                    };
                    maxMatches: number;
                    resultOffset?: number | 'last';
                };
                validateSearchQuery(p.query, p.options);
                if (p.text.length === 0) {
                    return {
                        matches: [],
                        truncated: false,
                        matchCount: 0,
                        matchingMs: 0,
                    };
                }
                const output = runRaw(
                    encodePdfSearchWasmRequest(
                        {
                            op: 'matchPage',
                            query: p.query,
                            matchCase: p.options.matchCase,
                            wholeWord: p.options.wholeWord,
                            useRegex: p.options.useRegex,
                            maxMatches: p.maxMatches,
                            ...(p.resultOffset === undefined ? {} : { resultOffset: p.resultOffset }),
                        },
                        testTextEncoder.encode(p.text),
                    ),
                );
                return {
                    ...(decodePdfSearchJsonOutput(output) as Record<string, unknown>),
                    matchingMs: 0,
                };
            }
            if (type === 'matchPageBatch') {
                const p = payload as {
                    pages: Array<{ pageNumber: number; text: string }>;
                    query: string;
                    options: {
                        matchCase: boolean;
                        wholeWord: boolean;
                        useRegex: boolean;
                    };
                    maxMatches: number;
                    resultOffset?: number | 'last';
                };
                validateSearchQuery(p.query, p.options);
                const pages: Array<Record<string, unknown>> = [];
                let batchMatchedCount = 0;
                let collectedCount = 0;
                for (const page of p.pages) {
                    if (page.text.length === 0) {
                        pages.push({
                            pageNumber: page.pageNumber,
                            matches: [],
                            truncated: false,
                            matchCount: 0,
                        });
                        continue;
                    }
                    const pageOffset = p.resultOffset === 'last' ? 'last' : Math.max(0, (p.resultOffset ?? 0) - batchMatchedCount);
                    const pageMaxMatches = p.resultOffset === 'last' ? p.maxMatches : p.maxMatches - collectedCount;
                    if (p.resultOffset !== 'last' && pageMaxMatches <= 0) {
                        break;
                    }
                    const output = runRaw(
                        encodePdfSearchWasmRequest(
                            {
                                op: 'matchPage',
                                query: p.query,
                                matchCase: p.options.matchCase,
                                wholeWord: p.options.wholeWord,
                                useRegex: p.options.useRegex,
                                maxMatches: pageMaxMatches,
                                ...(pageOffset === undefined ? {} : { resultOffset: pageOffset }),
                            },
                            testTextEncoder.encode(page.text),
                        ),
                    );
                    const decoded = decodePdfSearchJsonOutput(output) as {
                        matches: unknown[];
                        truncated: boolean;
                        matchCount: number;
                    };
                    pages.push({
                        pageNumber: page.pageNumber,
                        ...decoded,
                    });
                    batchMatchedCount += decoded.matchCount;
                    collectedCount += decoded.matches.length;
                    if (p.resultOffset !== 'last' && (decoded.truncated || collectedCount >= p.maxMatches)) {
                        break;
                    }
                }
                return {
                    pages,
                    matchingMs: 0,
                };
            }
            throw new Error(`Unexpected search worker request type: ${String(type)}`);
        });
        return {
            requestId,
            promise,
        };
    };
    return {
        execute,
        evictCache,
    };
}

const defaultTestWasmWorker = createTestPdfSearchWasmExecutor();
const defaultTestWasmWorkerRequest = defaultTestWasmWorker.execute;

interface ISearchConformanceCase {
    id: string;
    text: string;
    query: string;
    options?: {
        matchCase?: boolean;
        wholeWord?: boolean;
        useRegex?: boolean;
    };
    expectedMatches: Array<{
        startOffset: number;
        endOffset: number;
    }>;
}

interface ISearchConformanceCorpus {
    cases: ISearchConformanceCase[];
}

const searchPageView = [0, 0, 612, 792];

function makeTextContent(str = ''): IPdfTextContent {
    return {
        styles: {
            f1: {
                fontFamily: 'sans-serif',
                vertical: false,
            },
        },
        lang: null,
        items: [
            {
                str,
                dir: 'ltr',
                transform: [10, 0, 0, 10, 20, 100],
                width: Math.max(1, str.length * 5),
                height: 10,
                fontName: 'f1',
                hasEOL: false,
            },
        ],
    };
}

function requireFakeIndexedDbFactory(): FakeIndexedDbFactory {
    const value: unknown = globalThis.indexedDB;
    if (!(value instanceof FakeIndexedDbFactory)) {
        throw new TypeError('Expected the browser search test IndexedDB factory');
    }
    return value;
}

const searchConformanceCorpus = JSON.parse(
    readFileSync(new URL('../../../../packages/contracts/searchConformanceCorpus.json', import.meta.url), 'utf8'),
) as ISearchConformanceCorpus;

async function flushMicrotasks(turns = 12) {
    for (let step = 0; step < turns; step += 1) {
        await Promise.resolve();
    }
}

function makeBrowserRevision(documentRef: string, token: string, contentRevision = 1) {
    return {
        version: 1,
        documentRef,
        authority: 'browser-document-store',
        contentRevision,
        mintedAt: 1,
        token,
    };
}

const yieldToBrowserMock = vi.hoisted(() => vi.fn(async () => {}));
const browserDocumentStoreMock = vi.hoisted(() => ({
    readableRevision: async () => ({ blob: new Blob(['pdf']), token: 'drt1:browser:content-token-1', instance: 1, byteRevision: 1 }),
    assertDocumentRevisionCurrent: async () => undefined,
    stat: vi.fn(),
    getContentSignature: vi.fn(),
    getContentSnapshot: vi.fn(),
    getDocumentRevision: vi.fn(),
    read: vi.fn(),
    readRange: vi.fn(),
}));
const browserSearchWorkerClientMock = vi.hoisted(() => ({
    canUseBrowserSearchWorker: vi.fn(() => false),
    createBrowserSearchWorkerRequest: vi.fn(),
    cancelBrowserSearchWorkerRequest: vi.fn(async () => {}),
    evictBrowserSearchWorkerCache: vi.fn(),
    warmBrowserSearchWorker: vi.fn(),
    BrowserSearchWorkerUnavailableError: class BrowserSearchWorkerUnavailableError extends Error {},
    BrowserSearchWorkerTimeoutError: class BrowserSearchWorkerTimeoutError extends Error {},
}));
const loadBrowserPdfDocumentMock = vi.hoisted(() => vi.fn());

vi.mock('@app/utils/yieldToBrowser', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    yieldToBrowser: () => yieldToBrowserMock(),
}));
vi.mock('@app/platform/browser-api/browserSearchWorkerClient', () => ({
    BROWSER_SEARCH_REGEX_WORKER_TIMEOUT_MS: 1_250,
    canUseBrowserSearchWorker: () => browserSearchWorkerClientMock.canUseBrowserSearchWorker(),
    createBrowserSearchWorkerRequest: (type: unknown, payload: unknown, options: unknown) =>
        (
            browserSearchWorkerClientMock.createBrowserSearchWorkerRequest as (
                nextType: unknown,
                nextPayload: unknown,
                nextOptions: unknown,
            ) => unknown
        )(type, payload, options),
    cancelBrowserSearchWorkerRequest: (requestId: unknown) =>
        (browserSearchWorkerClientMock.cancelBrowserSearchWorkerRequest as (nextRequestId: unknown) => unknown)(requestId),
    evictBrowserSearchWorkerCache: (documentKey?: string) =>
        (browserSearchWorkerClientMock.evictBrowserSearchWorkerCache as (nextDocumentKey?: string) => void)(documentKey),
    warmBrowserSearchWorker: (affinityKey?: string) =>
        (browserSearchWorkerClientMock.warmBrowserSearchWorker as (nextAffinityKey?: string) => void)(affinityKey),
    BrowserSearchWorkerUnavailableError: browserSearchWorkerClientMock.BrowserSearchWorkerUnavailableError,
    BrowserSearchWorkerTimeoutError: browserSearchWorkerClientMock.BrowserSearchWorkerTimeoutError,
}));
vi.mock('@app/platform/browserDocumentStore', () => ({
    BROWSER_DOCUMENT_CHUNK_SIZE: 4 * 1024 * 1024,
    browserDocumentStore: browserDocumentStoreMock,
}));
vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: loadBrowserPdfDocumentMock,
}));

describe('createBrowserSearchCapability', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.doUnmock('@contracts/search');
        vi.stubGlobal('indexedDB', new FakeIndexedDbFactory());
        yieldToBrowserMock.mockClear();
        browserDocumentStoreMock.stat.mockReset();
        browserDocumentStoreMock.getContentSignature.mockReset();
        browserDocumentStoreMock.getContentSignature.mockResolvedValue('content-token-1');
        browserDocumentStoreMock.getContentSnapshot.mockReset();
        browserDocumentStoreMock.getContentSnapshot.mockImplementation(async (path: string) => ({
            ...(await browserDocumentStoreMock.stat(path)),
            contentSignature: await browserDocumentStoreMock.getContentSignature(path),
        }));
        browserDocumentStoreMock.getDocumentRevision.mockReset();
        browserDocumentStoreMock.getDocumentRevision.mockImplementation(async (documentRef: string) =>
            makeBrowserRevision(documentRef, 'drt1:browser:content-token-1'),
        );
        browserDocumentStoreMock.read.mockReset();
        browserDocumentStoreMock.readRange.mockReset();
        browserSearchWorkerClientMock.canUseBrowserSearchWorker.mockReset();
        browserSearchWorkerClientMock.canUseBrowserSearchWorker.mockReturnValue(true);
        browserSearchWorkerClientMock.createBrowserSearchWorkerRequest.mockReset();
        browserSearchWorkerClientMock.createBrowserSearchWorkerRequest.mockImplementation((type: unknown, payload: unknown) =>
            defaultTestWasmWorkerRequest(type, payload),
        );
        browserSearchWorkerClientMock.cancelBrowserSearchWorkerRequest.mockReset();
        browserSearchWorkerClientMock.cancelBrowserSearchWorkerRequest.mockResolvedValue(undefined);
        browserSearchWorkerClientMock.evictBrowserSearchWorkerCache.mockReset();
        browserSearchWorkerClientMock.evictBrowserSearchWorkerCache.mockImplementation((documentKey?: string) =>
            defaultTestWasmWorker.evictCache(documentKey),
        );
        browserSearchWorkerClientMock.warmBrowserSearchWorker.mockReset();
        defaultTestWasmWorker.evictCache();
        loadBrowserPdfDocumentMock.mockReset();
    });

    it.each(['cold', 'warm'])('reports partial text across %s reads, cached searches and persisted indexes', async (mode) => {
        const pdfPath = '/tmp/mixed.pdf';
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 4,
            getPage: async (pageNumber: number) => ({
                view: searchPageView,
                getTextContent: async () => ({
                    ...makeTextContent(pageNumber === 1 || pageNumber === 4 ? 'mapped needle' : ''),
                    ...(pageNumber <= 2 ? { hasUnmappedText: true } : {}),
                }),
            }),
            loadingTask: { destroy: async () => {} },
        });
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const coverage = {
            pageCount: 4,
            pagesScanned: 4,
            pagesWritten: 2,
            truncated: false,
            incompleteText: true,
            missingTextPageSample: [2, 3],
        };
        const progress = vi.fn();
        capability.onProgress(progress);
        const options = { requestId: requireRequestId('partial-search') };
        if (mode === 'warm') {
            await expect(capability.warmIndex(pdfPath, options)).resolves.toBe(true);
        }
        const first = await capability.run(pdfPath, 'needle', options);
        expect(first.results.map((hit) => hit.pageNumber)).toEqual([1, 4]);
        expect(first.coverage).toEqual(coverage);
        expect(progress).toHaveBeenCalledWith(expect.objectContaining({ processed: 4, coverage }));
        await vi.waitFor(() =>
            expect(
                requireFakeIndexedDbFactory().getDatabase('evb-browser-search-cache-v2')?.getStoreRecords('document-text').has(pdfPath),
            ).toBe(true),
        );
        loadBrowserPdfDocumentMock.mockRejectedValue(new Error('PDF source unavailable'));
        for (const cached of [capability, createBrowserSearchCapability().capability]) {
            await expect(cached.run(pdfPath, 'absent')).resolves.toEqual({ results: [], truncated: false, coverage });
        }
    });

    it.each([25])('matches complete cached text for a %i-page PDF without requiring geometry', async (pageCount) => {
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: pageCount,
            getPage: async (pageNumber: number) => ({
                view: searchPageView,
                getTextContent: async () => makeTextContent(pageNumber === 12 ? '' : `page ${pageNumber} foo`),
            }),
            loadingTask: { destroy: async () => {} },
        });
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        await expect(capability.run('/tmp/cached.pdf', 'absent-first')).resolves.toEqual({
            results: [],
            truncated: false,
        });
        // Complete text is sufficient to answer a no-hit query even when
        // page geometry cannot be read. Both live and persisted reuse must
        // return the public result without reopening the PDF source.
        loadBrowserPdfDocumentMock.mockImplementation(async () => {
            throw new Error('PDF source unavailable');
        });
        await expect(capability.run('/tmp/cached.pdf', 'absent-repeat')).resolves.toEqual({
            results: [],
            truncated: false,
        });
        await vi.waitFor(() => {
            expect(
                requireFakeIndexedDbFactory()
                    .getDatabase('evb-browser-search-cache-v2')
                    ?.getStoreRecords('document-text')
                    .has('/tmp/cached.pdf'),
            ).toBe(true);
        });
        await expect(createBrowserSearchCapability().capability.run('/tmp/cached.pdf', 'absent-persisted')).resolves.toEqual({
            results: [],
            truncated: false,
        });
    });

    it.each([
        ['cannot open', 'open'],
        ['rejects its read transaction', 'transaction'],
    ])('searches a readable PDF when the optional search cache %s', async (_label, failure) => {
        const pdfPath = 'browser://documents/test/cache-failure.pdf';
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage: async () => ({
                view: searchPageView,
                getTextContent: async () => makeTextContent('readable needle'),
                cleanup: async () => {},
            }),
            loadingTask: { destroy: async () => {} },
        });
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        const indexedDbFactory = requireFakeIndexedDbFactory();
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        if (failure === 'open') {
            const open = indexedDbFactory.open.bind(indexedDbFactory);
            vi.spyOn(indexedDbFactory, 'open').mockImplementation((name, version) => {
                if (name === 'evb-browser-search-cache-v2') {
                    throw new DOMException('Search cache storage is unavailable', 'InvalidStateError');
                }
                return open(name, version);
            });
        } else {
            await createBrowserSearchCapability().clearSearchCaches();
            indexedDbFactory
                .getDatabase('evb-browser-search-cache-v2')
                ?.rejectNextTransaction(new Error('search cache transaction failed'));
        }

        const { capability } = createBrowserSearchCapability();
        const result = await capability.run(pdfPath, 'needle');

        expect(result.results).toEqual([expect.objectContaining({ pageNumber: 1 })]);
    });

    it('extracts browser search text from the current PDF bytes without OCR sidecars', async () => {
        const pdfPath = 'browser://documents/test/search.pdf';
        const getPage = vi.fn(async () => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent('pdf fallback needle')),
            cleanup: vi.fn(async () => {}),
        }));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const result = await capability.run(pdfPath, 'fallback');

        expect(result.results).toEqual([expect.objectContaining({ pageNumber: 1 })]);
        expect(loadBrowserPdfDocumentMock).toHaveBeenCalledOnce();
        expect(getPage).toHaveBeenCalledOnce();
    });

    it('executes regex page matching in the browser search worker and keeps UTF-16 offsets', async () => {
        const pageText = '😀 needle';
        const getPage = vi.fn(async () => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(pageText)),
            cleanup: vi.fn(async () => {}),
        }));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        browserSearchWorkerClientMock.canUseBrowserSearchWorker.mockReturnValue(true);
        browserSearchWorkerClientMock.createBrowserSearchWorkerRequest.mockImplementation((type, payload) =>
            type === 'matchPageText'
                ? {
                      requestId: 41,
                      promise: Promise.resolve({
                          matches: [
                              {
                                  pageMatchIndex: 0,
                                  startOffset: 3,
                                  endOffset: 9,
                              },
                          ],
                          truncated: false,
                          matchCount: 1,
                          matchingMs: 1,
                      }),
                  }
                : defaultTestWasmWorkerRequest(type, payload),
        );

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const result = await capability.run('/tmp/regex.pdf', 'n.edle', {
            matchCase: true,
            useRegex: true,
            requestId: requireRequestId('regex-worker'),
        });

        expect(result.results).toEqual([
            expect.objectContaining({
                startOffset: 3,
                endOffset: 9,
                excerpt: expect.objectContaining({ match: 'needle' }),
            }),
        ]);
        expect(browserSearchWorkerClientMock.createBrowserSearchWorkerRequest).toHaveBeenCalledWith(
            'matchPageText',
            {
                text: pageText,
                query: 'n.edle',
                options: {
                    matchCase: true,
                    wholeWord: false,
                    useRegex: true,
                },
                maxMatches: 501,
                resultOffset: 0,
                budgetMs: 250,
            },
            { matchTimeoutMs: 1_250 },
        );
    });

    // Every literal and regex conformance corpus case runs through evb-pdf-search.wasm
    // across cold streaming, in-memory cached EVBSIDX4 search, and IndexedDB-hydrated search.
    it.each(searchConformanceCorpus.cases)('matches the shared conformance corpus case $id in the browser capability', async (fixture) => {
        const pdfPath = `browser://documents/test/${fixture.id}.pdf`;
        const getPage = vi.fn(async () => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(fixture.text)),
            cleanup: vi.fn(async () => {}),
        }));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockImplementation(
            async (_path: string, _offset: number, length: number) => new Uint8Array(length),
        );
        browserDocumentStoreMock.getContentSignature.mockResolvedValue(`content-token-${fixture.id}`);

        const { SEARCH_EXCERPT_CONTEXT_CHARS } = await import('@contracts/search');
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const result = await capability.run(pdfPath, fixture.query, fixture.options);

        await expect(capability.run(pdfPath, fixture.query, fixture.options)).resolves.toEqual(result);
        await expect(createBrowserSearchCapability().capability.run(pdfPath, fixture.query, fixture.options)).resolves.toEqual(result);
        expect(
            result.results.map((match) => ({
                startOffset: match.startOffset,
                endOffset: match.endOffset,
                excerpt: match.excerpt,
            })),
        ).toEqual(
            fixture.expectedMatches.map((match) => ({
                startOffset: match.startOffset,
                endOffset: match.endOffset,
                excerpt: buildPdfSearchExcerpt(fixture.text, match.startOffset, match.endOffset, SEARCH_EXCERPT_CONTEXT_CHARS),
            })),
        );
    });

    it('attaches positioned text-item geometry to browser search results', async () => {
        let cursorX = 10;
        const items = Array.from('«История»', (char) => {
            const width = char === '«' || char === '»' ? 2 : 6;
            const item = {
                str: char,
                dir: 'ltr',
                transform: [10, 0, 0, 10, cursorX, 50],
                width,
                height: 10,
                fontName: 'f1',
                hasEOL: false,
            };
            cursorX += width;
            return item;
        });
        const getTextContent = vi.fn(async (): Promise<IPdfTextContent> => ({
            items,
            styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
            lang: null,
        }));
        const getPage = vi.fn(async () => ({
            view: [0, 0, 200, 200],
            getTextContent,
            cleanup: vi.fn(async () => {}),
        }));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const result = await capability.run('/tmp/test.pdf', 'история');
        const word = result.results[0]?.words?.[0];

        expect(result.results).toHaveLength(1);
        expect(result.results[0]).toMatchObject({
            pageNumber: 1,
            pageWidth: 200,
            pageHeight: 200,
        });
        expect(word).toMatchObject({
            text: 'История',
            y: 140,
            height: 10,
        });
        expect(word?.x).toBeCloseTo(12, 5);
        expect(word?.width).toBeCloseTo(42, 5);
    });

    it('keeps Unicode excerpts and word rectangles when complete cached text needs evicted geometry', async () => {
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 30,
            getPage: async () => ({
                view: [0, 0, 200, 200],
                getTextContent: async (): Promise<IPdfTextContent> => ({
                    items: [
                        {
                            str: '«История»',
                            dir: 'ltr',
                            transform: [10, 0, 0, 10, 10, 50],
                            width: 54,
                            height: 10,
                            fontName: 'f1',
                            hasEOL: false,
                        },
                    ],
                    styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                    lang: null,
                }),
            }),
            loadingTask: { destroy: async () => {} },
        });
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const cold = await capability.run('/tmp/geometry.pdf', 'история');
        expect(cold.results).toHaveLength(30);
        expect(cold.results[0]).toMatchObject({
            startOffset: 1,
            endOffset: 8,
            excerpt: expect.objectContaining({ match: 'История' }),
            words: [
                expect.objectContaining({
                    text: 'История',
                    x: expect.closeTo(16, 10),
                    y: 140,
                    width: expect.closeTo(42, 10),
                    height: 10,
                }),
            ],
            pageWidth: 200,
            pageHeight: 200,
        });
        await expect(capability.run('/tmp/geometry.pdf', 'история')).resolves.toEqual(cold);
        await expect(createBrowserSearchCapability().capability.run('/tmp/geometry.pdf', 'история')).resolves.toEqual(cold);
    });

    it('invalidates browser page text caches when same-size document content changes', async () => {
        const firstDocument = {
            numPages: 1,
            getPage: vi.fn(async () => ({
                view: searchPageView,
                getTextContent: vi.fn(async () => makeTextContent('alpha foo')),
                cleanup: vi.fn(async () => {}),
            })),
            loadingTask: { destroy: vi.fn(async () => {}) },
        };
        const secondDocument = {
            numPages: 1,
            getPage: vi.fn(async () => ({
                view: searchPageView,
                getTextContent: vi.fn(async () => makeTextContent('beta bar')),
                cleanup: vi.fn(async () => {}),
            })),
            loadingTask: { destroy: vi.fn(async () => {}) },
        };
        const firstDocumentGetPage = firstDocument.getPage;
        const secondDocumentGetPage = secondDocument.getPage;

        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        browserDocumentStoreMock.getContentSignature.mockResolvedValue('content-token-1');
        loadBrowserPdfDocumentMock.mockResolvedValueOnce(firstDocument).mockResolvedValueOnce(secondDocument);

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();

        await expect(capability.run('/tmp/test.pdf', 'foo')).resolves.toEqual({
            results: [expect.objectContaining({ pageNumber: 1 })],
            truncated: false,
        });
        browserDocumentStoreMock.getContentSignature.mockResolvedValue('content-token-2');
        browserDocumentStoreMock.getDocumentRevision.mockImplementation(async (documentRef: string) =>
            makeBrowserRevision(documentRef, 'drt1:browser:content-token-2', 2),
        );
        await expect(capability.run('/tmp/test.pdf', 'bar')).resolves.toEqual({
            results: [expect.objectContaining({ pageNumber: 1 })],
            truncated: false,
        });

        expect(loadBrowserPdfDocumentMock).toHaveBeenCalledTimes(2);
        expect(firstDocumentGetPage).toHaveBeenCalledTimes(1);
        expect(secondDocumentGetPage).toHaveBeenCalledTimes(1);
    });

    it('searches documents above 64 MiB with metadata-only admission and range reads', async () => {
        const getPage = vi.fn(async () => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent('foo')),
            cleanup: vi.fn(async () => {}),
        }));
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 64 * 1024 * 1024 + 1 });
        browserDocumentStoreMock.readRange.mockImplementation(
            async (_path: string, _offset: number, length: number) => new Uint8Array(length),
        );
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();

        await expect(capability.run('/tmp/huge.pdf', 'foo')).resolves.toMatchObject({
            results: [expect.objectContaining({ pageNumber: 1 })],
            truncated: false,
        });
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
        expect(loadBrowserPdfDocumentMock).toHaveBeenCalledTimes(1);
    });

    it('discards cache records an older extractor wrote and reads the page again', async () => {
        const path = '/tmp/older-extractor.pdf';
        const getPage = vi.fn(async () => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent('fresh')),
            cleanup: vi.fn(async () => {}),
        }));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        await capability.resetCache();
        const database = requireFakeIndexedDbFactory().getDatabase('evb-browser-search-cache-v2');
        // Version 10 predates faithful glyph text and vertical-writing fallback.
        database?.getStoreRecords('document-text').set(path, {
            version: 10,
            pdfPath: path,
            fileSize: 3,
            contentSignature: 'content-token-1',
            documentRevision: 'drt1:browser:content-token-1',
            pageCount: 1,
            pages: [
                {
                    pageNumber: 1,
                    text: 'stale',
                },
            ],
            textBytes: 10,
        });

        await expect(capability.run(path, 'stale', { requestId: requireRequestId('older-extractor') })).resolves.toMatchObject({
            results: [],
        });
        expect(getPage).toHaveBeenCalledWith(1);
    });

    it('streams uncached browser search results as direct extraction scans pages', async () => {
        const pageTexts = ['alpha sign', 'beta sign'];
        const getPage = vi.fn(async (pageNumber: number) => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(pageTexts[pageNumber - 1] ?? '')),
            cleanup: vi.fn(async () => {}),
        }));

        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: pageTexts.length,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const progressUpdates: Array<{
            processed: number;
            resultCount: number;
            resultsStartIndex?: number;
        }> = [];
        capability.onProgress((progress) => {
            progressUpdates.push({
                processed: progress.processed,
                resultCount: progress.results?.length ?? 0,
                ...(progress.resultsStartIndex === undefined ? {} : { resultsStartIndex: progress.resultsStartIndex }),
            });
        });
        const result = await capability.run('/tmp/test.pdf', 'sign', { requestId: requireRequestId('stream-search') });

        expect(result.results).toEqual([expect.objectContaining({ pageNumber: 1 }), expect.objectContaining({ pageNumber: 2 })]);
        expect(progressUpdates).toContainEqual({
            processed: 1,
            resultCount: 1,
            resultsStartIndex: 0,
        });
        expect(progressUpdates).toContainEqual({
            processed: 2,
            resultCount: 1,
            resultsStartIndex: 1,
        });
        expect(browserSearchWorkerClientMock.createBrowserSearchWorkerRequest).toHaveBeenCalledWith(
            'matchPageText',
            expect.objectContaining({ query: 'sign' }),
            expect.any(Object),
        );
        expect(loadBrowserPdfDocumentMock).toHaveBeenCalledOnce();
        expect(getPage).toHaveBeenCalledTimes(2);
    });

    it('stops direct extraction after truncated streaming search without persisting a full index', async () => {
        vi.doMock('@contracts/search', async (importOriginal) => ({
            ...(await importOriginal<typeof TSearchContractsModule>()),
            SEARCH_EXCERPT_CONTEXT_CHARS: 10,
            SEARCH_RESULT_LIMIT: 2,
        }));
        const pageTexts = ['alpha foo', 'beta foo', 'gamma foo', 'delta foo'];
        const getPage = vi.fn(async (pageNumber: number) => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(pageTexts[pageNumber - 1] ?? '')),
            cleanup: vi.fn(async () => {}),
        }));

        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: pageTexts.length,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const firstCapability = createBrowserSearchCapability().capability;
        const firstRun = await firstCapability.run('/tmp/test.pdf', 'foo');
        const secondCapability = createBrowserSearchCapability().capability;
        const secondRun = await secondCapability.run('/tmp/test.pdf', 'foo');

        expect(firstRun).toEqual({
            results: expect.arrayContaining([expect.objectContaining({ pageNumber: 1 }), expect.objectContaining({ pageNumber: 2 })]),
            truncated: true,
        });
        expect(secondRun.truncated).toBe(true);
        expect(loadBrowserPdfDocumentMock).toHaveBeenCalledTimes(2);
        expect(getPage).toHaveBeenCalledTimes(6);

        const indexedDbFactory = requireFakeIndexedDbFactory();
        const database = indexedDbFactory.getDatabase('evb-browser-search-cache-v2');
        expect(database?.getStoreRecords('document-text').size ?? 0).toBe(0);
    });

    it.each([false, true])('continues through bounded browser windows with regex=%s', async (useRegex) => {
        const lines = Array.from({ length: 70 }, (_, row) => `Inspection ${row}: valve valve valve valve valve valve valve valve`).join(
            '\n',
        );
        const pageTexts = [lines, 'valve later'];
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 2,
            getPage: async (page: number) => ({
                view: searchPageView,
                getTextContent: async () => makeTextContent(pageTexts[page - 1]),
                cleanup: async () => {},
            }),
            loadingTask: { destroy: async () => {} },
        });
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        for (const [resultOffset, firstOrdinal, length, truncated] of [
            [0, 0, 500, true],
            [500, 500, 61, false],
            ['last', 61, 500, false],
        ] as const) {
            const response = await capability.run('/tmp/windowed.pdf', 'valve', {
                useRegex,
                resultOffset,
            });
            expect(response.results).toHaveLength(length);
            expect(response.results[0]?.matchIndex).toBe(firstOrdinal);
            expect(response.truncated).toBe(truncated);
            if (resultOffset !== 0) {
                expect(response.results.at(-1)).toMatchObject({
                    matchIndex: 560,
                    pageNumber: 2,
                    pageMatchIndex: 0,
                });
            }
        }
    });

    it('keeps an exact-limit result set complete and scans every remaining page', async () => {
        vi.doMock('@contracts/search', async (importOriginal) => ({
            ...(await importOriginal<typeof TSearchContractsModule>()),
            SEARCH_EXCERPT_CONTEXT_CHARS: 10,
            SEARCH_RESULT_LIMIT: 2,
        }));
        const pageTexts = ['alpha foo', 'beta foo', 'gamma without a match'];
        const getPage = vi.fn(async (pageNumber: number) => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(pageTexts[pageNumber - 1] ?? '')),
            cleanup: vi.fn(async () => {}),
        }));

        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: pageTexts.length,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const truncatedProgress: boolean[] = [];
        capability.onProgress((progress) => truncatedProgress.push(Boolean(progress.truncated)));
        const result = await capability.run('/tmp/test.pdf', 'foo', { requestId: requireRequestId('exact-limit') });

        expect(result.truncated).toBe(false);
        expect(result.results.map((match) => Number(match.pageNumber))).toEqual([1, 2]);
        expect(getPage).toHaveBeenCalledTimes(3);
        expect(truncatedProgress).not.toContain(true);
    });

    it.each(['cold'])('cancels %s browser page extraction without publishing partial results', async (mode) => {
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        let firstPageRead = false;
        let holdPageRead = false;
        let releaseFirstPageRead: () => void = () => {};
        const firstPageReadGate = new Promise<void>((resolve) => {
            releaseFirstPageRead = resolve;
        });
        const getPage = vi.fn(async (pageNumber: number) => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => {
                if (holdPageRead && pageNumber === 1) {
                    firstPageRead = true;
                    await firstPageReadGate;
                }
                return makeTextContent(`page ${pageNumber} foo`);
            }),
            cleanup: vi.fn(async () => {}),
        }));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 3,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        if (mode === 'cached') {
            await capability.warmIndex('/tmp/test.pdf');
        }
        holdPageRead = true;
        const runPromise = capability.run('/tmp/test.pdf', 'foo', { requestId: requireRequestId('cancel-me') });

        await vi.waitFor(() => {
            expect(firstPageRead).toBe(true);
        });
        await capability.cancel(requireRequestId('cancel-me'));
        releaseFirstPageRead();

        await expect(runPromise).resolves.toEqual({
            results: [],
            truncated: false,
        });

        const nextRun = await capability.run('/tmp/test.pdf', 'foo', { requestId: requireRequestId('cancel-me') });

        expect(nextRun.results.length).toBeGreaterThan(0);
    });

    it('detaches IDB persistence off cold terminal response and never overwrites a newer revision', async () => {
        const getPage = vi.fn(async () => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent('detached needle')),
            cleanup: vi.fn(async () => {}),
        }));
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: 1,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const indexedDbFactory = requireFakeIndexedDbFactory();
        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        // Ensure database exists first so we can gate the revision check inside detached persistence.
        await capability.resetCache();

        const persistRevisionGate = Promise.withResolvers<ReturnType<typeof makeBrowserRevision>>();
        let revisionReads = 0;
        browserDocumentStoreMock.getDocumentRevision.mockImplementation((documentRef: string) => {
            revisionReads += 1;
            if (revisionReads === 1) {
                return Promise.resolve(makeBrowserRevision(documentRef, 'drt1:browser:rev-1', 1));
            }
            return persistRevisionGate.promise;
        });

        // Cold search returns immediately even while detached IDB persistence is still gated.
        const coldResult = await capability.run('/tmp/detached.pdf', 'needle');
        expect(coldResult.results).toHaveLength(1);
        expect(indexedDbFactory.getDatabase('evb-browser-search-cache-v2')?.getStoreRecords('document-text').has('/tmp/detached.pdf')).toBe(
            false,
        );

        // Revision advances to rev-2 before rev-1's detached persistence completes: rev-1 must NOT be written.
        persistRevisionGate.resolve(makeBrowserRevision('/tmp/detached.pdf', 'drt1:browser:rev-2', 2));
        await flushMicrotasks();
        expect(indexedDbFactory.getDatabase('evb-browser-search-cache-v2')?.getStoreRecords('document-text').has('/tmp/detached.pdf')).toBe(
            false,
        );
    });

    it('batches cold literal browser matching with bounded page/byte chunks while preserving order, offsets, and last tail', async () => {
        const pageCount = 40;
        const getPage = vi.fn(async (pageNumber: number) => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(`page ${pageNumber} token`)),
            cleanup: vi.fn(async () => {}),
        }));
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
        browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: pageCount,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const progressPages: number[] = [];
        capability.onProgress((progress) => {
            progressPages.push(progress.processed);
        });

        const response = await capability.run('/tmp/batched-cold.pdf', 'token', {
            requestId: requireRequestId('batched-cold'),
        });
        expect(response.truncated).toBe(false);
        expect(response.results).toHaveLength(pageCount);
        expect(response.results.map((hit) => Number(hit.pageNumber))).toEqual(Array.from({ length: pageCount }, (_, idx) => idx + 1));
        expect(response.results.map((hit) => hit.matchIndex)).toEqual(Array.from({ length: pageCount }, (_, idx) => idx));
        // Strictly monotonic progressive updates, starting at page 1 and ending at page 40.
        expect(progressPages[0]).toBe(1);
        expect(progressPages.at(-1)).toBe(pageCount);
        for (let i = 1; i < progressPages.length; i += 1) {
            expect(progressPages[i]!).toBeGreaterThanOrEqual(progressPages[i - 1]!);
        }
        // Batching dramatically cuts worker RPC count compared to 40 single-page requests.
        const matchWorkerCalls = browserSearchWorkerClientMock.createBrowserSearchWorkerRequest.mock.calls.filter(
            ([type]) => type === 'matchPageText' || type === 'matchPageBatch',
        );
        expect(matchWorkerCalls.length).toBeLessThan(10);
        expect(matchWorkerCalls.some(([type]) => type === 'matchPageBatch')).toBe(true);

        // Fresh uncached capability with resultOffset='last' over batched cold scan keeps exact global ordinals.
        const freshCapability = createBrowserSearchCapability().capability;
        await freshCapability.resetCache();
        const lastResponse = await freshCapability.run('/tmp/batched-cold-last.pdf', 'token', {
            resultOffset: 'last',
        });
        expect(lastResponse.results.map((hit) => hit.matchIndex)).toEqual(Array.from({ length: pageCount }, (_, idx) => idx));
    });

    it('keeps cold literal batching intact on pages containing non-ASCII typography', async () => {
        const pageCount = 40;
        const pageBody = Array.from({ length: 40 }, () => 'Lorem ipsum — dolor sit amet, author’s note.').join(' ');
        const getPage = vi.fn(async (pageNumber: number) => ({
            view: searchPageView,
            getTextContent: vi.fn(async () => makeTextContent(`Page ${pageNumber} Ad ${pageBody}`)),
            cleanup: vi.fn(async () => {}),
        }));
        browserDocumentStoreMock.stat.mockResolvedValue({ size: 2048, modifiedAt: 100 });
        loadBrowserPdfDocumentMock.mockResolvedValue({
            numPages: pageCount,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const response = await capability.run('/tmp/batched-mixed-typography.pdf', 'Ad', {
            requestId: requireRequestId('batched-mixed-typography'),
        });
        expect(response.truncated).toBe(false);
        expect(response.results).toHaveLength(pageCount);
        const matchWorkerCalls = browserSearchWorkerClientMock.createBrowserSearchWorkerRequest.mock.calls.filter(
            ([type]) => type === 'matchPageText' || type === 'matchPageBatch',
        );
        expect(matchWorkerCalls.length).toBeLessThan(10);
        expect(matchWorkerCalls.some(([type]) => type === 'matchPageBatch')).toBe(true);
    });

    it.each([
        {
            label: 'ASCII literal',
            densePageText: Array.from({ length: 505 }, (_, index) => `valve-${index}`).join(' '),
            query: 'valve',
        },
        {
            label: 'typographic apostrophe folding',
            densePageText: Array.from({ length: 505 }, (_, index) => `a’${index}`).join(' '),
            query: "'",
        },
        {
            label: 'long-s folding',
            densePageText: Array.from({ length: 505 }, (_, index) => `ſ${index}`).join(' '),
            query: 's',
        },
        {
            label: 'Greek sigma case folding',
            densePageText: Array.from({ length: 505 }, (_, index) => `ς${index}`).join(' '),
            query: 'Σ',
        },
        {
            label: 'Unicode 16+ case folding (Ᲊ/ᲊ)',
            densePageText: Array.from({ length: 505 }, (_, index) => `ᲊ${index}`).join(' '),
            query: 'Ᲊ',
        },
    ])(
        'flushes a dense overflow page ($label) before extracting the next page so a failing later page never breaks truncated search',
        async ({ densePageText, query }) => {
            const getPage = vi.fn(async (pageNumber: number) => {
                if (pageNumber === 3) {
                    throw new Error('Page 3 extraction should never be requested after page 2 overflows the limit');
                }
                return {
                    view: searchPageView,
                    getTextContent: vi.fn(async () => makeTextContent(pageNumber === 1 ? 'no hits here' : densePageText)),
                    cleanup: vi.fn(async () => {}),
                };
            });
            browserDocumentStoreMock.stat.mockResolvedValue({ size: 3 });
            browserDocumentStoreMock.readRange.mockResolvedValue(new Uint8Array([1, 2, 3]));
            loadBrowserPdfDocumentMock.mockResolvedValue({
                numPages: 3,
                getPage,
                loadingTask: { destroy: vi.fn(async () => {}) },
            });

            const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
            const { capability } = createBrowserSearchCapability();
            const response = await capability.run('/tmp/dense-overflow.pdf', query);
            expect(response.truncated).toBe(true);
            expect(response.results).toHaveLength(500);
            expect(getPage).toHaveBeenCalledTimes(2);
        },
    );

    it('S3: rejects createBrowserSearchCapability().run() cleanly instead of hanging when a post-open range read fails during extraction', async () => {
        const pdfPath = 'browser://documents/test/post-open-range-failure.pdf';
        const docSize = 3 * 1024 * 1024;
        let fireRangeFailure: ((error: Error) => void) | undefined;
        const destroy = vi.fn(async () => {});
        const extractionStarted = Promise.withResolvers<void>();

        browserDocumentStoreMock.stat.mockResolvedValue({ size: docSize });
        browserDocumentStoreMock.readRange.mockImplementation(async (_path: string, _offset: number, length: number) =>
            new Uint8Array(length).fill(1),
        );

        loadBrowserPdfDocumentMock.mockImplementation(async (_stored: unknown, opts?: { onRangeReadFailure?: (error: Error) => void }) => {
            fireRangeFailure = opts?.onRangeReadFailure;
            return {
                numPages: 1,
                cleanup: vi.fn(async () => {}),
                loadingTask: { destroy },
                getPage: async () => ({
                    view: searchPageView,
                    cleanup: vi.fn(),
                    streamTextContent: () =>
                        new ReadableStream({
                            pull() {
                                extractionStarted.resolve();
                                return new Promise<never>(() => {});
                            },
                        }),
                    getTextContent: () => new Promise<never>(() => {}),
                }),
            };
        });

        const { createBrowserSearchCapability } = await import('@app/platform/browser-api/createBrowserSearchCapability');
        const { capability } = createBrowserSearchCapability();
        const pendingSearch = capability.run(pdfPath, 'needle');

        await extractionStarted.promise;
        expect(fireRangeFailure).toBeTypeOf('function');
        // Simulate revision drift notified by a post-open content-range read.
        browserDocumentStoreMock.getContentSignature.mockResolvedValue('content-token-drifted');
        fireRangeFailure!(new Error('Browser PDF source changed during range read'));

        await expect(pendingSearch).rejects.toThrow(/Browser PDF source changed/u);
        expect(destroy).toHaveBeenCalled();
    });
});
