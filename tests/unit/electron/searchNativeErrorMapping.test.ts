import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import {mkdtemp, readdir, readFile, readlink, rm, writeFile} from 'node:fs/promises';
import {EventEmitter} from 'node:events';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDF_PAGE_SIZE_SIDECAR_FORMAT, PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION} from '@evb/scan-cleanup/core/pdfPageSizes';
import {toSearchIpcError} from '@electron/features/search/main/searchErrors';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type * as TWorkerTaskModule from '@electron/utils/workerTask';
import type {TPdfSearchWorkerCommand} from '@electron/features/search/pdfSearchWorkerOps';
import {SEARCH_INDEX_TEXT_BUDGET} from '@contracts/searchIndexWire';
import {MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH} from '@contracts/documentTextCatalog';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requireRequestId} from '@contracts/shared';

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
    workerFailureWaitsForAbort: false,
    workerCalls: [] as Array<{
        firstPage?: number;
        lastPage?: number;
        pageNumbers?: number[];
        purpose?: string;
        resourceLimits?: {
            maxOldGenerationSizeMb?: number;
            maxYoungGenerationSizeMb?: number;
        };
    }>,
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
    pdfjsPages: [] as number[],
    pdfjsRelease: null as Promise<void> | null,
    indexCommand: null as Extract<TPdfSearchWorkerCommand, {op: 'index'}> | null,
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
}));

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: {run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: () => Promise<T>) => fake.broker!.run(request, work)},
    };
});
beforeEach(async () => {
    const {JobBroker} = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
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
            const query = command.query.toLowerCase();
            const pages = decodeBinaryPageRecords(command.pagesBuffer);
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
                return {stale: true};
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
            return {evicted: true};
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
        await fake.indexRelease;
        fake.indexPages = decodeBinaryPageRecords(command.pagesBuffer);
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
vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    async runNativeToolCommand(
        command: string,
        args: string[],
        options: {
            onStdout?: (chunk: string) => void;
            signal?: AbortSignal;
        },
    ) {
        const result = (stdout: string) => ({
            stdout,
            stderr: '',
            exitCode: 0,
        });
        if (command === '/fake/qpdf' && args[0] === '--show-npages') {
            return result(`${fake.pageTexts.size}\n`);
        }
        if (args[0] === 'ocr-text-visibility') {
            const closeIndex = args.indexOf('--close-session');
            if (closeIndex >= 0) {
                fake.visibilityCalls.push({
                    sessionId: null,
                    closeSession: args[closeIndex + 1] ?? null,
                    pageCount: 0,
                });
                return result('{}');
            }
            const sessionIndex = args.indexOf('--session-id');
            const pageNumbers = (await readFile(args[args.indexOf('--pages-file') + 1]!, 'utf8')).trim().split('\n').map(Number);
            fake.visibilityCalls.push({
                sessionId: sessionIndex >= 0 ? (args[sessionIndex + 1] ?? null) : null,
                closeSession: null,
                pageCount: pageNumbers.length,
            });
            fake.visibilityStarted?.();
            await fake.visibilityRelease;
            return result(
                JSON.stringify({
                    format: 'evb-pdf-ocr-text-visibility',
                    schemaVersion: 4,
                    pages: pageNumbers.map((pageNumber) => {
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
                }),
            );
        }
        throw new Error(`Unexpected native tool command in search test: ${command} ${args.join(' ')}`);
    },
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: async (args: string[]) => {
        if (args[0] === '--show-npages') {
            return {
                stdout: `${fake.pageTexts.size}\n`,
                stderr: '',
                exitCode: 0,
            };
        }
        throw new Error(`Unexpected qpdf command in search test: ${args.join(' ')}`);
    },
}));
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: async (_wasmPath: string, args: string[]) => {
        if (args[0] === 'page-sizes') {
            const outputPath = args[args.indexOf('--output') + 1];
            if (!outputPath) {
                throw new Error('Missing --output path in page-sizes test mock');
            }
            const header = JSON.stringify({
                kind: 'header',
                format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
                schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
                pageCount: fake.pageTexts.size,
            });
            await writeFile(outputPath, `${header}\n`, 'utf8');
            return {
                stdout: '',
                stderr: '',
                exitCode: 0,
            };
        }
        throw new Error(`Unexpected pdf-page-ops command in search test: ${args.join(' ')}`);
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
vi.mock('@electron/utils/workerTask', async (importOriginal) => ({
    ...(await importOriginal<typeof TWorkerTaskModule>()),
    resolveUnpackedWorkerPath: () => '/fake/pdf-text-worker.js',
    async runResultWorkerTask(options: {
        workerData: {
            firstPage?: number;
            lastPage?: number;
            pageNumbers?: number[];
            purpose?: string;
        };
        resourceLimits?: {
            maxOldGenerationSizeMb?: number;
            maxYoungGenerationSizeMb?: number;
        };
        onProgressMessage: (message: unknown) => boolean;
        signal?: AbortSignal;
    }) {
        const callIndex = fake.workerCalls.length;
        fake.workerCalls.push({
            ...(options.workerData.firstPage === undefined ? {} : {firstPage: options.workerData.firstPage}),
            ...(options.workerData.lastPage === undefined ? {} : {lastPage: options.workerData.lastPage}),
            ...(options.workerData.pageNumbers === undefined ? {} : {pageNumbers: [...options.workerData.pageNumbers]}),
            ...(options.workerData.purpose === undefined ? {} : {purpose: options.workerData.purpose}),
            ...(options.resourceLimits === undefined ? {} : {resourceLimits: options.resourceLimits}),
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
                            options.signal?.addEventListener('abort', () => resolve(), {once: true});
                        }
                    });
                }
                throw failure;
            }
            const firstPage = options.workerData.firstPage ?? 1;
            const lastPage = options.workerData.lastPage ?? firstPage;
            const pages =
                options.workerData.pageNumbers && options.workerData.pageNumbers.length > 0
                    ? options.workerData.pageNumbers
                    : Array.from({length: lastPage - firstPage + 1}, (_, index) => firstPage + index);
            for (const pageNumber of pages) {
                fake.pdfjsPages.push(pageNumber);
                options.onProgressMessage({
                    type: 'page',
                    page: {
                        pageNumber,
                        text: fake.pageTexts.get(pageNumber) ?? `pdfjs page ${pageNumber}`,
                    },
                });
                if (fake.pdfjsRelease) {
                    await Promise.race([
                        fake.pdfjsRelease,
                        new Promise<void>((resolve) => {
                            if (options.signal?.aborted) {
                                resolve();
                            } else {
                                options.signal?.addEventListener('abort', () => resolve(), {once: true});
                            }
                        }),
                    ]);
                }
                if (options.signal?.aborted) {
                    break;
                }
            }
            await fake.onWorkerAfterPages?.();
            return undefined;
        } finally {
            await fake.workerStopped;
            fake.workerActive--;
        }
    },
}));

