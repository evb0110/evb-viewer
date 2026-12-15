import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import { readFileSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { EventEmitter } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDF_PAGE_SIZE_SIDECAR_FORMAT, PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION } from '@evb/scan-cleanup/core/pdfPageSizes';
import { toSearchIpcError } from '@electron/features/search/main/searchErrors';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type * as TWorkerTaskModule from '@electron/utils/workerTask';
import type { IPdfSearchPagesSpoolRange, TPdfSearchWorkerCommand } from '@electron/features/search/pdfSearchWorkerOps';
import { createPdfTextBatchWriter } from '@electron/features/search/pdfTextWorkerProtocol';
import type { IDesktopEngineLane } from '@electron/utils/desktopEngineHostClient';
import {
    DesktopEngineHostDisplacedError,
    DesktopEngineHostExitError,
    DesktopEngineHostProtocolError,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireRequestId } from '@contracts/shared';

function readSpoolRangeBytes(spool: IPdfSearchPagesSpoolRange): Uint8Array {
    const file = readFileSync(spool.path);
    return new Uint8Array(file.buffer, file.byteOffset + spool.offset, spool.length);
}

type TDecodedPageRecord =
    | {
          pageNumber: number;
          text: string;
      }
    | {
          pageNumber: number;
          overBudget: true;
      };

function decodeBinaryPageRecords(buffer: Uint8Array): TDecodedPageRecord[] {
    const view = new DataView(buffer.buffer, buffer.byteOffset, buffer.byteLength);
    const decoder = new TextDecoder();
    const pages: TDecodedPageRecord[] = [];
    let offset = 0;
    while (offset < buffer.byteLength) {
        const pageNumber = view.getUint32(offset, true);
        const flags = view.getUint32(offset + 4, true);
        const byteLen = view.getUint32(offset + 8, true);
        offset += 12;
        if ((flags & 1) !== 0) {
            pages.push({
                pageNumber,
                overBudget: true,
            });
        } else {
            pages.push({
                pageNumber,
                text: decoder.decode(buffer.subarray(offset, offset + byteLen)),
            });
        }
        offset += byteLen;
    }
    return pages;
}

