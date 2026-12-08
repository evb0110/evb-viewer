import {mkdir, open, type FileHandle} from 'node:fs/promises';
import {dirname, join} from 'node:path';
import {
    type TSearchResultOffset,
    type IPdfSearchResult,
    type IResolvedSearchMatchOptions,
    SEARCH_EXCERPT_CONTEXT_CHARS,
    SEARCH_RESULT_LIMIT,
} from '@contracts/search';
import {
    encodePdfSearchPageRecord,
    isStaleSearchIndexAnswer,
    SEARCH_INDEX_COVERAGE_SCHEMA,
    SEARCH_INDEX_RESPONSE_SCHEMA,
    SEARCH_INDEX_TEXT_BUDGET,
    type IPdfSearchWasmQueryFields,
    type ISearchIndexCoverage,
    type ISearchIndexResponse,
} from '@contracts/searchIndexWire';
import {registerMainOperation, runWithMainOperationCancellationSignal} from '@electron/operation-lifecycle/mainOperationLifecycle';
import type {IPageText} from '@electron/features/search/pageText';
import {evictPdfSearchWorkerIndexCache, runPdfSearchWorkerCommand} from '@electron/features/search/pdfSearchWorkerClient';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {createManagedScratchTempDir, removeManagedScratchTempDir, type TManagedScratchPrefix} from '@electron/utils/managedScratchTemp';
import {getWorkingCopyDerivedPath, isWorkingCopyDocumentPath} from '@electron/file-access/documentStore';
import * as v from 'valibot';

// Reuse a managed scratch prefix swept by `cleanupStaleAppTempNamespaces` so
// crash/force-quit orphans are reclaimed automatically on a later startup.
const SEARCH_SPOOL_SCRATCH_PREFIX: TManagedScratchPrefix = 'pdf-page-ops-';

/**
 * A document whose text is indexed for search. The index file is a derived
 * cache keyed by the document revision: `evb-pdf-search.wasm` reports a missing
 * or foreign-revision file as stale and the index is rebuilt from `readPages`.
 */
export interface ISearchIndexedDocument {
    indexPath: string;
    documentRevision: string;
    /**
     * Versioned text-identity token (`ti1:...`) for the current document
     * revision, when supplied by the document store manifest. Revisions sharing
     * the same `textIdentity` reuse the search index; when absent/legacy, falls
     * back to `documentRevision`.
     */
    textIdentity?: string | null;
    /** The working copy whose close cancels an index build. */
    workingCopyPath?: string;
    /** The document's page count, so coverage stays whole when the index ends early. */
    readPageCount?(signal: AbortSignal): Promise<number>;
    /** Progress may precede the text; streamed page numbers must not go below it. */
    readPages(signal: AbortSignal, pageCount: number | undefined, onProgress: (pageNumber: number) => void): AsyncIterable<IPageText>;
}

export interface ISearchQueryOptions extends IResolvedSearchMatchOptions {
    pages?: readonly number[];
    limit?: number;
    resultOffset?: TSearchResultOffset;
}

function searchIndexIdentityKey(document: ISearchIndexedDocument) {
    const textIdentity = typeof document.textIdentity === 'string' && document.textIdentity.length > 0 ? document.textIdentity : null;
    return textIdentity !== null ? `ti:${textIdentity}` : `rev:${document.documentRevision}`;
}

/**
 * Names how page text is extracted. Changing extraction changes this, so
 * indexes built the old way no longer match their document and are rebuilt.
 */
function indexRevision(document: ISearchIndexedDocument) {
    return `text-9:${searchIndexIdentityKey(document)}`;
}

export function getSearchIndexPath(documentPath: string) {
    return isWorkingCopyDocumentPath(documentPath)
        ? getWorkingCopyDerivedPath(documentPath, 'search-index')
        : `${documentPath}.evb-search-index`;
}

function unwrapIndexAnswer(value: unknown) {
    return isStaleSearchIndexAnswer(value) ? null : value;
}

async function writeRecordToHandle(handle: FileHandle, bytes: Uint8Array, position: number): Promise<void> {
    let offset = 0;
    while (offset < bytes.byteLength) {
        const {bytesWritten} = await handle.write(bytes, offset, bytes.byteLength - offset, position + offset);
        if (bytesWritten <= 0) {
            throw new Error('Failed to write search pages spool record');
        }
        offset += bytesWritten;
    }
}