const {readPdfPageTexts, streamPdfPageTexts, streamPdfjsPageTexts} = await import('@electron/features/search/pdfPageTexts');
const {streamItems} = await import('@electron/features/search/streamItems');
const {buildSearchIndex, cancelSearchIndexBuilds} = await import('@electron/features/search/searchIndex');
const {runWithMainOperationCancellationSignal} = await import('@electron/operation-lifecycle/mainOperationLifecycle');
const {readDocumentTextSnapshot} = await import('@electron/features/ocr/main/documentText');

afterEach(() => {
    fake.workerStarted = null;
    fake.workerFailure = null;
    fake.workerFailureWaitsForAbort = false;
    fake.workerCalls = [];
    fake.onWorkerAfterPages = null;
    fake.pageTexts = new Map();
    fake.evbOcrText = null;
    fake.evbOcrPages = null;
    fake.pageOpsBinaryPath = null;
    fake.visibilityCalls = [];
    fake.visibilityStarted = null;
    fake.visibilityRelease = null;
    fake.pdfjsPages = [];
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
        const error = Object.assign(new Error('translated detail'), {code: nativeCode});
        expect(toSearchIpcError(error).errorEnvelope).toMatchObject({
            code: searchCode,
            retryable,
        });
    });
});

describe('search index text budget', () => {
    it('reports a read page while grouped visibility is pending and keeps progress monotonic', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-progress-'));
        fake.evbOcrText = 'recognized first page';
        fake.pageTexts.set(1, 'layout fragments');
        fake.pageTexts.set(512, 'last page');
        fake.indexCoverage = {
            pageCount: 512,
            pagesScanned: 512,
            pagesWritten: 2,
            truncated: false,
            missingTextPageSample: [],
        };
        let release!: () => void;
        fake.visibilityRelease = new Promise((resolve) => {
            release = resolve;
        });
        const inspecting = new Promise<void>((resolve) => {
            fake.visibilityStarted = resolve;
        });
        const progress: number[] = [];
        const indexed = buildSearchIndex(
            {
                indexPath: join(directory, 'index'),
                documentRevision: 'revision',
                readPageCount: () => Promise.resolve(512),
                readPages: (signal, pageCount, onProgress) =>
                    streamPdfPageTexts(
                        join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
                        {
                            signal,
                            ...(pageCount === undefined ? {} : {lastPage: pageCount}),
                        },
                        onProgress,
                    ),
            },
            {onProgress: (pageNumber) => progress.push(pageNumber)},
        );
        try {
            await inspecting;
            expect([...progress]).toEqual([1]);
            release();
            await indexed;
            expect(progress.at(-1)).toBe(512);
            expect(progress.every((pageNumber, index) => pageNumber >= (progress[index - 1] ?? 0))).toBe(true);
            expect(fake.indexPages[0]).toEqual({
                pageNumber: 1,
                text: 'recognized first page',
            });
        } finally {
            release();
            await indexed;
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('partitions contiguous and sparse requests into at most 32 requested pages per worker with 48/8 MiB V8 resource limits', async () => {
        for (let pageNumber = 1; pageNumber <= 80; pageNumber += 1) {
            fake.pageTexts.set(pageNumber, `page ${pageNumber}`);
        }
        const collected: number[] = [];
        for await (const page of streamPdfPageTexts(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'))) {
            collected.push(page.pageNumber);
        }
        expect(collected).toHaveLength(80);
        expect(fake.workerCalls).toEqual([
            {
                firstPage: 1,
                lastPage: 32,
                purpose: 'catalog',
                resourceLimits: {maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8},
            },
            {
                firstPage: 33,
                lastPage: 64,
                purpose: 'catalog',
                resourceLimits: {maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8},
            },
            {
                firstPage: 65,
                lastPage: 80,
                purpose: 'catalog',
                resourceLimits: {maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8},
            },
        ]);

        // Sparse request of 50 pages partitions into 32 + 18 requested pages across two workers.
        fake.workerCalls = [];
        const sparseRequested = Array.from({length: 50}, (_, index) => index * 2 + 1);
        const sparsePages = await readPdfPageTexts(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'), sparseRequested);
        expect(sparsePages.map((p) => p.pageNumber)).toEqual(sparseRequested);
        expect(fake.workerCalls).toHaveLength(2);
        expect(fake.workerCalls[0]!.pageNumbers).toEqual(sparseRequested.slice(0, 32));
        expect(fake.workerCalls[1]!.pageNumbers).toEqual(sparseRequested.slice(32));
        expect(fake.workerCalls[0]!.resourceLimits).toEqual({maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8});
        expect(fake.workerCalls[1]!.resourceLimits).toEqual({maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8});
    });

    it('S5: preserves decoded EVB OCR text and layout via shared admission while reading undecoded pages in PDF.js and enforces maxPageBytes on decoded lines', async () => {
        fake.pageTexts.set(1, 'pdfjs fallback should not run for page 1');
        fake.pageTexts.set(2, 'pdfjs page 2');
        fake.evbOcrPages = new Map([[1, 'EVB decoded paragraph']]);

        const collected = [];
        for await (const page of streamPdfPageTexts(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'))) {
            collected.push(page);
        }

        // Only undecoded page 2 was sent to PDF.js; page 1 kept its EVB OCR text and layout.
        expect(fake.pdfjsPages).toEqual([2]);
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
                text: 'pdfjs page 2',
            },
        ]);

        // Decoded pure-EVB OCR page exceeding maxPageBytes reports overBudget via shared owner and stops extraction.
        fake.pdfjsPages = [];
        const capped = [];
        for await (const page of streamPdfPageTexts(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'), {
            maxPageBytes: 4,
        })) {
            capped.push(page);
        }
        expect(capped).toEqual([{pageNumber: 1, text: '', overBudget: true}]);
        expect(fake.pdfjsPages).toEqual([]);
    });

    it('treats worker OOM as an extraction failure that invalidates partial index and catalog output instead of returning empty text', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-oom-'));
        for (let pageNumber = 1; pageNumber <= 40; pageNumber += 1) {
            fake.pageTexts.set(pageNumber, `page ${pageNumber}`);
        }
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
                            {signal, ...(pageCount === undefined ? {} : {lastPage: pageCount})},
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
            await rm(directory, {recursive: true, force: true});
        }
    });

    it('bounds producer buffering in streamItems and stops starting workers when a stalled consumer fills the queue ceiling', async () => {
        // Direct streamItems backpressure test.
        const startedBatches: number[] = [];
        const directStream = streamItems<string>(
            async (emit, _signal, waitForDrain) => {
                for (let batch = 1; batch <= 4; batch += 1) {
                    await waitForDrain();
                    startedBatches.push(batch);
                    emit('x'.repeat(100));
                }
            },
            undefined,
            {
                maxBufferedBytes: 100,
                measureItemBytes: (item) => Buffer.byteLength(item, 'utf8'),
            },
        );
        // Pulling item 1 starts the generator: batch 1 is consumed, batch 2 fills the 100-byte queue,
        // and batch 3 must pause while the consumer is stalled.
        expect((await directStream.next()).value).toHaveLength(100);
        await vi.waitFor(() => expect(startedBatches).toEqual([1, 2]));
        for (let turn = 0; turn < 6; turn += 1) {
            await new Promise<void>((resolve) => setImmediate(resolve));
        }
        expect(startedBatches).toEqual([1, 2]);
        // Pulling item 2 drains the queue and allows batch 3 to run.
        expect((await directStream.next()).value).toHaveLength(100);
        await vi.waitFor(() => expect(startedBatches).toEqual([1, 2, 3]));
        // Closing while paused in waitForDrain unwinds cleanly without starting batch 4.
        await directStream.return(undefined);
        expect(startedBatches).toEqual([1, 2, 3]);

        // End-to-end streamPdfjsPageTexts stops starting worker 2 while queue holds >= maxBufferedBytes.
        for (let pageNumber = 1; pageNumber <= 96; pageNumber += 1) {
            fake.pageTexts.set(pageNumber, 'a'.repeat(1024));
        }
        const pdfStream = streamPdfjsPageTexts(
            join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
            {firstPage: 1, lastPage: 96},
            undefined,
            {
                purpose: 'catalog',
                maxBufferedBytes: 31 * 1024,
            },
        );
        // Pull page 1 (31 KiB remains queued from worker 1 === maxBufferedBytes); worker 2 must stay paused!
        expect((await pdfStream.next()).value).toMatchObject({pageNumber: 1});
        for (let turn = 0; turn < 6; turn += 1) {
            await new Promise<void>((resolve) => setImmediate(resolve));
        }
        expect(fake.workerCalls).toHaveLength(1);
        // Pull page 2 (drops queued bytes to 30 KiB < 31 KiB); worker 2 now starts!
        expect((await pdfStream.next()).value).toMatchObject({pageNumber: 2});
        await vi.waitFor(() => expect(fake.workerCalls).toHaveLength(2));
        await pdfStream.return(undefined);
        expect(fake.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('requires the built worker for bulk reads (>32 pages) when the worker script is missing', async () => {
        fake.workerFailure = () =>
            Object.assign(new Error("Cannot find module '/fake/pdf-text-worker.js'"), {code: 'ERR_MODULE_NOT_FOUND'});
        const pages = streamPdfjsPageTexts(
            join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
            {firstPage: 1, lastPage: 64},
            undefined,
            {purpose: 'catalog'},
        );
        await expect(pages.next()).rejects.toThrow(/Cannot find module/u);
    });

    it('stages each worker batch until source witness validation passes, refusing mixed revisions on mid-worker change', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-search-witness-'));
        const tempPdf = join(dir, 'mutable.pdf');
        await writeFile(tempPdf, '%PDF-1.4\n%%EOF\n');
        fake.pageTexts.set(1, 'rev-1 page 1');
        fake.pageTexts.set(2, 'rev-1 page 2');
        fake.onWorkerAfterPages = async () => {
            await writeFile(tempPdf, '%PDF-1.4\n%mutated-mid-worker\n%%EOF\n');
        };
        try {
            const received: number[] = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(tempPdf, {firstPage: 1, lastPage: 2})) {
                        received.push(page.pageNumber);
                    }
                })(),
            ).rejects.toThrow('PDF source changed during text extraction');
            // Neither page of the mutated worker batch was published.
            expect(received).toEqual([]);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('keys search index builds with text-9 revision identity for both rev: and ti: keys', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-rev9-'));
        try {
            await buildSearchIndex({
                indexPath: join(directory, 'rev.index'),
                documentRevision: 'r-abc',
                async *readPages() {
                    yield {pageNumber: 1, text: 'hello'};
                },
            });
            expect(fake.indexCommand?.documentRevision).toBe('text-9:rev:r-abc');

            await buildSearchIndex({
                indexPath: join(directory, 'ti.index'),
                documentRevision: 'r-abc',
                textIdentity: 'ti1:xyz',
                async *readPages() {
                    yield {pageNumber: 1, text: 'hello'};
                },
            });
            expect(fake.indexCommand?.documentRevision).toBe('text-9:ti:ti1:xyz');
        } finally {
            await rm(directory, {recursive: true, force: true});
        }
    });

    it('reports the first page over the budget to the index and stops reading pages there', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-budget-'));
        const pageTexts = ['small page', 'x'.repeat(SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes + 1), 'never read'];
        const pulled: number[] = [];
        try {
            await buildSearchIndex({
                indexPath: join(directory, 'index'),
                documentRevision: 'revision',
                readPageCount: () => Promise.resolve(pageTexts.length),
                async *readPages() {
                    for (const [index, text] of pageTexts.entries()) {
                        pulled.push(index + 1);
                        yield {
                            pageNumber: index + 1,
                            text,
                        };
                    }
                },
            });

            // What the indexer makes of the report is its own contract
            // (pdf-search a_page_over_the_budget_ends_the_index_as_truncated).
            expect(fake.indexPages).toEqual([
                {
                    pageNumber: 1,
                    text: 'small page',
                },
                {
                    pageNumber: 2,
                    overBudget: true,
                },
            ]);
            expect(pulled).toEqual([1, 2]);
            expect(fake.indexCommand).toMatchObject({
                op: 'index',
                pageCount: 3,
                maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
            });
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    // A command can fail before it reads its input (build check, admission,
    // spawn); the extracted text file must not stay open behind it.
    it.runIf(process.platform === 'linux')('leaves no open input file when the indexer fails before reading it', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-search-input-'));
        fake.indexFailure = new Error('evb-pdf-search failed to start');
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
            ).rejects.toThrow('evb-pdf-search failed to start');
            const openFiles = await Promise.all(
                (await readdir('/proc/self/fd')).map((fd) => readlink(`/proc/self/fd/${fd}`).catch(() => '')),
            );
            expect(openFiles.filter((target) => target.startsWith(directory))).toEqual([]);
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it.each([
        ['a negative page count', {pageCount: -1}],
        ['a negative written page count', {pagesWritten: -1}],
        ['more pages written than scanned', {pagesWritten: 3}],
        ['more pages scanned than the document has', {pagesScanned: 3}],
        [
            'a page without text beyond the pages scanned',
            {
                pagesScanned: 1,
                missingTextPageSample: [2],
            },
        ],
        ['page 0 among the pages without text', {missingTextPageSample: [0]}],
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

describe('document text snapshot budget', () => {
    it('rejects a snapshot at the page that crosses the budget and reads no later page window', async () => {
        for (let pageNumber = 1; pageNumber <= 1_000; pageNumber += 1) {
            fake.pageTexts.set(pageNumber, Array.from({length: 2_500}, (_, word) => `p${pageNumber}w${word}`).join(' '));
        }

        await expect(
            readDocumentTextSnapshot(
                '/working-copy/document.pdf',
                join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
                requireDocumentRevisionToken('revision'),
                1_000,
            ),
        ).rejects.toThrow(`Document text exceeds ${MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH} characters; export it in page windows`);
        // Page 363 crosses 8 MiB of text inside worker batch [353..384]; stops immediately (at most 1 prefetched 32-page batch <= 416) instead of extracting through 512.
        const maxPageRead = Math.max(...fake.workerCalls.map((call) => call.lastPage ?? 0));
        expect(maxPageRead).toBeGreaterThanOrEqual(363);
        expect(maxPageRead).toBeLessThanOrEqual(416);
        expect(fake.workerCalls.every((call) => (call.lastPage ?? 0) - (call.firstPage ?? 1) + 1 <= 32)).toBe(true);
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
        const {createSearchService} = await import('@electron/features/search/main/searchService');
        const service = createSearchService();
        try {
            service.subscribeProgress({sender: sender as never});
            const response = await service.run(
                {sender: sender as never},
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

    // Split panes in one window share one renderer; each pane owns its own search.
    it('keeps one pane searching while another pane of the same window searches', async () => {
        fake.indexCoverage = {
            pageCount: 1,
            pagesScanned: 1,
            pagesWritten: 1,
            truncated: false,
            missingTextPageSample: [],
        };
        const sender = Object.assign(new EventEmitter(), {
            id: 72,
            send: vi.fn(),
            isDestroyed: () => false,
        });
        const document = {
            indexPath: '/unused/index',
            documentRevision: 'revision',
            async *readPages() {},
        };
        const firstPaneDocument = Promise.withResolvers<typeof document>();
        const request = (requestId: string, resolveDocument: (signal: AbortSignal) => Promise<typeof document>) => ({
            matchCase: false,
            wholeWord: false,
            useRegex: false,
            requestId: requireRequestId(requestId),
            requestIdPrefix: 'search',
            query: 'needle',
            resolveDocument,
        });
        const {createSearchService} = await import('@electron/features/search/main/searchService');
        const service = createSearchService();
        try {
            const firstPane = service.run(
                {sender: sender as never},
                request('first-pane', () => firstPaneDocument.promise),
            );
            const found = {
                results: [],
                truncated: false,
                coverage: fake.indexCoverage,
            };
            await expect(
                service.run(
                    {sender: sender as never},
                    request('second-pane', async () => document),
                ),
            ).resolves.toEqual(found);
            firstPaneDocument.resolve(document);
            await expect(firstPane).resolves.toEqual(found);

            const unnamed = service.run(
                {sender: sender as never},
                request(
                    'canceled-pane',
                    (signal) =>
                        new Promise((_resolve, reject) => {
                            const abort = () => reject(new Error('Search canceled'));
                            if (signal.aborted) {
                                abort();
                            }
                            signal.addEventListener('abort', abort, {once: true});
                        }),
                ),
            );
            expect(service.cancel({sender: sender as never})).toEqual({canceled: true});
            await expect(unnamed).resolves.toMatchObject({canceled: true});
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
            const {createSearchService} = await import('@electron/features/search/main/searchService');
            const service = createSearchService();
            try {
                const search = service.run(
                    {sender: sender as never},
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
                                signal.addEventListener('abort', () => reject(new Error('Search canceled')), {once: true});
                            }),
                    },
                );
                const signal = await started.promise;

                sender.emit(end, {}, 'app://renderer/', false, true);

                expect(signal.aborted).toBe(true);
                await expect(search).resolves.toMatchObject({canceled: true});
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
        resources: {
            cpuTokens: 1,
            nativeProcesses: 0,
            estimatedResidentBytes: 256 * 1024 * 1024,
            ioWeight: 1,
        },
        ...(signal ? {signal} : {}),
    });
    const path = () => join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');

    it('never constructs a queued worker after the producer signal is canceled', async () => {
        fake.pageTexts.set(1, 'Page text');
        const broker = fake.broker!;
        const blocker = await broker.acquire(request());
        const controller = new AbortController();
        const pages = streamPdfPageTexts(path(), {signal: controller.signal});
        const pending = pages.next();
        const observed = pending.catch((error: unknown) => error);
        await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
        expect(fake.workerActive).toBe(0);
        const reason = new Error('queued document closed');
        controller.abort(reason);
        expect(await observed).toBe(reason);
        await pages.return(undefined);
        blocker.release();
        expect(fake.pdfjsPages).toEqual([]);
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

    it('does not start a queued worker after a bare iterator return', async () => {
        fake.pageTexts.set(1, 'Page text');
        const broker = fake.broker!;
        const blocker = await broker.acquire(request());
        const pages = streamPdfPageTexts(path());
        const first = pages.next();
        await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
        const leaving = pages.return(undefined);
        // Release the test blocker so even a broken implementation settles and can be reported.
        // A pending async-generator next() otherwise prevents its return() finally from running.
        blocker.release();
        await first;
        await leaving;
        expect(fake.pdfjsPages).toEqual([]);
        expect(broker.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it.each([false, true])(
        'keeps the native termination outcome when a bare return cancels a pending read (marked: %s)',
        async (marked) => {
            const {markUnprovenNativeTermination} = await import('@electron/utils/nativeTerminationProof');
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
                        signal.addEventListener('abort', () => reject(signal.reason), {once: true});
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

            await expect(joined).resolves.toMatchObject({pagesWritten: 1});
            await expect(first).resolves.toMatchObject({pagesWritten: 1});
            expect(fake.indexRuns).toBe(1);
        }));

    it('starts a new build for a search that arrives while a canceled one unwinds', () =>
        withIndexDirectory(async (indexPath) => {
            const source = gatedPages(['page']);
            const document = {
                indexPath,
                documentRevision: 'revision',
                readPages: source.readPages,
            };
            const canceled = buildSearchIndex(document).catch((error: unknown) => error);
            cancelSearchIndexBuilds(indexPath);
            const next = buildSearchIndex(document);
            source.open(1);

            await expect(next).resolves.toMatchObject({pagesWritten: 1});
            expect(await canceled).toBeInstanceOf(Error);
            expect(fake.indexRuns).toBe(1);
        }));

    it('frees extraction capacity before the indexer runs', () =>
        withIndexDirectory(async (indexPath) => {
            fake.pageTexts.set(1, 'PDF.js text');
            await buildSearchIndex({
                indexPath,
                documentRevision: 'revision',
                readPageCount: () => Promise.resolve(1),
                readPages: (signal, pageCount, onProgress) =>
                    streamPdfPageTexts(
                        join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'),
                        {
                            signal,
                            ...(pageCount === undefined ? {} : {lastPage: pageCount}),
                        },
                        onProgress,
                    ),
            });

            expect(fake.pdfjsPages).toEqual([1]);
            expect(fake.indexStartCapacity).toEqual({
                brokerActive: 0,
                workers: 0,
            });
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
        const {createSearchService} = await import('@electron/features/search/main/searchService');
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
            service.subscribeProgress({sender: sender as never});
            search = service.run(
                {sender: sender as never},
                {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: options.useRegex ?? false,
                    ...(options.limit === undefined ? {} : {limit: options.limit}),
                    ...(options.resultOffset === undefined ? {} : {resultOffset: options.resultOffset}),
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
            const {source, provisional, releaseIndexer, response} = await searchWhileIndexing(indexPath, {onCleanup});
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
        }));

    it('includes the pages a running build extracted before the search joined it', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const {source, provisional, releaseIndexer, response} = await searchWhileIndexing(indexPath, {
                onCleanup,
                async beforeSearch(document, pages) {
                    const extracted: number[] = [];
                    void buildSearchIndex(document, {onProgress: (pageNumber) => extracted.push(pageNumber)}).catch(() => undefined);
                    pages.open(1, 2);
                    await vi.waitFor(() => expect(extracted).toContain(2));
                },
            });
            await vi.waitFor(() =>
                expect(provisional().at(-1)).toMatchObject({
                    processed: 2,
                    results: [match(1, 0, 0, 2, 'a ', ' here')],
                }),
            );
            source.open(3);
            await vi.waitFor(() => expect(provisional().at(-1)?.results).toHaveLength(3));
            releaseIndexer();

            await expect(response).resolves.toMatchObject({results: [indexedMatch]});
            expect(fake.indexRuns).toBe(1);
        }));

    it('stops at the first match past the result limit', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const {source, provisional, releaseIndexer, response} = await searchWhileIndexing(indexPath, {
                limit: 2,
                onCleanup,
            });
            source.open(1, 2, 3);
            await vi.waitFor(() => expect(provisional().at(-1)?.truncated).toBe(true));
            releaseIndexer();

            await response;
            expect(provisional().at(-1)).toMatchObject({
                results: [match(1, 0, 0, 2, 'a ', ' here'), match(3, 0, 1, 0, '', ' needle')],
                truncated: true,
            });
        }));

    it('leaves later result windows to the index', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const {source, progress, provisional, releaseIndexer, response} = await searchWhileIndexing(indexPath, {
                resultOffset: 500,
                onCleanup,
            });
            source.open(1, 2, 3);
            // Every running event would carry provisional matches; this one follows the last page.
            await vi.waitFor(() =>
                expect(progress()).toContainEqual(
                    expect.objectContaining({
                        processed: 3,
                        status: 'running',
                    }),
                ),
            );
            releaseIndexer();

            await expect(response).resolves.toMatchObject({results: [indexedMatch]});
            expect(provisional()).toEqual([]);
            expect(fake.provisionalSearches).toBe(0);
        }));

    it('streams a leading-space literal query across a long blank layout run', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const blank = ' '.repeat(32 * 1024);
            const {source, provisional, releaseIndexer, response} = await searchWhileIndexing(indexPath, {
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
                            excerpt: expect.objectContaining({match: ' needle'}),
                        }),
                    ],
                    truncated: false,
                }),
            );
            releaseIndexer();

            await expect(response).resolves.toMatchObject({results: [indexedMatch]});
        }));

    it('leaves a regular expression to the index', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const {source, progress, provisional, releaseIndexer, response} = await searchWhileIndexing(indexPath, {
                useRegex: true,
                onCleanup,
            });
            source.open(1, 2, 3);
            // Every running event would carry provisional matches; this one follows the last page.
            await vi.waitFor(() =>
                expect(progress()).toContainEqual(
                    expect.objectContaining({
                        processed: 3,
                        status: 'running',
                    }),
                ),
            );
            releaseIndexer();

            await expect(response).resolves.toEqual({
                results: [indexedMatch],
                truncated: false,
                coverage,
            });
            expect(provisional()).toEqual([]);
            expect(fake.provisionalSearches).toBe(0);
        }));
});