const fake = vi.hoisted(() => ({
    broker: null as TJobBrokerModule.JobBroker | null,
    workerStopped: null as Promise<void> | null,
    workerActive: 0,
    workerStarted: null as (() => void) | null,
    workerFailure: null as ((callIndex: number) => Error | null) | null,
    workerBatchLimit: null as ((callIndex: number) => number | null) | null,
    workerFailureWaitsForAbort: false,
    workerCalls: [] as Array<{
        firstPage?: number;
        lastPage?: number;
        pageNumbers?: number[];
        purpose?: string;
        resourceLimits?: {
            maxOldGenerationSizeMb?: number | undefined;
            maxYoungGenerationSizeMb?: number | undefined;
        };
    }>,
    onWorkerAfterPage: null as ((pageNumber: number, callIndex: number, signal?: AbortSignal) => Promise<void> | void) | null,
    onWorkerAfterPages: null as (() => Promise<void> | void) | null,
    pageTexts: new Map<number, string>(),
    evbOcrText: null as string | null,
    evbOcrPages: null as Map<number, string> | null,
    pageOpsBinaryPath: null as string | null,
    visibilityCalls: [] as Array<{
        sessionId: string | null;
        closeSession: string | null;
        pageCount: number;
    }>,
    visibilityStarted: null as (() => void) | null,
    visibilityRelease: null as Promise<void> | null,
    extractedPages: [] as number[],
    pdfjsRelease: null as Promise<void> | null,
    indexCommand: null as Extract<TPdfSearchWorkerCommand, { op: 'index' }> | null,
    indexPages: [] as TDecodedPageRecord[],
    indexCoverage: null as Record<string, unknown> | null,
    indexFailure: null as Error | null,
    indexRuns: 0,
    indexStartCapacity: null as {
        brokerActive: number;
        workers: number;
    } | null,
    staleSearches: 0,
    searchResponse: null as Record<string, unknown> | null,
    indexRelease: null as Promise<unknown> | null,
    provisionalSearches: 0,
    provisionalRanges: [] as Array<{ offset: number; length: number }>,
}));

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: { run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: () => Promise<T>) => fake.broker!.run(request, work) },
    };
});
beforeEach(async () => {
    const { JobBroker } = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
    fake.broker = new JobBroker({
        cpuTokens: 1,
        nativeProcesses: 2,
        estimatedResidentBytes: 512 * 1024 * 1024,
        ioWeight: 1,
    });
    fake.workerStopped = null;
    fake.workerActive = 0;
});
vi.mock('@electron/features/search/pdfSearchWorkerClient', () => ({
    evictPdfSearchWorkerIndexCache: () => undefined,
    shutdownPdfSearchWorkers: () => undefined,
    async runPdfSearchWorkerCommand(command: TPdfSearchWorkerCommand) {
        if (command.op === 'stat') {
            return fake.indexCoverage;
        }
        if (command.op === 'searchPages') {
            fake.provisionalSearches += 1;
            fake.provisionalRanges.push({ offset: command.pagesSpool.offset, length: command.pagesSpool.length });
            const query = command.query.toLowerCase();
            const pages = decodeBinaryPageRecords(readSpoolRangeBytes(command.pagesSpool));
            const found = pages
                .flatMap((page) => {
                    if ('overBudget' in page) {
                        return [];
                    }
                    const matches = [];
                    for (
                        let start = page.text.toLowerCase().indexOf(query);
                        start >= 0;
                        start = page.text.toLowerCase().indexOf(query, start + query.length)
                    ) {
                        matches.push({
                            pageNumber: page.pageNumber,
                            pageMatchIndex: matches.length,
                            startOffset: start,
                            endOffset: start + query.length,
                            excerpt: {
                                prefix: false,
                                suffix: false,
                                before: page.text.slice(0, start),
                                match: page.text.slice(start, start + query.length),
                                after: page.text.slice(start + query.length),
                            },
                        });
                    }
                    return matches;
                })
                .map((match, matchIndex) => ({
                    ...match,
                    matchIndex,
                }));
            const limit = command.limit ?? 500;
            return {
                results: found.slice(0, limit),
                truncated: found.length > limit,
                coverage: {
                    pageCount: 3,
                    pagesScanned: 0,
                    pagesWritten: 0,
                    truncated: false,
                    missingTextPageSample: [],
                },
            };
        }
        if (command.op === 'search') {
            if (fake.staleSearches > 0) {
                fake.staleSearches -= 1;
                return { stale: true };
            }
            if (fake.searchResponse) {
                return fake.searchResponse;
            }
            return {
                results: [],
                truncated: false,
                coverage: fake.indexCoverage,
            };
        }
        if (command.op === 'evict') {
            return { evicted: true };
        }
        if (fake.indexFailure) {
            throw fake.indexFailure;
        }
        fake.indexRuns += 1;
        fake.indexStartCapacity = {
            brokerActive: fake.broker!.getSnapshot().active,
            workers: fake.workerActive,
        };
        fake.indexCommand = command;
        const indexedBytes = readSpoolRangeBytes(command.pagesSpool);
        await fake.indexRelease;
        fake.indexPages = decodeBinaryPageRecords(indexedBytes);
        return (
            fake.indexCoverage ?? {
                pageCount: 3,
                pagesScanned: 1,
                pagesWritten: 1,
                truncated: true,
                missingTextPageSample: [],
            }
        );
    },
}));
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    async runDesktopPageOpsWasm(_command: string, request: TDesktopPageOpsRequest) {
        if (request.kind === 'closeOcrTextVisibilitySession') {
            fake.visibilityCalls.push({ sessionId: null, closeSession: String(request.sessionId), pageCount: 0 });
            return { closed: true };
        }
        if (request.kind === 'ocrTextVisibility') {
            fake.visibilityCalls.push({
                sessionId: request.sessionId === undefined ? null : String(request.sessionId),
                closeSession: null,
                pageCount: request.pages.length,
            });
            fake.visibilityStarted?.();
            await fake.visibilityRelease;
            return {
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 5,
                pages: request.pages.map((pageNumber) => {
                    const pageEvbText = fake.evbOcrPages !== null ? fake.evbOcrPages.get(pageNumber) : fake.evbOcrText;
                    if (pageEvbText === undefined || pageEvbText === null) {
                        return {
                            pageNumber,
                            evbOcrLayer: false,
                            paintedText: true,
                            hiddenText: false,
                            uncertain: null,
                            unsupported: null,
                            evbOcrLines: null,
                            imageCoverage: 0,
                            bitonalImageCoverage: 0,
                            rotation: 0,
                        };
                    }
                    return {
                        pageNumber,
                        evbOcrLayer: true,
                        paintedText: false,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: [
                            {
                                block: 0,
                                text: pageEvbText,
                                left: 0,
                                right: 100,
                                baseline: 100,
                                size: 10,
                            },
                        ],
                        imageCoverage: 0,
                        bitonalImageCoverage: 0,
                        rotation: 0,
                    };
                }),
            };
        }
        if (request.kind === 'pageSizes') {
            const header = JSON.stringify({
                kind: 'header',
                format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
                schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
                pageCount: fake.pageTexts.size,
            });
            await writeFile(request.outputPath, `${header}\n`, 'utf8');
            return { written: true };
        }
        throw new Error(`Unexpected PageOps request in search test: ${request.kind}`);
    },
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: async (command: TQpdfCommand) => {
        if (command.command === 'page-count') {
            return {
                stdout: `${fake.pageTexts.size}\n`,
                stderr: '',
                exitCode: 0,
            };
        }
        throw new Error(`Unexpected qpdf command in search test: ${command.command}`);
    },
}));
vi.mock('@electron/file-access/documentStore', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    assertWorkingCopyRevisionCurrent: async () => undefined,
}));
// Without evb-pdf-page-ops, text extraction keeps Poppler's layout reading of every page.
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () =>
        fake.pageOpsBinaryPath ?? (fake.evbOcrText === null && fake.evbOcrPages === null ? null : '/fake/evb-pdf-page-ops'),
}));
interface ITestPdfTextLane extends IDesktopEngineLane {
    readonly startDescriptor: IDesktopEngineLaneStartDescriptor;
}