interface IIndexBuildFollower {
    /** A page was reached; once its record is written to the spool, `input.committedBytes` includes it. */
    onProgress?(pagesScanned: number): void;
}

interface IIndexBuild {
    promise: Promise<ISearchIndexCoverage>;
    followers: Set<IIndexBuildFollower>;
    /** Active provisional matchers reading disjoint committed byte ranges from the append-only spool. */
    provisionalReaders: Set<() => void>;
    /** Registers an asynchronous reader exit proof that must settle before removing the spool. */
    addReaderExitProof: (proof: Promise<void>) => void;
    releaseSpoolIfUnused: () => void;
    /** Main-owned append-only binary spool of framed page records shared across provisional search and final indexing. */
    input: {
        spoolRoot: string | null;
        spoolDir: string | null;
        spoolPath: string | null;
        committedBytes: number;
        pagesScanned: number;
        extractionComplete: boolean;
        writerClosed: boolean;
        indexingActive: boolean;
    };
    cancel: () => void;
}

const builds = new Map<string, IIndexBuild>();

/**
 * Runs a build outside the cancellation of the request that starts it: the
 * build is shared, so the first search's invoke ending must not stop it for
 * the searches that joined it.
 */
const SHARED_BUILD_CANCELLATION = new AbortController().signal;

async function collectIndexInputToSpool(
    pages: AsyncIterable<IPageText>,
    handle: FileHandle,
    input: IIndexBuild['input'],
    onPage: (page: IPageText) => void,
    signal: AbortSignal,
) {
    let totalTextBytes = 0;
    for await (const page of pages) {
        signal.throwIfAborted();
        const textBytes = Buffer.byteLength(page.text);
        totalTextBytes += textBytes;
        if (
            page.overBudget === true ||
            textBytes > SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes ||
            totalTextBytes > SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes
        ) {
            const overBudgetRecord = encodePdfSearchPageRecord({
                pageNumber: page.pageNumber,
                overBudget: true,
            });
            await writeRecordToHandle(handle, overBudgetRecord, input.committedBytes);
            input.committedBytes += overBudgetRecord.byteLength;
            return;
        }
        const record = encodePdfSearchPageRecord({
            pageNumber: page.pageNumber,
            text: page.text,
        });
        await writeRecordToHandle(handle, record, input.committedBytes);
        input.committedBytes += record.byteLength;
        onPage(page);
    }
}

async function runIndexBuild(
    document: ISearchIndexedDocument,
    followers: ReadonlySet<IIndexBuildFollower>,
    input: IIndexBuild['input'],
    addReaderExitProof: (proof: Promise<void>) => void,
    releaseSpoolIfUnused: () => void,
    signal: AbortSignal,
) {
    await mkdir(dirname(document.indexPath), {recursive: true});
    const pageCount = await document.readPageCount?.(signal);
    const reportProgress = (pageNumber: number) => {
        input.pagesScanned = Math.max(input.pagesScanned, pageNumber);
        for (const follower of followers) {
            follower.onProgress?.(input.pagesScanned);
        }
    };
    let handle: FileHandle | null = null;
    let rawCoverage: unknown;
    try {
        const scratchRoot = getAppTempDir();
        const spoolDir = await createManagedScratchTempDir(SEARCH_SPOOL_SCRATCH_PREFIX, scratchRoot);
        const spoolPath = join(spoolDir, 'pages.spool');
        input.spoolRoot = scratchRoot;
        input.spoolDir = spoolDir;
        input.spoolPath = spoolPath;
        handle = await open(spoolPath, 'wx', 0o600);
        // Extraction finishes and closes the spool writer before the indexer runs
        // over the immutable completed prefix [0, finalLength).
        await collectIndexInputToSpool(
            document.readPages(signal, pageCount, reportProgress),
            handle,
            input,
            (page) => reportProgress(page.pageNumber),
            signal,
        );
        await handle.close();
        handle = null;
        input.writerClosed = true;
        input.extractionComplete = true;
        const finalLength = input.committedBytes;
        input.indexingActive = true;
        try {
            rawCoverage = await runPdfSearchWorkerCommand(
                {
                    op: 'index',
                    indexPath: document.indexPath,
                    documentRevision: indexRevision(document),
                    ...(pageCount !== undefined && pageCount > 0 ? {pageCount} : {}),
                    maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                    maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                    pagesSpool: {
                        path: spoolPath,
                        offset: 0,
                        length: finalLength,
                    },
                },
                signal,
                {onTerminationProof: addReaderExitProof},
            );
        } finally {
            input.indexingActive = false;
        }
    } finally {
        if (handle !== null) {
            await handle.close().catch(() => undefined);
            handle = null;
        }
        input.writerClosed = true;
        input.extractionComplete = true;
        input.indexingActive = false;
        releaseSpoolIfUnused();
        if (signal.aborted) {
            evictPdfSearchWorkerIndexCache(document.indexPath);
        }
    }
    const parsed = v.safeParse(SEARCH_INDEX_COVERAGE_SCHEMA, unwrapIndexAnswer(rawCoverage), {abortEarly: true});
    if (!parsed.success) {
        throw new Error('evb-pdf-search index returned an invalid coverage report');
    }
    return parsed.output;
}

