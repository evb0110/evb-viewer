import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {
    getBrowserSearchWorkerRequestId,
    parseBrowserSearchWorkerRequest,
    type IBrowserSearchWorkerRequest,
    type IBrowserSearchWorkerResultMap,
    type TBrowserSearchWorkerRequestType,
    type TBrowserSearchWorkerResponse,
} from '@app/platform/browser-api/browserSearchWorker.types';
import {createNativeWasmToolLoader, type INativeWasmRequestObserver, type INativeWasmTool} from '@app/platform/browser/nativeWasmTool';
import {handlePrecompiledWasmModuleMessage} from '@app/platform/browser/loadWasmWithDeadline';
import {getErrorMessage} from '@app/utils/error';
import {isRecord} from '@contracts/runtimeGuards';
import {
    decodePdfSearchIndexWasmOutput,
    decodePdfSearchJsonOutput,
    encodePdfSearchWasmRequest,
    isLoadedSearchIndexAnswer,
    isNotLoadedSearchIndexAnswer,
    isStaleSearchIndexAnswer,
    PDF_SEARCH_MATCH_PAGE_RESPONSE_SCHEMA,
    PDF_SEARCH_WASM_EXPORT_PREFIX,
    PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
    PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
    PDF_SEARCH_WASM_RESIDENT_CACHE_MAX_BYTES,
    SEARCH_INDEX_RESPONSE_SCHEMA,
    SEARCH_INDEX_TEXT_BUDGET,
} from '@contracts/searchIndexWire';
import {SearchRegexLimitError, validateSearchQuery} from '@pdf-core/pdfSearchCore';
import {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';
import * as v from 'valibot';

const textEncoder = new TextEncoder();
const WORKER_INDEX_CACHE_MAX_BYTES = 32 * 1024 * 1024;
const WORKER_INDEX_CACHE_IDLE_TTL_MS = 15_000;

interface IWorkerCachedIndex {
    readonly documentRevision: string;
    readonly indexBytes: Uint8Array;
    readonly byteLength: number;
}

interface IWasmResidentDocument {
    readonly documentRevision: string;
    readonly tool: INativeWasmTool;
}

const workerIndexCache = new Map<string, IWorkerCachedIndex>();
const wasmResidentDocs = new Map<string, IWasmResidentDocument>();
let workerIndexCacheBytes = 0;
let workerIndexCacheEvictionEpoch = 0;
let workerIndexCacheIdleTimer: ReturnType<typeof setTimeout> | null = null;
let supportsResidentOps: boolean | null = null;
let activeWasmTool: INativeWasmTool | null = null;

const pdfSearchWasm = createNativeWasmToolLoader({
    path: browserWasmPath('evb-pdf-search.wasm'),
    prefix: PDF_SEARCH_WASM_EXPORT_PREFIX,
    runExport: 'run',
    label: 'PDF search WASM',
    maxRequestBytes: PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
    maxOutputBytes: PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
});

async function ensureSearchWasmTool(observer?: INativeWasmRequestObserver): Promise<INativeWasmTool> {
    const tool = await pdfSearchWasm.load(observer);
    if (activeWasmTool !== tool) {
        activeWasmTool = tool;
        wasmResidentDocs.clear();
        if (tool.clearOutput !== undefined && supportsResidentOps === null) {
            supportsResidentOps = true;
        }
    }
    return tool;
}

function tryEvictWasmResidentSync(documentRevision?: string) {
    if (activeWasmTool === null || supportsResidentOps !== true) {
        return;
    }
    try {
        pdfSearchWasm.callLoaded(
            activeWasmTool,
            encodePdfSearchWasmRequest(documentRevision === undefined ? {op: 'evictIndex'} : {op: 'evictIndex', documentRevision}),
        );
    } catch {
        activeWasmTool = null;
        wasmResidentDocs.clear();
    }
}

function clearWorkerIndexCacheIdleTimer() {
    if (workerIndexCacheIdleTimer !== null) {
        clearTimeout(workerIndexCacheIdleTimer);
        workerIndexCacheIdleTimer = null;
    }
}

function scheduleWorkerIndexCacheIdleClear() {
    clearWorkerIndexCacheIdleTimer();
    if (workerIndexCache.size === 0 && wasmResidentDocs.size === 0) {
        return;
    }
    workerIndexCacheIdleTimer = setTimeout(() => {
        workerIndexCacheIdleTimer = null;
        workerIndexCacheEvictionEpoch += 1;
        workerIndexCache.clear();
        workerIndexCacheBytes = 0;
        wasmResidentDocs.clear();
        tryEvictWasmResidentSync();
    }, WORKER_INDEX_CACHE_IDLE_TTL_MS);
}

function evictWorkerIndexCache(documentKey?: string) {
    workerIndexCacheEvictionEpoch += 1;
    if (documentKey === undefined) {
        workerIndexCache.clear();
        workerIndexCacheBytes = 0;
        wasmResidentDocs.clear();
        tryEvictWasmResidentSync();
        clearWorkerIndexCacheIdleTimer();
        return;
    }
    const resident = wasmResidentDocs.get(documentKey);
    if (resident !== undefined) {
        wasmResidentDocs.delete(documentKey);
        tryEvictWasmResidentSync(resident.documentRevision);
    }
    const existing = workerIndexCache.get(documentKey);
    if (existing) {
        workerIndexCache.delete(documentKey);
        workerIndexCacheBytes -= existing.byteLength;
    }
    if (workerIndexCache.size === 0 && wasmResidentDocs.size === 0) {
        clearWorkerIndexCacheIdleTimer();
    }
}

function getCachedWorkerIndex(documentKey: string, documentRevision: string): Uint8Array | null {
    const entry = workerIndexCache.get(documentKey);
    if (!entry) {
        return null;
    }
    if (entry.documentRevision !== documentRevision) {
        evictWorkerIndexCache(documentKey);
        return null;
    }
    workerIndexCache.delete(documentKey);
    workerIndexCache.set(documentKey, entry);
    scheduleWorkerIndexCacheIdleClear();
    return entry.indexBytes;
}

function storeCachedWorkerIndex(documentKey: string, documentRevision: string, indexBytes: Uint8Array) {
    evictWorkerIndexCache(documentKey);
    const byteLength = indexBytes.byteLength;
    if (byteLength === 0 || byteLength > WORKER_INDEX_CACHE_MAX_BYTES) {
        return;
    }
    while (workerIndexCache.size > 0 && workerIndexCacheBytes + byteLength > WORKER_INDEX_CACHE_MAX_BYTES) {
        const oldestKey = workerIndexCache.keys().next().value;
        if (typeof oldestKey !== 'string') {
            break;
        }
        evictWorkerIndexCache(oldestKey);
    }
    workerIndexCache.set(documentKey, {
        documentRevision,
        indexBytes,
        byteLength,
    });
    workerIndexCacheBytes += byteLength;
    scheduleWorkerIndexCacheIdleClear();
}

function recordWasmResidentDoc(documentKey: string, documentRevision: string, tool: INativeWasmTool) {
    // Remove any duplicate JS-side index copy for this document since WASM holds the parsed index.
    const existingJs = workerIndexCache.get(documentKey);
    if (existingJs) {
        workerIndexCache.delete(documentKey);
        workerIndexCacheBytes -= existingJs.byteLength;
    }
    for (const [key, entry] of wasmResidentDocs) {
        if (key !== documentKey && entry.documentRevision === documentRevision) {
            wasmResidentDocs.delete(key);
        }
    }
    wasmResidentDocs.delete(documentKey);
    wasmResidentDocs.set(documentKey, {documentRevision, tool});
    scheduleWorkerIndexCacheIdleClear();
}

function hasWasmResidentDoc(documentKey: string, documentRevision: string): boolean {
    const entry = wasmResidentDocs.get(documentKey);
    if (entry === undefined) {
        return false;
    }
    if (entry.documentRevision !== documentRevision || activeWasmTool === null || entry.tool !== activeWasmTool) {
        wasmResidentDocs.delete(documentKey);
        return false;
    }
    wasmResidentDocs.delete(documentKey);
    wasmResidentDocs.set(documentKey, entry);
    scheduleWorkerIndexCacheIdleClear();
    return true;
}

async function runWasm(request: Uint8Array, observer: INativeWasmRequestObserver) {
    const tool = await ensureSearchWasmTool(observer);
    const outcome = pdfSearchWasm.callLoaded(tool, request, undefined, observer);
    if (outcome.status === 'failed') {
        // Release cached index bytes on WASM failure/memory pressure.
        evictWorkerIndexCache();
        throw new Error(outcome.error.message);
    }
    return outcome.output;
}

async function handleIndexRequest(
    request: IBrowserSearchWorkerRequest<'index'>,
    observer: INativeWasmRequestObserver,
): Promise<{
    data: IBrowserSearchWorkerResultMap['index'];
    transfer: Transferable[];
}> {
    const {documentKey, documentRevision, pageCount, pagesBuffer, maxPageTextBytes, maxTotalTextBytes} = request.payload;
    if (documentKey !== undefined) {
        evictWorkerIndexCache(documentKey);
    }
    const cacheEpoch = workerIndexCacheEvictionEpoch;
    const output = await runWasm(
        encodePdfSearchWasmRequest(
            {
                op: 'index',
                documentRevision,
                pageCount,
                maxPageTextBytes: maxPageTextBytes ?? SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                maxTotalTextBytes: maxTotalTextBytes ?? SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
            },
            pagesBuffer,
        ),
        observer,
    );
    const decoded = decodePdfSearchIndexWasmOutput(output);
    if (
        documentKey !== undefined &&
        workerIndexCacheEvictionEpoch === cacheEpoch &&
        decoded.indexBytes.byteLength > 0 &&
        decoded.indexBytes.byteLength <= WORKER_INDEX_CACHE_MAX_BYTES
    ) {
        let loadedInWasm = false;
        if (supportsResidentOps !== false && decoded.indexBytes.byteLength <= PDF_SEARCH_WASM_RESIDENT_CACHE_MAX_BYTES) {
            const tool = await ensureSearchWasmTool(observer);
            const loadOutcome = pdfSearchWasm.callLoaded(
                tool,
                encodePdfSearchWasmRequest({op: 'loadIndex', documentRevision}, decoded.indexBytes),
                undefined,
                observer,
            );
            if (loadOutcome.status === 'succeeded') {
                const parsedLoad = decodePdfSearchJsonOutput(loadOutcome.output);
                if (isLoadedSearchIndexAnswer(parsedLoad)) {
                    supportsResidentOps = true;
                    if (parsedLoad.loaded && workerIndexCacheEvictionEpoch === cacheEpoch) {
                        recordWasmResidentDoc(documentKey, documentRevision, tool);
                        loadedInWasm = true;
                    } else if (parsedLoad.loaded) {
                        tryEvictWasmResidentSync(documentRevision);
                    }
                }
            } else if (loadOutcome.error.code === 'invalid-request') {
                supportsResidentOps = false;
            }
        }
        if (!loadedInWasm && workerIndexCacheEvictionEpoch === cacheEpoch) {
            // Fallback for older WASM binaries without resident LRU: retain a worker-owned copy before transferring.
            storeCachedWorkerIndex(documentKey, documentRevision, decoded.indexBytes.slice());
        }
    }
    return {
        data: decoded,
        transfer: [decoded.indexBytes.buffer],
    };
}

async function handleSearchRequest(
    request: IBrowserSearchWorkerRequest<'search'>,
    observer: INativeWasmRequestObserver,
): Promise<IBrowserSearchWorkerResultMap['search']> {
    const {documentKey, indexBytes, documentRevision, query, options, limit, contextChars, resultOffset} = request.payload;
    validateSearchQuery(query, options);
    const cacheEpoch = workerIndexCacheEvictionEpoch;
    const queryHeaderFields = {
        documentRevision,
        query,
        limit,
        contextChars,
        ...(resultOffset === undefined ? {} : {resultOffset}),
        matchCase: options.matchCase,
        wholeWord: options.wholeWord,
        useRegex: options.useRegex,
    };

    const residentHit =
        indexBytes === undefined &&
        documentKey !== undefined &&
        supportsResidentOps !== false &&
        hasWasmResidentDoc(documentKey, documentRevision);
    const effectiveIndexBytes =
        indexBytes ?? (residentHit || documentKey === undefined ? null : getCachedWorkerIndex(documentKey, documentRevision));

    if (!residentHit && effectiveIndexBytes === null) {
        return {cacheMiss: true};
    }

    // Warm the WASM instance before signaling start so cold download/compile never spends the timeout.
    const tool = await ensureSearchWasmTool(observer);
    self.postMessage({
        id: request.id,
        started: true,
    } satisfies TBrowserSearchWorkerResponse);

    let decoded: unknown = null;
    if (residentHit) {
        const residentOutcome = pdfSearchWasm.callLoaded(
            tool,
            encodePdfSearchWasmRequest({
                op: 'searchLoaded',
                ...queryHeaderFields,
            }),
            undefined,
            observer,
        );
        if (residentOutcome.status === 'succeeded') {
            const candidate = decodePdfSearchJsonOutput(residentOutcome.output);
            supportsResidentOps = true;
            if (isNotLoadedSearchIndexAnswer(candidate)) {
                if (documentKey !== undefined) {
                    wasmResidentDocs.delete(documentKey);
                }
                const fallbackBytes = documentKey === undefined ? null : getCachedWorkerIndex(documentKey, documentRevision);
                if (fallbackBytes === null) {
                    return {cacheMiss: true};
                }
                decoded = decodePdfSearchJsonOutput(
                    await runWasm(encodePdfSearchWasmRequest({op: 'search', ...queryHeaderFields}, fallbackBytes), observer),
                );
            } else {
                decoded = candidate;
            }
        } else if (residentOutcome.error.code === 'invalid-request') {
            supportsResidentOps = false;
            if (documentKey !== undefined) {
                wasmResidentDocs.delete(documentKey);
            }
            const fallbackBytes = documentKey === undefined ? null : getCachedWorkerIndex(documentKey, documentRevision);
            if (fallbackBytes === null) {
                return {cacheMiss: true};
            }
            decoded = decodePdfSearchJsonOutput(
                await runWasm(encodePdfSearchWasmRequest({op: 'search', ...queryHeaderFields}, fallbackBytes), observer),
            );
        } else {
            evictWorkerIndexCache();
            throw new Error(residentOutcome.error.message);
        }
    }

    if (decoded === null) {
        const output = await runWasm(
            encodePdfSearchWasmRequest(
                {
                    op: 'search',
                    ...queryHeaderFields,
                },
                effectiveIndexBytes!,
            ),
            observer,
        );
        decoded = decodePdfSearchJsonOutput(output);
    }
    if (isStaleSearchIndexAnswer(decoded)) {
        if (documentKey !== undefined) {
            evictWorkerIndexCache(documentKey);
        }
        return {stale: true};
    }
    const parsed = v.safeParse(SEARCH_INDEX_RESPONSE_SCHEMA, decoded, {abortEarly: true});
    if (!parsed.success) {
        throw new Error('evb-pdf-search returned an invalid search response');
    }
    if (indexBytes !== undefined && documentKey !== undefined) {
        if (workerIndexCacheEvictionEpoch === cacheEpoch) {
            if (supportsResidentOps === true && indexBytes.byteLength <= PDF_SEARCH_WASM_RESIDENT_CACHE_MAX_BYTES) {
                recordWasmResidentDoc(documentKey, documentRevision, tool);
            } else {
                storeCachedWorkerIndex(documentKey, documentRevision, indexBytes);
            }
        } else {
            // An eviction arrived while this hydrating search was awaiting WASM; do not retain it.
            tryEvictWasmResidentSync(documentRevision);
        }
    }
    return parsed.output;
}

async function runMatchPageWasm(
    text: string,
    query: string,
    options: {matchCase: boolean; wholeWord: boolean; useRegex: boolean},
    maxMatches: number,
    resultOffset: number | 'last' | undefined,
    observer: INativeWasmRequestObserver,
) {
    const output = await runWasm(
        encodePdfSearchWasmRequest(
            {
                op: 'matchPage',
                query,
                matchCase: options.matchCase,
                wholeWord: options.wholeWord,
                useRegex: options.useRegex,
                maxMatches,
                ...(resultOffset === undefined ? {} : {resultOffset}),
            },
            textEncoder.encode(text),
        ),
        observer,
    );
    const parsed = v.safeParse(PDF_SEARCH_MATCH_PAGE_RESPONSE_SCHEMA, decodePdfSearchJsonOutput(output), {abortEarly: true});
    if (!parsed.success) {
        throw new Error('evb-pdf-search returned an invalid page match response');
    }
    return parsed.output;
}

async function handleMatchPageTextRequest(
    request: IBrowserSearchWorkerRequest<'matchPageText'>,
    observer: INativeWasmRequestObserver,
): Promise<IBrowserSearchWorkerResultMap['matchPageText']> {
    const {text, query, options, maxMatches, resultOffset} = request.payload;
    validateSearchQuery(query, options);
    if (text.length === 0) {
        return {
            matches: [],
            truncated: false,
            matchCount: 0,
            matchingMs: 0,
        };
    }
    await pdfSearchWasm.load(observer);
    const startedAtMs = Date.now();
    self.postMessage({
        id: request.id,
        started: true,
    } satisfies TBrowserSearchWorkerResponse);
    const parsed = await runMatchPageWasm(text, query, options, maxMatches, resultOffset, observer);
    return {
        ...parsed,
        matchingMs: Date.now() - startedAtMs,
    };
}

async function handleMatchPageBatchRequest(
    request: IBrowserSearchWorkerRequest<'matchPageBatch'>,
    observer: INativeWasmRequestObserver,
): Promise<IBrowserSearchWorkerResultMap['matchPageBatch']> {
    const {pages, query, options, maxMatches, resultOffset} = request.payload;
    validateSearchQuery(query, options);
    if (pages.every((page) => page.text.length === 0)) {
        return {
            pages: pages.map((page) => ({
                pageNumber: page.pageNumber,
                matches: [],
                truncated: false,
                matchCount: 0,
            })),
            matchingMs: 0,
        };
    }
    await pdfSearchWasm.load(observer);
    const startedAtMs = Date.now();
    self.postMessage({
        id: request.id,
        started: true,
    } satisfies TBrowserSearchWorkerResponse);
    const pageResults: IBrowserSearchWorkerResultMap['matchPageBatch']['pages'] = [];
    let batchMatchedCount = 0;
    let collectedCount = 0;
    for (const page of pages) {
        if (page.text.length === 0) {
            pageResults.push({
                pageNumber: page.pageNumber,
                matches: [],
                truncated: false,
                matchCount: 0,
            });
            continue;
        }
        const pageOffset = resultOffset === 'last' ? 'last' : Math.max(0, (resultOffset ?? 0) - batchMatchedCount);
        const pageMaxMatches = resultOffset === 'last' ? maxMatches : maxMatches - collectedCount;
        if (resultOffset !== 'last' && pageMaxMatches <= 0) {
            break;
        }
        const matched = await runMatchPageWasm(page.text, query, options, pageMaxMatches, pageOffset, observer);
        pageResults.push({
            pageNumber: page.pageNumber,
            ...matched,
        });
        batchMatchedCount += matched.matchCount;
        collectedCount += matched.matches.length;
        if (resultOffset !== 'last' && (matched.truncated || collectedCount >= maxMatches)) {
            break;
        }
    }
    return {
        pages: pageResults,
        matchingMs: Date.now() - startedAtMs,
    };
}

// The worker only builds and searches text via evb-pdf-search.wasm. Page text
// comes from the renderer's own PDF or DjVu document, so terminating this
// worker on cancel never touches a document.
self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    if (isRecord(event.data) && event.data.type === 'evictCache') {
        evictWorkerIndexCache(typeof event.data.documentKey === 'string' ? event.data.documentKey : undefined);
        return;
    }
    const request = parseBrowserSearchWorkerRequest(event.data);
    if (request === null) {
        const id = getBrowserSearchWorkerRequestId(event.data);
        if (id !== null) {
            self.postMessage({
                id,
                ok: false,
                error: 'Invalid browser search worker request',
            } satisfies TBrowserSearchWorkerResponse);
        }
        return;
    }

    // Browser Search touches no files, so its I/O sample is zero rather than unobserved.
    const telemetry = new WasmJobCollector();
    telemetry.observeIo();
    const observer = pdfSearchWasm.beginRequest(telemetry);
    telemetry.begin('executeMs');
    const readDiagnostics = () => {
        telemetry.end('executeMs');
        return {...pdfSearchWasm.readMemorySample(observer, 'search'), telemetry: telemetry.summary()};
    };
    try {
        let data: IBrowserSearchWorkerResultMap[TBrowserSearchWorkerRequestType];
        let transfer: Transferable[] = [];
        switch (request.type) {
            case 'index': {
                const outcome = await handleIndexRequest(request, observer);
                data = outcome.data;
                transfer = outcome.transfer;
                break;
            }
            case 'search':
                data = await handleSearchRequest(request, observer);
                break;
            case 'matchPageText':
                data = await handleMatchPageTextRequest(request, observer);
                break;
            case 'matchPageBatch':
                data = await handleMatchPageBatchRequest(request, observer);
                break;
        }
        self.postMessage(
            {
                id: request.id,
                type: request.type,
                ok: true,
                data,
                ...readDiagnostics(),
            } as TBrowserSearchWorkerResponse,
            transfer,
        );
    } catch (error) {
        self.postMessage({
            id: request.id,
            ok: false,
            error: getErrorMessage(error),
            ...(error instanceof SearchRegexLimitError ? {errorCode: 'SEARCH_REGEX_LIMIT' as const} : {}),
            ...readDiagnostics(),
        } satisfies TBrowserSearchWorkerResponse);
    }
});