vi.mock('@electron/utils/workerTask', async (importOriginal) => ({
    ...(await importOriginal<typeof TWorkerTaskModule>()),
    async runResultWorkerTask(options: {
        endpoint?: ITestPdfTextLane;
        onProgressMessage?: (message: unknown) => boolean;
        signal?: AbortSignal;
    }) {
        const start = options.endpoint?.startDescriptor;
        const wd = (start?.workerData ?? {}) as {
            firstPage?: number;
            lastPage?: number;
            pageNumbers?: number[];
            purpose?: string;
            outputPath: string;
            maxResultBytes: number;
        };
        const callIndex = fake.workerCalls.length;
        fake.workerCalls.push({
            ...(wd.firstPage === undefined ? {} : { firstPage: wd.firstPage }),
            ...(wd.lastPage === undefined ? {} : { lastPage: wd.lastPage }),
            ...(wd.pageNumbers === undefined ? {} : { pageNumbers: [...wd.pageNumbers] }),
            ...(wd.purpose === undefined ? {} : { purpose: wd.purpose }),
            ...(start?.resourceLimits === undefined ? {} : { resourceLimits: start.resourceLimits }),
        });
        fake.workerActive++;
        fake.workerStarted?.();
        try {
            const failure = fake.workerFailure?.(callIndex) ?? null;
            if (failure !== null) {
                if (fake.workerFailureWaitsForAbort) {
                    await new Promise<void>((resolve) => {
                        if (options.signal?.aborted) {
                            resolve();
                        } else {
                            options.signal?.addEventListener('abort', () => resolve(), { once: true });
                        }
                    });
                }
                throw failure;
            }
            const firstPage = wd.firstPage ?? 1;
            const lastPage = wd.lastPage ?? firstPage;
            const pages =
                wd.pageNumbers && wd.pageNumbers.length > 0
                    ? wd.pageNumbers
                    : Array.from({ length: lastPage - firstPage + 1 }, (_, index) => firstPage + index);
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            try {
                const batchLimit = fake.workerBatchLimit?.(callIndex) ?? null;
                const emittedPages = batchLimit !== null && batchLimit < pages.length ? pages.slice(0, batchLimit) : pages;
                const nextPage = batchLimit !== null && batchLimit < pages.length ? pages[batchLimit] : undefined;
                for (const pageNumber of emittedPages) {
                    fake.extractedPages.push(pageNumber);
                    writer.writeRecord({
                        pageNumber,
                        text: fake.pageTexts.get(pageNumber) ?? `worker page ${pageNumber}`,
                    });
                    options.onProgressMessage?.({
                        type: 'progress',
                        pageNumber,
                        bytesWritten: writer.getBytesWritten(),
                    });
                    await fake.onWorkerAfterPage?.(pageNumber, callIndex, options.signal);
                    if (fake.pdfjsRelease) {
                        await Promise.race([
                            fake.pdfjsRelease,
                            new Promise<void>((resolve) => {
                                if (options.signal?.aborted) {
                                    resolve();
                                } else {
                                    options.signal?.addEventListener('abort', () => resolve(), { once: true });
                                }
                            }),
                        ]);
                    }
                    if (options.signal?.aborted) {
                        break;
                    }
                }
                await fake.onWorkerAfterPages?.();
                const witness = writer.closeAndWitness();
                return {
                    resultPath: witness.resultPath,
                    resultBytes: witness.resultBytes,
                    resultIdentity: witness.resultIdentity,
                    recordCount: witness.recordCount,
                    batchLimitReached: nextPage !== undefined,
                    ...(nextPage === undefined ? {} : { nextPage }),
                };
            } catch (error) {
                writer.abortAndCleanup();
                throw error;
            }
        } finally {
            await fake.workerStopped;
            fake.workerActive--;
            await options.endpoint?.terminate();
        }
    },
}));

const { setPdfTextLaneFactoryForTests, streamPdfPageTexts } = await import('@electron/features/search/pdfPageTexts');
const { buildSearchIndex } = await import('@electron/features/search/searchIndex');
const { runWithMainOperationCancellationSignal } = await import('@electron/operation-lifecycle/mainOperationLifecycle');
const { readDocumentTextSnapshot } = await import('@electron/features/ocr/main/documentText');

beforeEach(() => {
    setPdfTextLaneFactoryForTests((start) => {
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;
        return Object.assign(emitter, {
            id: 1,
            family: 'page-ops' as const,
            kind: 'pdf-text' as const,
            startDescriptor: start,
            ready: Promise.resolve({}),
            failure: undefined,
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage() {},
            cancel() {},
            terminate() {
                if (!exited) {
                    exited = true;
                    exitDeferred.resolve(0);
                    emitter.emit('exit', 0);
                }
                return exitDeferred.promise;
            },
        }) as ITestPdfTextLane;
    });
});