function startIndexBuild(document: ISearchIndexedDocument, key: string) {
    const operation = registerMainOperation({
        kind: 'abortable-work',
        workingCopyPath: document.workingCopyPath,
        // The build listens to operation.signal; also evict any cached index when its working copy closes.
        cancel: () => {
            evictPdfSearchWorkerIndexCache(document.indexPath);
        },
    });
    const {signal} = operation;
    const followers = new Set<IIndexBuildFollower>();
    const provisionalReaders = new Set<() => void>();
    const readerExitProofs = new Set<Promise<void>>();
    let spoolCleanupScheduled = false;
    const input: IIndexBuild['input'] = {
        spoolRoot: null,
        spoolDir: null,
        spoolPath: null,
        committedBytes: 0,
        pagesScanned: 0,
        extractionComplete: false,
        writerClosed: false,
        indexingActive: false,
    };
    const addReaderExitProof = (proof: Promise<void>) => {
        readerExitProofs.add(proof);
        void proof.finally(() => {
            readerExitProofs.delete(proof);
        });
    };
    const releaseSpoolIfUnused = () => {
        if (!input.extractionComplete || !input.writerClosed) {
            return;
        }
        for (const releaseIfDrained of [...provisionalReaders]) {
            releaseIfDrained();
        }
        if (input.indexingActive || provisionalReaders.size > 0 || spoolCleanupScheduled) {
            return;
        }
        const dirToRemove = input.spoolDir;
        const rootToRemove = input.spoolRoot;
        if (dirToRemove === null || rootToRemove === null) {
            return;
        }
        spoolCleanupScheduled = true;
        input.spoolRoot = null;
        input.spoolDir = null;
        input.spoolPath = null;
        const pendingProofs = [...readerExitProofs];
        const removeDir = () => removeManagedScratchTempDir(dirToRemove, SEARCH_SPOOL_SCRATCH_PREFIX, rootToRemove).catch(() => undefined);
        if (pendingProofs.length === 0) {
            void removeDir();
        } else {
            void Promise.allSettled(pendingProofs).then(removeDir);
        }
    };
    // A build that is stopping is no longer joined: a search that arrives
    // while it unwinds starts a fresh build instead of sharing its failure.
    const release = () => {
        if (builds.get(key) === build) {
            builds.delete(key);
        }
    };
    signal.addEventListener('abort', release, {once: true});
    const build: IIndexBuild = {
        promise: runIndexBuild(document, followers, input, addReaderExitProof, releaseSpoolIfUnused, signal).finally(() => {
            signal.removeEventListener('abort', release);
            release();
            operation.complete();
        }),
        followers,
        provisionalReaders,
        addReaderExitProof,
        releaseSpoolIfUnused,
        input,
        cancel: () => operation.abort('Search index build canceled'),
    };
    builds.set(key, build);
    return build;
}

/**
 * The document's index build for its revision: the running one, or a new
 * one. A build is not tied to the search that started it, so a newer query
 * joins it. Closing the working copy or shutting down stops it.
 */
function reserveIndexBuild(document: ISearchIndexedDocument) {
    const key = `${document.indexPath}\0${searchIndexIdentityKey(document)}`;
    return builds.get(key) ?? runWithMainOperationCancellationSignal(SHARED_BUILD_CANCELLATION, () => startIndexBuild(document, key));
}

