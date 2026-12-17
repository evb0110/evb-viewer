import { mkdir, open, stat, writeFile, type FileHandle } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { runDesktopEngine } from '@electron/engine';
import { requirePageNumber } from '@contracts/pageNumbers';
import { isErrnoException } from '@contracts/runtimeGuards';
import type { Coverage, SearchReport, WireSearchQuery } from '@contracts/engine.generated';
import {
    type TSearchResultOffset,
    type IPdfSearchResult,
    type IResolvedSearchMatchOptions,
    SEARCH_EXCERPT_CONTEXT_CHARS,
    SEARCH_RESULT_LIMIT,
} from '@contracts/search';
import {
    encodePdfSearchPageRecord,
    SEARCH_INDEX_TEXT_BUDGET,
    encodePdfSearchPagesPayload,
    type ISearchIndexCoverage,
    type ISearchIndexResponse,
} from '@contracts/searchIndexWire';
import { registerMainOperation, runWithMainOperationCancellationSignal } from '@electron/operation-lifecycle/mainOperationLifecycle';
import type { IPageText } from '@electron/features/search/pageText';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { getWorkingCopyDerivedPath, isWorkingCopyDocumentPath } from '@electron/file-access/documentStore';

/**
 * A document whose text is indexed for search. The index file is a derived
 * cache keyed by the document revision: the engine reports a missing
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
    return `text-10:${searchIndexIdentityKey(document)}`;
}

export function getSearchIndexPath(documentPath: string) {
    return isWorkingCopyDocumentPath(documentPath)
        ? getWorkingCopyDerivedPath(documentPath, 'search-index')
        : `${documentPath}.evb-search-index`;
}

function coverage({ incompleteText, ...rest }: Coverage): ISearchIndexCoverage {
    return incompleteText ? { ...rest, incompleteText: true } : rest;
}

function matches(report: SearchReport): ISearchIndexResponse {
    if (report.op !== 'matches') {
        throw new Error('Missing search results');
    }
    return {
        ...report.value,
        coverage: coverage(report.value.coverage),
        results: report.value.results.map((hit) => ({ ...hit, pageNumber: requirePageNumber(hit.pageNumber) })),
    };
}

async function writeRecordToHandle(handle: FileHandle, bytes: Uint8Array, position: number): Promise<void> {
    let offset = 0;
    while (offset < bytes.byteLength) {
        const { bytesWritten } = await handle.write(bytes, offset, bytes.byteLength - offset, position + offset);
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
    input: { spoolPath?: string; committedBytes: number; pagesScanned: number; closed: boolean };
    readers: Set<Promise<void>>;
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
        const record = encodePdfSearchPageRecord(page);
        await writeRecordToHandle(handle, record, input.committedBytes);
        input.committedBytes += record.byteLength;
        onPage(page);
    }
}

async function runIndexBuild(document: ISearchIndexedDocument, build: Omit<IIndexBuild, 'promise' | 'cancel'>, signal: AbortSignal) {
    const { input, followers, readers } = build;
    await mkdir(dirname(document.indexPath), { recursive: true });
    const pageCount = await document.readPageCount?.(signal);
    const progress = (page: number) => {
        input.pagesScanned = Math.max(input.pagesScanned, page);
        for (const follower of followers) {
            follower.onProgress?.(input.pagesScanned);
        }
    };
    return usingManagedScratchScope('engine-', getAppTempDir(), async (dir) => {
        const spoolPath = join(dir, 'pages');
        input.spoolPath = spoolPath;
        try {
            const handle = await open(spoolPath, 'wx', 0o600);
            try {
                await collectIndexInputToSpool(
                    document.readPages(signal, pageCount, progress),
                    handle,
                    input,
                    (page) => progress(page.pageNumber),
                    signal,
                );
            } finally {
                await handle.close();
            }
            const { report } = await runDesktopEngine(
                { kind: 'search', options: { op: 'index', revision: indexRevision(document), pageCount: pageCount || null } },
                [spoolPath],
                { signal, outputPath: document.indexPath },
            );
            if (report.op !== 'coverage') {
                throw new Error('Missing search index coverage');
            }
            return coverage(report.value);
        } finally {
            input.closed = true;
            await Promise.allSettled(readers);
        }
    });
}

function startIndexBuild(document: ISearchIndexedDocument, key: string) {
    const operation = registerMainOperation({ kind: 'abortable-work', workingCopyPath: document.workingCopyPath });
    const { signal } = operation;
    const state = {
        followers: new Set<IIndexBuildFollower>(),
        readers: new Set<Promise<void>>(),
        input: { committedBytes: 0, pagesScanned: 0, closed: false },
    };
    // A build that is stopping is no longer joined: a search that arrives
    // while it unwinds starts a fresh build instead of sharing its failure.
    const release = () => {
        if (builds.get(key) === build) {
            builds.delete(key);
        }
    };
    signal.addEventListener('abort', release, { once: true });
    const build: IIndexBuild = {
        ...state,
        promise: runIndexBuild(document, state, signal).finally(() => {
            signal.removeEventListener('abort', release);
            release();
            operation.complete();
        }),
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
    const follower = { ...(onProgress === undefined ? {} : { onProgress }) };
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

/** Stops index builds for a document whose revision moved on. */
export function cancelSearchIndexBuilds(indexPath: string) {
    for (const [key, build] of builds) {
        if (key.startsWith(`${indexPath}\0`)) {
            build.cancel();
        }
    }
}