afterEach(() => {
    fake.workerStarted = null;
    fake.workerFailure = null;
    fake.workerBatchLimit = null;
    fake.workerFailureWaitsForAbort = false;
    fake.workerCalls = [];
    fake.onWorkerAfterPage = null;
    fake.onWorkerAfterPages = null;
    fake.pageTexts = new Map();
    fake.evbOcrText = null;
    fake.evbOcrPages = null;
    fake.pageOpsBinaryPath = null;
    fake.visibilityCalls = [];
    fake.visibilityStarted = null;
    fake.visibilityRelease = null;
    fake.extractedPages = [];
    fake.pdfjsRelease = null;
    fake.indexCommand = null;
    fake.indexPages = [];
    fake.indexCoverage = null;
    fake.indexFailure = null;
    fake.indexRuns = 0;
    fake.indexStartCapacity = null;
    fake.staleSearches = 0;
    fake.searchResponse = null;
    fake.indexRelease = null;
    fake.provisionalSearches = 0;
    fake.provisionalRanges = [];
    setPdfTextLaneFactoryForTests(null);
});

describe('native search error mapping', () => {
    it.each([
        ['invalid-request', 'SEARCH_INVALID_PAYLOAD', false],
        ['too-large', 'SEARCH_WORKER_LIMIT', false],
        ['corrupt-xref', 'SEARCH_WORKER_ERROR', false],
        ['unsupported-filter', 'SEARCH_WORKER_ERROR', false],
        ['io', 'SEARCH_WORKER_ERROR', true],
        ['native-failure', 'SEARCH_WORKER_ERROR', true],
    ] as const)('maps %s exclusively by code', (nativeCode, searchCode, retryable) => {
        const error = Object.assign(new Error('translated detail'), { code: nativeCode });
        expect(toSearchIpcError(error).errorEnvelope).toMatchObject({
            code: searchCode,
            retryable,
        });
        if (nativeCode === 'native-failure') {
            const exited = new DesktopEngineHostExitError({ family: 'search', generation: 1, pid: 1234, exitCode: 137, lanes: 1 });
            const mappedExit = toSearchIpcError(exited);
            expect(mappedExit.errorEnvelope).toMatchObject({
                code: 'SEARCH_WORKER_ERROR',
                retryable: true,
                details: expect.objectContaining({ details: 'DESKTOP_ENGINE_HOST_EXITED' }),
            });
            expect(mappedExit.cause).toBe(exited);

            const displaced = new DesktopEngineHostDisplacedError('search', 1, 'sibling wedged');
            const mappedDisplaced = toSearchIpcError(displaced);
            expect(mappedDisplaced.errorEnvelope).toMatchObject({
                code: 'SEARCH_WORKER_ERROR',
                retryable: true,
                details: expect.objectContaining({ details: 'DESKTOP_ENGINE_HOST_DISPLACED' }),
            });
            expect(mappedDisplaced.cause).toBe(displaced);

            const protocol = new DesktopEngineHostProtocolError('search', 'forged path');
            const mappedProtocol = toSearchIpcError(protocol);
            expect(mappedProtocol.errorEnvelope).toMatchObject({
                code: 'SEARCH_WORKER_PROTOCOL',
                retryable: false,
                details: expect.objectContaining({ details: 'DESKTOP_ENGINE_HOST_PROTOCOL' }),
            });
            expect(mappedProtocol.cause).toBe(protocol);
        }
    });
});