/** Waits for a build, following its progress until it settles or `signal` aborts. */
async function awaitIndexBuild(
    build: IIndexBuild,
    onProgress: ((pagesScanned: number) => void) | undefined,
    signal: AbortSignal | undefined,
) {
    const follower = {...(onProgress === undefined ? {} : {onProgress})};
    build.followers.add(follower);
    try {
        return await awaitWithSignal(build.promise, signal);
    } finally {
        build.followers.delete(follower);
    }
}

/**
 * Builds the document's index once per revision; concurrent callers share
 * the build and its progress. A caller that gives up stops following it.
 */
export function buildSearchIndex(
    document: ISearchIndexedDocument,
    context: {
        signal?: AbortSignal;
        onProgress?: (pagesScanned: number) => void;
    } = {},
): Promise<ISearchIndexCoverage> {
    context.signal?.throwIfAborted();
    const build = reserveIndexBuild(document);
    if (build.input.pagesScanned > 0) {
        context.onProgress?.(build.input.pagesScanned);
    }
    return awaitIndexBuild(build, context.onProgress, context.signal);
}

/** Stops index builds for a document whose revision moved on and evicts its in-worker cached index. */
export function cancelSearchIndexBuilds(indexPath: string) {
    for (const [key, build] of builds) {
        if (key.startsWith(`${indexPath}\0`)) {
            build.cancel();
        }
    }
    evictPdfSearchWorkerIndexCache(indexPath);
}

/** Cancels and awaits every in-flight shared search index build during shutdown. */
export async function cancelAllSearchIndexBuilds(): Promise<void> {
    const active = [...builds.values()];
    for (const build of active) {
        build.cancel();
    }
    await Promise.allSettled(active.map((build) => build.promise));
}

/** Evicts cached search index bytes from live desktop search workers. */
export function evictSearchIndexCache(indexPath?: string) {
    evictPdfSearchWorkerIndexCache(indexPath);
}

const log = createLogger('search-index');

/** The first window of a query over the pages extracted so far, in document order. */
export interface IProvisionalSearchMatches {
    results: IPdfSearchResult[];
    /** A match past the window exists, as in the indexed answer. */
    truncated: boolean;
}

function searchQueryFields(query: string, options: ISearchQueryOptions): IPdfSearchWasmQueryFields {
    return {
        query,
        limit: options.limit ?? SEARCH_RESULT_LIMIT,
        contextChars: SEARCH_EXCERPT_CONTEXT_CHARS,
        ...(options.resultOffset === undefined ? {} : {resultOffset: options.resultOffset}),
        matchCase: options.matchCase,
        wholeWord: options.wholeWord,
        useRegex: options.useRegex,
        ...(options.pages && options.pages.length > 0 ? {pages: options.pages} : {}),
    };
}

function parseSearchResponse(response: unknown) {
    const parsed = v.safeParse(SEARCH_INDEX_RESPONSE_SCHEMA, response, {abortEarly: true});
    if (!parsed.success) {
        throw new Error('evb-pdf-search returned an invalid search response');
    }
    return parsed.output;
}

/**
 * Streams the first window of a literal query while its index is built. Each
 * provisional pass scans only newly committed byte ranges `[offset, length)`
 * of the build's append-only spool rather than re-reading or serializing
 * preceding pages. The indexed answer replaces these matches, so a failure
 * only ends them.
 */