describe('multi-window OCR visibility session', () => {
    const pdfPath = () => join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');

    it('reuses one WASM visibility session across >1024 pages in 4-window loads, reports progress, and closes cleanly', async () => {
        const totalPages = 4_500;
        for (let page = 1; page <= totalPages; page += 1) {
            fake.pageTexts.set(page, `Page ${page}`);
        }
        fake.evbOcrText = 'Decoded OCR text';
        fake.pageOpsBinaryPath = '/fake/evb-pdf-page-ops.wasm';

        const progressPages: number[] = [];
        const yielded: number[] = [];
        for await (const page of streamPdfPageTexts(pdfPath(), {}, (pageNumber) => progressPages.push(pageNumber))) {
            yielded.push(page.pageNumber);
        }

        expect(yielded).toHaveLength(totalPages);
        expect(progressPages[0]).toBe(1);
        expect(progressPages.at(-1)).toBe(totalPages);

        const inspectCalls = fake.visibilityCalls.filter((call) => call.closeSession === null);
        const closeCalls = fake.visibilityCalls.filter((call) => call.closeSession !== null);
        expect(inspectCalls).toHaveLength(5);
        expect(inspectCalls.map((call) => call.pageCount)).toEqual([1024, 1024, 1024, 1024, 404]);
        const sessionId = inspectCalls[0]?.sessionId;
        expect(sessionId).toBeTruthy();
        expect(inspectCalls.every((call) => call.sessionId === sessionId)).toBe(true);
        expect(closeCalls).toHaveLength(1);
        expect(closeCalls[0]?.closeSession).toBe(sessionId);
    });

    it('closes the visibility session when canceled mid-stream and never deadlocks 8 concurrent readers', async () => {
        const totalPages = 2_500;
        for (let page = 1; page <= totalPages; page += 1) {
            fake.pageTexts.set(page, `Page ${page}`);
        }
        fake.evbOcrText = 'OCR text';
        fake.pageOpsBinaryPath = '/fake/evb-pdf-page-ops.wasm';

        // 1. Mid-stream cancel closes the opened session.
        const controller = new AbortController();
        const canceledPages: number[] = [];
        await expect(
            (async () => {
                for await (const page of streamPdfPageTexts(pdfPath(), {signal: controller.signal})) {
                    canceledPages.push(page.pageNumber);
                    if (canceledPages.length === 10) {
                        controller.abort(new Error('canceled mid-search'));
                    }
                }
            })(),
        ).rejects.toThrow('canceled mid-search');
        const closeAfterCancel = fake.visibilityCalls.filter((call) => call.closeSession !== null);
        expect(closeAfterCancel).toHaveLength(1);

        // 2. 8 concurrent multi-window extractions complete without holding broker slots across Poppler.
        fake.visibilityCalls = [];
        const concurrent = await Promise.all(
            Array.from({length: 8}, async () => {
                let count = 0;
                for await (const _page of streamPdfPageTexts(pdfPath())) {
                    count += 1;
                }
                return count;
            }),
        );
        expect(concurrent).toEqual(Array(8).fill(totalPages));
        expect(fake.broker!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
        const concurrentCloses = fake.visibilityCalls.filter((call) => call.closeSession !== null);
        expect(concurrentCloses).toHaveLength(8);
    });
});