describe('search index text budget', () => {
    it('S5: preserves decoded EVB OCR text and layout via shared admission while reading undecoded pages in PDF.js and enforces maxPageBytes on decoded lines', async () => {
        fake.pageTexts.set(1, 'worker fallback should not run for page 1');
        fake.pageTexts.set(2, 'worker page 2');
        fake.evbOcrPages = new Map([[1, 'EVB decoded paragraph']]);

        const collected = [];
        for await (const page of streamPdfPageTexts(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'))) {
            collected.push(page);
        }

        // Only undecoded page 2 was sent to PDF.js; page 1 kept its EVB OCR text and layout.
        expect(fake.extractedPages).toEqual([2]);
        expect(collected).toEqual([
            {
                pageNumber: 1,
                text: 'EVB decoded paragraph',
                layout: {
                    regions: [
                        {
                            columns: [['EVB decoded paragraph']],
                            direction: 'ltr',
                        },
                    ],
                },
            },
            {
                pageNumber: 2,
                text: 'worker page 2',
            },
        ]);

        // Decoded pure-EVB OCR page exceeding maxPageBytes reports overBudget via shared owner and stops extraction.
        fake.extractedPages = [];
        const capped = [];
        for await (const page of streamPdfPageTexts(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'), {
            maxPageBytes: 4,
        })) {
            capped.push(page);
        }
        expect(capped).toEqual([{ pageNumber: 1, text: '', overBudget: true }]);
        expect(fake.extractedPages).toEqual([]);
    });

    it('treats worker OOM as an extraction failure that invalidates partial index and catalog output instead of returning empty text', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-oom-'));
        for (let pageNumber = 1; pageNumber <= 40; pageNumber += 1) {
            fake.pageTexts.set(pageNumber, `page ${pageNumber}`);
        }
        // Simulate memory-triggered continuation after 32 pages followed by OOM on the continuation lane.
        fake.workerBatchLimit = (callIndex) => (callIndex % 2 === 0 ? 32 : null);
        fake.workerFailure = (callIndex) =>
            callIndex % 2 === 1
                ? Object.assign(new Error('Worker terminated due to reaching memory limit: JS heap out of memory'), {
                      code: 'ERR_WORKER_OUT_OF_MEMORY',
                  })
                : null;
        try {
            await expect(
                buildSearchIndex({
                    indexPath: join(directory, 'oom.evb-search-index'),
                    documentRevision: 'rev-oom',
                    readPageCount: () => Promise.resolve(40),
                    readPages: (signal, pageCount, onProgress) =>
                        streamPdfPageTexts(
                            join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
                            { signal, ...(pageCount === undefined ? {} : { lastPage: pageCount }) },
                            onProgress,
                        ),
                }),
            ).rejects.toThrow(/JS heap out of memory/u);
            expect(fake.indexRuns).toBe(0);

            await expect(
                readDocumentTextSnapshot(
                    '/working-copy/oom.pdf',
                    join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
                    requireDocumentRevisionToken('rev-oom'),
                    40,
                ),
            ).rejects.toThrow(/JS heap out of memory/u);
        } finally {
            await rm(directory, { recursive: true, force: true });
        }
    });

    it('validates the source witness while streaming pages and rejects mid-worker change with zero post-replacement pages', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-search-witness-'));
        const tempPdf = join(dir, 'mutable.pdf');
        await writeFile(tempPdf, '%PDF-1.4\n%%EOF\n');
        fake.pageTexts.set(1, 'rev-1 page 1');
        fake.pageTexts.set(2, 'rev-1 page 2');
        fake.onWorkerAfterPage = async (pageNumber) => {
            if (pageNumber === 1) {
                await writeFile(tempPdf, '%PDF-1.4\n%mutated-mid-worker\n%%EOF\n');
                fake.pageTexts.set(2, 'rev-2 page 2');
            }
        };
        try {
            const received: Array<{ pageNumber: number; text: string }> = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(tempPdf, { firstPage: 1, lastPage: 2 })) {
                        received.push({ pageNumber: page.pageNumber, text: page.text });
                    }
                })(),
            ).rejects.toThrow('PDF source changed during text extraction');
            // Any yielded pages form a valid ascending pre-replacement prefix; zero post-replacement pages are yielded.
            for (let index = 0; index < received.length; index += 1) {
                const entry = received[index]!;
                expect(entry.pageNumber).toBe(index + 1);
                expect(entry.pageNumber).toBeLessThanOrEqual(1);
                expect(entry.text).toBe('rev-1 page 1');
            }
            expect(received.some((entry) => entry.pageNumber >= 2 || entry.text.includes('rev-2'))).toBe(false);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it.each([
        ['a negative page count', { pageCount: -1 }],
        ['a negative written page count', { pagesWritten: -1 }],
        ['more pages written than scanned', { pagesWritten: 3 }],
        ['more pages scanned than the document has', { pagesScanned: 3 }],
        [
            'a page without text beyond the pages scanned',
            {
                pagesScanned: 1,
                missingTextPageSample: [2],
            },
        ],
        ['page 0 among the pages without text', { missingTextPageSample: [0] }],
    ])('refuses a coverage report with %s', async (_label, malformed) => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-coverage-'));
        fake.indexCoverage = {
            pageCount: 2,
            pagesScanned: 2,
            pagesWritten: 1,
            truncated: false,
            missingTextPageSample: [2],
            ...malformed,
        };
        try {
            await expect(
                buildSearchIndex({
                    indexPath: join(directory, 'index'),
                    documentRevision: 'revision',
                    async *readPages() {
                        yield {
                            pageNumber: 1,
                            text: 'page',
                        };
                    },
                }),
            ).rejects.toThrow('evb-pdf-search index returned an invalid coverage report');
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });
});