function followProvisionalMatches(
    build: IIndexBuild,
    document: ISearchIndexedDocument,
    queryFields: IPdfSearchWasmQueryFields,
    onMatches: (matches: IProvisionalSearchMatches) => void,
) {
    const controller = new AbortController();
    const limit = Math.max(1, queryFields.limit ?? SEARCH_RESULT_LIMIT);
    const accumulatedResults: IPdfSearchResult[] = [];
    let searchedOffset = 0;
    let totalMatchCount = 0;
    let reported = false;
    let finished = false;
    let running: Promise<void> | null = null;
    const searchDelta = async (spoolPath: string, offset: number, length: number) => {
        const remainingLimit = limit - accumulatedResults.length;
        const probingOverflow = remainingLimit <= 0;
        const raw = await runPdfSearchWorkerCommand(
            {
                op: 'searchPages',
                documentRevision: indexRevision(document),
                allowRegex: false,
                pagesSpool: {
                    path: spoolPath,
                    offset,
                    length,
                },
                ...queryFields,
                limit: probingOverflow ? 1 : remainingLimit,
                resultOffset: 0,
            },
            controller.signal,
            {onTerminationProof: build.addReaderExitProof},
        );
        const response = parseSearchResponse(raw);
        if (controller.signal.aborted) {
            return;
        }
        if (probingOverflow) {
            if (response.results.length > 0 || response.truncated) {
                finished = true;
                reported = true;
                onMatches({
                    results: accumulatedResults.slice(),
                    truncated: true,
                });
            }
            return;
        }
        if (response.results.length > 0) {
            for (const hit of response.results) {
                accumulatedResults.push({
                    ...hit,
                    matchIndex: totalMatchCount + hit.matchIndex,
                });
            }
            totalMatchCount += response.results.length;
        }
        const truncated = response.truncated;
        if (!reported && accumulatedResults.length === 0 && !truncated) {
            return;
        }
        if (response.results.length > 0 || truncated) {
            reported = true;
            onMatches({
                results: accumulatedResults.slice(),
                truncated,
            });
        }
        // The window holds the first matches in page order; once a match past
        // it exists, more pages cannot change it.
        finished ||= truncated;
    };
    const releaseIfDrained = () => {
        if (
            running === null &&
            (finished || controller.signal.aborted || (build.input.extractionComplete && build.input.committedBytes <= searchedOffset))
        ) {
            if (build.provisionalReaders.delete(releaseIfDrained)) {
                build.releaseSpoolIfUnused();
            }
        }
    };
    const schedule = () => {
        const {spoolPath, committedBytes} = build.input;
        if (finished || controller.signal.aborted) {
            releaseIfDrained();
            return;
        }
        if (running !== null) {
            return;
        }
        if (spoolPath === null || committedBytes <= searchedOffset) {
            releaseIfDrained();
            return;
        }
        const rangeOffset = searchedOffset;
        const rangeLength = committedBytes - rangeOffset;
        searchedOffset = committedBytes;
        running = searchDelta(spoolPath, rangeOffset, rangeLength)
            .catch((error: unknown) => {
                finished = true;
                if (!controller.signal.aborted) {
                    log.debug('Provisional search matches stopped', {error: getErrorMessage(error)});
                }
            })
            .finally(() => {
                running = null;
                schedule();
            });
    };
    const follower = {onProgress: schedule};
    build.provisionalReaders.add(releaseIfDrained);
    build.followers.add(follower);
    schedule();
    return async () => {
        controller.abort();
        build.followers.delete(follower);
        while (running !== null) {
            await running;
        }
        releaseIfDrained();
    };
}

function awaitWithSignal<T>(promise: Promise<T>, signal: AbortSignal | undefined) {
    if (!signal) {
        return promise;
    }
    signal.throwIfAborted();
    return new Promise<T>((resolve, reject) => {
        const abort = () => reject(signal.reason);
        signal.addEventListener('abort', abort, {once: true});
        promise.then(resolve, reject).finally(() => signal.removeEventListener('abort', abort));
    });
}

/** Searches an already-built search index without triggering a full index build on cache miss. */
export async function searchExistingIndex(
    document: ISearchIndexedDocument,
    query: string,
    options: ISearchQueryOptions,
    context: {signal?: AbortSignal} = {},
): Promise<ISearchIndexResponse | null> {
    const queryFields = searchQueryFields(query, options);
    const response = unwrapIndexAnswer(
        await runPdfSearchWorkerCommand(
            {
                op: 'search',
                indexPath: document.indexPath,
                documentRevision: indexRevision(document),
                ...queryFields,
            },
            context.signal,
        ),
    );
    return response === null ? null : parseSearchResponse(response);
}