/** Cancels and awaits every in-flight shared search index build during shutdown. */
export async function cancelAllSearchIndexBuilds(): Promise<void> {
    const active = [...builds.values()];
    for (const build of active) {
        build.cancel();
    }
    await Promise.allSettled(active.map((build) => build.promise));
}

const log = createLogger('search-index');

/** The first window of a query over the pages extracted so far, in document order. */
export interface IProvisionalSearchMatches {
    results: IPdfSearchResult[];
    /** A match past the window exists, as in the indexed answer. */
    truncated: boolean;
}

function searchQueryFields(query: string, options: ISearchQueryOptions): WireSearchQuery {
    return {
        query,
        limit: options.limit ?? SEARCH_RESULT_LIMIT,
        contextChars: SEARCH_EXCERPT_CONTEXT_CHARS,
        resultOffset: options.resultOffset ?? 0,
        matchCase: options.matchCase,
        wholeWord: options.wholeWord,
        useRegex: options.useRegex,
        pages: options.pages?.length ? [...options.pages] : null,
    };
}

async function searchRange(path: string, revision: string, offset: number, length: number, query: WireSearchQuery, signal?: AbortSignal) {
    const { report } = await runDesktopEngine({ kind: 'search', options: { op: 'pages', revision, offset, length, query } }, [path], {
        signal,
    });
    return matches(report);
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
    queryFields: WireSearchQuery,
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
        const response = await searchRange(
            spoolPath,
            indexRevision(document),
            offset,
            length,
            {
                ...queryFields,
                limit: probingOverflow ? 1 : remainingLimit,
                resultOffset: 0,
            },
            controller.signal,
        );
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
    const schedule = () => {
        const { spoolPath, committedBytes, closed } = build.input;
        if (closed || finished || controller.signal.aborted || running || !spoolPath || committedBytes <= searchedOffset) {
            return;
        }
        const rangeOffset = searchedOffset;
        const rangeLength = committedBytes - rangeOffset;
        searchedOffset = committedBytes;
        running = searchDelta(spoolPath, rangeOffset, rangeLength)
            .catch((error: unknown) => {
                finished = true;
                if (!controller.signal.aborted) {
                    log.debug('Provisional search matches stopped', { error: getErrorMessage(error) });
                }
            })
            .finally(() => {
                if (running) {
                    build.readers.delete(running);
                }
                running = null;
                schedule();
            });
        build.readers.add(running);
    };
    const follower = { onProgress: schedule };
    build.followers.add(follower);
    schedule();
    return async () => {
        controller.abort();
        build.followers.delete(follower);
        while (running !== null) {
            await running;
        }
    };
}

function awaitWithSignal<T>(promise: Promise<T>, signal: AbortSignal | undefined) {
    if (!signal) {
        return promise;
    }
    signal.throwIfAborted();
    return new Promise<T>((resolve, reject) => {
        const abort = () => reject(signal.reason);
        signal.addEventListener('abort', abort, { once: true });
        promise.then(resolve, reject).finally(() => signal.removeEventListener('abort', abort));
    });
}

async function lookup(document: ISearchIndexedDocument, query: WireSearchQuery | null, signal?: AbortSignal) {
    signal?.throwIfAborted();
    try {
        await stat(document.indexPath);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return null;
        }
        throw error;
    }
    const { report } = await runDesktopEngine(
        { kind: 'search', options: { op: 'lookup', revision: indexRevision(document), query } },
        [document.indexPath],
        { signal },
    );
    return report.op === 'stale' ? null : report;
}

/** Query only the derived cache. A stale or missing index is a miss. */
export async function searchExistingIndex(
    document: ISearchIndexedDocument,
    query: string,
    options: ISearchQueryOptions,
    context: { signal?: AbortSignal } = {},
): Promise<ISearchIndexResponse | null> {
    const report = await lookup(document, searchQueryFields(query, options), context.signal);
    return report && matches(report);
}

/** Search a bounded selection without building the document index. */
export async function searchPdfPages(
    document: ISearchIndexedDocument,
    pages: readonly IPageText[],
    query: string,
    options: ISearchQueryOptions,
    context: { signal?: AbortSignal } = {},
): Promise<ISearchIndexResponse> {
    const queryFields = searchQueryFields(query, options);
    return usingManagedScratchScope('engine-', getAppTempDir(), async (dir) => {
        const path = join(dir, 'pages');
        const bytes = encodePdfSearchPagesPayload(pages);
        await writeFile(path, bytes, { signal: context.signal });
        return searchRange(path, indexRevision(document), 0, bytes.byteLength, queryFields, context.signal);
    });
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
    const existing = await searchExistingIndex(document, query, options, context.signal === undefined ? {} : { signal: context.signal });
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
    const rebuilt = await searchExistingIndex(document, query, options, context.signal === undefined ? {} : { signal: context.signal });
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
    const report = await lookup(document, null, context.signal);
    if (report?.op === 'coverage') {
        return coverage(report.value);
    }
    return buildSearchIndex(document, {
        ...(context.signal === undefined ? {} : { signal: context.signal }),
        ...(context.onIndexProgress === undefined ? {} : { onProgress: context.onIndexProgress }),
    });
}