// The native boundary supplies a valid capped index; the real service and job
// registry must deliver that fact through results and terminal renderer events.
describe('search service coverage', () => {
    it.each([false, true])('retains capped coverage (warmup: %s)', async (warmup) => {
        fake.indexCoverage = {
            pageCount: 3,
            pagesScanned: 2,
            pagesWritten: 1,
            truncated: true,
            missingTextPageSample: [],
        };
        const sender = Object.assign(new EventEmitter(), {
            id: 71,
            send: vi.fn(),
            isDestroyed: () => false,
        });
        const { createSearchService } = await import('@electron/features/search/main/searchService');
        const service = createSearchService();
        try {
            service.subscribeProgress({ sender: sender as never });
            const response = await service.run(
                { sender: sender as never },
                {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                    requestIdPrefix: 'coverage',
                    query: 'last-page-only',
                    warmup,
                    pageCount: 3,
                    resolveDocument: async () => ({
                        indexPath: '/unused/index',
                        documentRevision: 'revision',
                        async *readPages() {},
                    }),
                },
            );
            expect(response).toEqual({
                results: [],
                truncated: false,
                coverage: fake.indexCoverage,
            });
            const events = vi.mocked(sender.send).mock.calls.map((call) => call[1]);
            expect(events).toContainEqual(
                expect.objectContaining({
                    processed: 2,
                    total: 3,
                    status: 'success',
                    coverage: fake.indexCoverage,
                }),
            );
        } finally {
            await service.shutdown();
        }
    });

    // A reloaded page starts with no search state, so its old requests have no reader.
    it.each(['did-start-navigation', 'render-process-gone', 'destroyed'])(
        'stops the searches of a page that goes away (%s)',
        async (end) => {
            const sender = Object.assign(new EventEmitter(), {
                id: 73,
                send: vi.fn(),
                isDestroyed: () => false,
            });
            const started = Promise.withResolvers<AbortSignal>();
            const { createSearchService } = await import('@electron/features/search/main/searchService');
            const service = createSearchService();
            try {
                const search = service.run(
                    { sender: sender as never },
                    {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: false,
                        requestId: requireRequestId('reloaded-page'),
                        requestIdPrefix: 'search',
                        query: 'needle',
                        resolveDocument: (signal) =>
                            new Promise((_resolve, reject) => {
                                started.resolve(signal);
                                signal.addEventListener('abort', () => reject(new Error('Search canceled')), { once: true });
                            }),
                    },
                );
                const signal = await started.promise;

                sender.emit(end, {}, 'app://renderer/', false, true);

                expect(signal.aborted).toBe(true);
                await expect(search).resolves.toMatchObject({ canceled: true });
            } finally {
                await service.shutdown();
            }
        },
    );
});