/** Searches a bounded set of extracted page texts through the search worker without building a full index. */
export async function searchPdfPages(
    document: ISearchIndexedDocument,
    pages: ReadonlyArray<{pageNumber: number; text: string}>,
    query: string,
    options: ISearchQueryOptions,
    context: {signal?: AbortSignal} = {},
): Promise<ISearchIndexResponse> {
    const queryFields = searchQueryFields(query, options);
    const scratchRoot = getAppTempDir();
    const spoolDir = await createManagedScratchTempDir(SEARCH_SPOOL_SCRATCH_PREFIX, scratchRoot);
    const spoolPath = join(spoolDir, 'pages.spool');
    const exitProofs: Promise<void>[] = [];
    let handle: FileHandle | null = null;
    try {
        handle = await open(spoolPath, 'wx', 0o600);
        let writtenBytes = 0;
        for (const page of pages) {
            const record = encodePdfSearchPageRecord({
                pageNumber: page.pageNumber,
                text: page.text,
            });
            await writeRecordToHandle(handle, record, writtenBytes);
            writtenBytes += record.byteLength;
        }
        await handle.close();
        handle = null;
        const raw = await runPdfSearchWorkerCommand(
            {
                op: 'searchPages',
                documentRevision: indexRevision(document),
                allowRegex: true,
                pagesSpool: {
                    path: spoolPath,
                    offset: 0,
                    length: writtenBytes,
                },
                ...queryFields,
            },
            context.signal,
            {onTerminationProof: (proof) => exitProofs.push(proof)},
        );
        return parseSearchResponse(raw);
    } finally {
        if (handle !== null) {
            await handle.close().catch(() => undefined);
        }
        const removeSpool = () => removeManagedScratchTempDir(spoolDir, SEARCH_SPOOL_SCRATCH_PREFIX, scratchRoot).catch(() => undefined);
        if (exitProofs.length === 0) {
            await removeSpool();
        } else {
            void Promise.allSettled(exitProofs).then(removeSpool);
        }
    }
}

/** Searches the document, building its index first when it is missing or stale. */
export async function searchIndexedDocument(
    document: ISearchIndexedDocument,
    query: string,
    options: ISearchQueryOptions,
    context: {
        signal?: AbortSignal;
        onIndexProgress?: (pagesScanned: number) => void;
        /**
         * While the index is built, the first window of a literal query as
         * extraction reaches it. The returned response replaces it.
         */
        onProvisionalMatches?: (matches: IProvisionalSearchMatches) => void;
    } = {},
): Promise<ISearchIndexResponse> {
    const existing = await searchExistingIndex(document, query, options, context.signal === undefined ? {} : {signal: context.signal});
    if (existing !== null) {
        return existing;
    }
    context.signal?.throwIfAborted();
    const queryFields = searchQueryFields(query, options);
    const build = reserveIndexBuild(document);
    if (build.input.pagesScanned > 0) {
        context.onIndexProgress?.(build.input.pagesScanned);
    }
    // Only the first window of a literal query is shown before the index
    // exists: rescanning a growing document for a regex that matches empty
    // at every position repeats work the index does once.
    const stopProvisionalMatches =
        context.onProvisionalMatches && !options.useRegex && (options.resultOffset ?? 0) === 0
            ? followProvisionalMatches(build, document, queryFields, context.onProvisionalMatches)
            : null;
    try {
        await awaitIndexBuild(build, context.onIndexProgress, context.signal);
    } finally {
        await stopProvisionalMatches?.();
    }
    const rebuilt = await searchExistingIndex(document, query, options, context.signal === undefined ? {} : {signal: context.signal});
    if (rebuilt === null) {
        throw new Error('The search index was not available after rebuilding.');
    }
    return rebuilt;
}

/** Reports the index coverage, building the index first when needed. */
export async function ensureSearchIndex(
    document: ISearchIndexedDocument,
    context: {
        signal?: AbortSignal;
        onIndexProgress?: (pagesScanned: number) => void;
    } = {},
): Promise<ISearchIndexCoverage> {
    const coverage = unwrapIndexAnswer(
        await runPdfSearchWorkerCommand(
            {
                op: 'stat',
                indexPath: document.indexPath,
                documentRevision: indexRevision(document),
            },
            context.signal,
        ),
    );
    const parsed = v.safeParse(SEARCH_INDEX_COVERAGE_SCHEMA, coverage, {abortEarly: true});
    if (parsed.success) {
        return parsed.output;
    }
    return buildSearchIndex(document, {
        ...(context.signal === undefined ? {} : {signal: context.signal}),
        ...(context.onIndexProgress === undefined ? {} : {onProgress: context.onIndexProgress}),
    });
}