describe('PDF.js admission and producer cancellation (native-seam test)', () => {
    const request = (signal?: AbortSignal) => ({
        ownerId: 'occupied-capacity',
        kind: 'test-blocker',
        priority: 'background' as const,
        memoryAdmissionTimeoutMs: null,
        resources: {
            cpuTokens: 1,
            nativeProcesses: 0,
            estimatedResidentBytes: 256 * 1024 * 1024,
            ioWeight: 1,
        },
        ...(signal ? { signal } : {}),
    });
    const path = () => join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');

    it('never constructs a queued worker after the producer signal is canceled', async () => {
        fake.pageTexts.set(1, 'Page text');
        const broker = fake.broker!;
        const blocker = await broker.acquire(request());
        const controller = new AbortController();
        const pages = streamPdfPageTexts(path(), { signal: controller.signal });
        const pending = pages.next();
        const observed = pending.catch((error: unknown) => error);
        await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
        expect(fake.workerActive).toBe(0);
        const reason = new Error('queued document closed');
        controller.abort(reason);
        expect(await observed).toBe(reason);
        await pages.return(undefined);
        blocker.release();
        expect(fake.extractedPages).toEqual([]);
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('awaits an active worker exit before returning its paid vector', async () => {
        fake.pageTexts.set(1, 'Page text');
        const broker = fake.broker!;
        const producer = Promise.withResolvers<undefined>();
        const terminated = Promise.withResolvers<undefined>();
        const started = Promise.withResolvers<undefined>();
        fake.pdfjsRelease = producer.promise;
        fake.workerStopped = terminated.promise;
        fake.workerStarted = () => started.resolve(undefined);
        const pages = streamPdfPageTexts(path());
        const pending = pages.next();
        await started.promise;
        const leaving = pages.return(undefined);
        const controller = new AbortController();
        const competitor = broker.acquire(request(controller.signal));
        await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
        expect(fake.workerActive).toBe(1);
        expect(broker.getSnapshot().active).toBe(1);
        terminated.resolve(undefined);
        producer.resolve(undefined);
        await pending;
        await leaving;
        const lease = await competitor;
        expect(fake.workerActive).toBe(0);
        lease.release();
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it.each([false, true])(
        'keeps the native termination outcome when a bare return cancels a pending read (marked: %s)',
        async (marked) => {
            const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
            const started = Promise.withResolvers<undefined>();
            const error = new Error('pdf text worker cancelled');
            if (marked) {
                markUnprovenNativeTermination(error, 'worker reader did not settle');
            }
            fake.pageTexts.set(1, 'native text');
            fake.workerStarted = () => started.resolve(undefined);
            fake.workerFailureWaitsForAbort = true;
            fake.workerFailure = () => error;
            const pages = streamPdfPageTexts(path());
            const pending = pages.next().catch((cause: unknown) => cause);
            await started.promise;
            const leaving = pages.return(undefined);
            try {
                if (marked) {
                    expect(await pending).toBe(error);
                } else {
                    expect(await pending).toEqual({
                        value: undefined,
                        done: true,
                    });
                }
            } finally {
                await leaving;
            }
        },
    );
});

/** Pages that are extracted only as the test opens them. */
function gatedPages(texts: readonly string[]) {
    const gates = texts.map(() => Promise.withResolvers<undefined>());
    return {
        open: (...pageNumbers: number[]) => pageNumbers.forEach((pageNumber) => gates[pageNumber - 1]!.resolve(undefined)),
        openAll: () => gates.forEach((gate) => gate.resolve(undefined)),
        async *readPages(signal: AbortSignal) {
            for (const [index, text] of texts.entries()) {
                await Promise.race([
                    gates[index]!.promise,
                    new Promise((_resolve, reject) => {
                        if (signal.aborted) {
                            reject(signal.reason);
                        }
                        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
                    }),
                ]);
                yield {
                    pageNumber: index + 1,
                    text,
                };
            }
        },
    };
}

async function withIndexDirectory(run: (indexPath: string, onCleanup: (cleanup: () => Promise<unknown>) => void) => Promise<void>) {
    const directory = await mkdtemp(join(tmpdir(), 'evb-search-build-'));
    const cleanups: Array<() => Promise<unknown>> = [];
    try {
        await run(join(directory, 'index'), (cleanup) => cleanups.push(cleanup));
    } finally {
        for (const cleanup of cleanups.reverse()) {
            await cleanup();
        }
        await rm(directory, {
            recursive: true,
            force: true,
        });
    }
}

describe('shared index builds', () => {
    it('keeps a build running for the searches that joined it after the request that started it ends', () =>
        withIndexDirectory(async (indexPath) => {
            const source = gatedPages(['first page']);
            const document = {
                indexPath,
                documentRevision: 'revision',
                readPages: source.readPages,
            };
            const request = new AbortController();
            const first = runWithMainOperationCancellationSignal(request.signal, () => buildSearchIndex(document));
            const joined = buildSearchIndex(document);
            request.abort(new Error('IPC invoke canceled'));
            source.open(1);

            await expect(joined).resolves.toMatchObject({ pagesWritten: 1 });
            await expect(first).resolves.toMatchObject({ pagesWritten: 1 });
            expect(fake.indexRuns).toBe(1);
        }));
});

describe('provisional search matches', () => {
    const indexedMatch = {
        pageNumber: 3,
        pageMatchIndex: 0,
        matchIndex: 0,
        startOffset: 0,
        endOffset: 6,
        excerpt: {
            prefix: false,
            suffix: false,
            before: '',
            match: 'Needle',
            after: 'needle',
        },
    };
    const coverage = {
        pageCount: 3,
        pagesScanned: 3,
        pagesWritten: 3,
        truncated: false,
        missingTextPageSample: [],
    };

    async function searchWhileIndexing(
        indexPath: string,
        options: {
            pages?: readonly string[];
            query?: string;
            resultOffset?: number;
            useRegex?: boolean;
            limit?: number;
            onCleanup?: (cleanup: () => Promise<unknown>) => void;
            beforeSearch?: (
                document: {
                    indexPath: string;
                    documentRevision: string;
                    readPages: (signal: AbortSignal) => AsyncGenerator<{
                        pageNumber: number;
                        text: string;
                    }>;
                },
                source: ReturnType<typeof gatedPages>,
            ) => Promise<void>;
        } = {},
    ) {
        fake.staleSearches = 1;
        fake.indexCoverage = coverage;
        fake.searchResponse = {
            results: [indexedMatch],
            truncated: false,
            coverage,
        };
        const indexer = Promise.withResolvers<undefined>();
        fake.indexRelease = indexer.promise;
        const source = gatedPages(options.pages ?? ['a needle here', 'nothing', 'Needle needle']);
        const document = {
            indexPath,
            documentRevision: 'revision',
            readPages: source.readPages,
        };
        const sender = Object.assign(new EventEmitter(), {
            id: 74,
            send: vi.fn(),
            isDestroyed: () => false,
        });
        const { createSearchService } = await import('@electron/features/search/main/searchService');
        const service = createSearchService();
        const progress = () =>
            vi
                .mocked(sender.send)
                .mock.calls.map(
                    (call) =>
                        call[1] as {
                            requestId: string;
                            processed: number;
                            status?: string;
                            results?: Array<Record<string, unknown>>;
                            truncated?: boolean;
                        },
                )
                .filter((event) => event.requestId === 'provisional');
        const provisional = () => progress().filter((event) => event.results !== undefined);
        let search: Promise<unknown> | null = null;
        let finalized = false;
        const finalize = async () => {
            if (finalized) {
                return;
            }
            finalized = true;
            source.openAll();
            indexer.resolve(undefined);
            await search?.catch(() => undefined);
            await service.shutdown();
        };
        options.onCleanup?.(finalize);
        try {
            await options.beforeSearch?.(document, source);
            service.subscribeProgress({ sender: sender as never });
            search = service.run(
                { sender: sender as never },
                {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: options.useRegex ?? false,
                    ...(options.limit === undefined ? {} : { limit: options.limit }),
                    ...(options.resultOffset === undefined ? {} : { resultOffset: options.resultOffset }),
                    requestId: requireRequestId('provisional'),
                    requestIdPrefix: 'search',
                    query: options.query ?? 'needle',
                    pageCount: 3,
                    resolveDocument: async () => document,
                },
            );
            const response = search.finally(() => service.shutdown());
            response.catch(() => undefined);
            return {
                source,
                progress,
                provisional,
                replayProgress: () => service.subscribeProgress({ sender: sender as never }),
                // The index is written once the test has seen what it shows before.
                releaseIndexer: () => indexer.resolve(undefined),
                response,
            };
        } catch (error) {
            await finalize();
            throw error;
        }
    }

    const match = (pageNumber: number, pageMatchIndex: number, matchIndex: number, startOffset: number, before: string, after: string) => ({
        pageNumber,
        pageMatchIndex,
        matchIndex,
        startOffset,
        endOffset: startOffset + 6,
        excerpt: expect.objectContaining({
            before,
            match: startOffset === 0 && pageNumber === 3 ? 'Needle' : 'needle',
            after,
        }),
    });

    it('shows the matches of extracted pages before the index exists, then the indexed answer', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const { source, provisional, releaseIndexer, response } = await searchWhileIndexing(indexPath, { onCleanup });
            source.open(1);
            await vi.waitFor(() =>
                expect(provisional().at(-1)).toMatchObject({
                    results: [match(1, 0, 0, 2, 'a ', ' here')],
                    truncated: false,
                }),
            );
            source.open(2, 3);
            await vi.waitFor(() => expect(provisional().at(-1)?.results).toHaveLength(3));
            releaseIndexer();

            await expect(response).resolves.toEqual({
                results: [indexedMatch],
                truncated: false,
                coverage,
            });
            expect(provisional().at(-1)).toMatchObject({
                results: [match(1, 0, 0, 2, 'a ', ' here'), match(3, 0, 1, 0, '', ' needle'), match(3, 1, 2, 7, 'Needle ', '')],
                resultsStartIndex: 0,
                truncated: false,
            });
            // Provisional scans read strictly disjoint, contiguous committed spool byte ranges.
            expect(fake.provisionalRanges.length).toBeGreaterThanOrEqual(2);
            expect(fake.provisionalRanges[0]!.offset).toBe(0);
            for (let i = 1; i < fake.provisionalRanges.length; i += 1) {
                expect(fake.provisionalRanges[i]!.offset).toBe(
                    fake.provisionalRanges[i - 1]!.offset + fake.provisionalRanges[i - 1]!.length,
                );
            }
        }));

    it('streams a leading-space literal query across a long blank layout run', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const blank = ' '.repeat(32 * 1024);
            const { source, provisional, releaseIndexer, response } = await searchWhileIndexing(indexPath, {
                pages: [`${blank}x needle`],
                query: ' needle',
                onCleanup,
            });
            source.open(1);
            await vi.waitFor(() =>
                expect(provisional().at(-1)).toMatchObject({
                    processed: 1,
                    status: 'running',
                    results: [
                        expect.objectContaining({
                            pageNumber: 1,
                            matchIndex: 0,
                            startOffset: blank.length + 1,
                            endOffset: blank.length + 8,
                            excerpt: expect.objectContaining({ match: ' needle' }),
                        }),
                    ],
                    truncated: false,
                }),
            );
            releaseIndexer();

            await expect(response).resolves.toMatchObject({ results: [indexedMatch] });
        }));

    it('omits unchanged provisional result arrays on subsequent progress-only page ticks while replaying the full window', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const { source, progress, provisional, replayProgress, releaseIndexer, response } = await searchWhileIndexing(indexPath, {
                pages: ['a needle here', 'nothing on page two', 'still nothing on page three'],
                onCleanup,
            });
            source.open(1);
            await vi.waitFor(() => expect(provisional()).toHaveLength(1));
            const initialProvisionalCount = provisional().length;

            source.open(2);
            await vi.waitFor(() => expect(progress().some((event) => event.processed >= 2 && event.status === 'running')).toBe(true));
            source.open(3);
            await vi.waitFor(() => expect(progress().some((event) => event.processed >= 3 && event.status === 'running')).toBe(true));

            // Subsequent progress-only ticks advance `processed` without resending the unchanged provisional results window.
            expect(provisional()).toHaveLength(initialProvisionalCount);
            const page3Progress = progress().find((event) => event.processed === 3 && event.status === 'running');
            expect(page3Progress).toBeDefined();
            expect(page3Progress?.results).toBeUndefined();

            // Replaying progress to a subscribing owner delivers the full retained provisional window intact.
            replayProgress();
            expect(provisional()).toHaveLength(initialProvisionalCount + 1);
            expect(provisional().at(-1)).toMatchObject({
                processed: 3,
                status: 'running',
                results: [expect.objectContaining({ pageNumber: 1, matchIndex: 0 })],
                truncated: false,
            });

            releaseIndexer();
            await expect(response).resolves.toMatchObject({ results: [indexedMatch] });
        }));
});
