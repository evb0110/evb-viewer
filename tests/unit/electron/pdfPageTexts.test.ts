import {mkdtemp, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type * as TWorkerTaskModule from '@electron/utils/workerTask';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

const state = vi.hoisted(() => ({
    broker: null as TJobBrokerModule.JobBroker | null,
    pageCount: 1,
    onGetPageCount: null as (() => Promise<void> | void) | null,
    pageTexts: new Map<number, string>(),
    workerCalls: [] as Array<{
        firstPage?: number;
        lastPage?: number;
        pageNumbers?: number[];
        maxPageBytes?: number;
        maxBatchBytes?: number;
        purpose?: string;
        resourceLimits?: {
            maxOldGenerationSizeMb?: number;
            maxYoungGenerationSizeMb?: number;
        };
    }>,
    onWorkerAfterPage: null as ((pageNumber: number, callIndex: number, signal?: AbortSignal) => Promise<void> | void) | null,
    onWorkerAfterPages: null as ((callIndex: number) => Promise<void> | void) | null,
    workerBatchLimitAfterPage: null as number | null,
    visibilityPages: null as Map<
        number,
        {
            evbOcrLayer: true;
            paintedText: false;
            hiddenText: false;
            evbOcrLines: Array<{text: string; words: []}>;
        }
    > | null,
}));

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: {
            run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: () => Promise<T>) => state.broker!.run(request, work),
        },
    };
});

vi.mock('@electron/pdf/pdfPageCount', () => ({
    async getPdfPageCount(_pdfPath: string, options?: {signal?: AbortSignal}) {
        options?.signal?.throwIfAborted();
        const count = state.pageCount;
        await state.onGetPageCount?.();
        return count;
    },
}));

vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () => null,
}));

vi.mock('@electron/pdf/inspectPdfPageTextVisibility', () => ({
    openPdfPageTextVisibilitySession: () => ({
        inspectPages: async (pageNumbers: readonly number[]) => {
            if (state.visibilityPages === null) {
                return {
                    status: 'degraded' as const,
                    reason: 'native-tool-unavailable' as const,
                    message: 'unavailable in unit test',
                    visibility: new Map(),
                };
            }
            const visibility = new Map();
            for (const pageNumber of pageNumbers) {
                const entry = state.visibilityPages.get(pageNumber);
                if (entry !== undefined) {
                    visibility.set(pageNumber, entry);
                }
            }
            return {
                status: 'available' as const,
                visibility,
            };
        },
        close: async () => undefined,
    }),
}));

vi.mock('@electron/utils/workerTask', async (importOriginal) => {
    const actual = await importOriginal<typeof TWorkerTaskModule>();
    return {
        ...actual,
        resolveUnpackedWorkerPath: () => '/fake/pdf-text-worker.js',
        async runResultWorkerTask(options: {
            workerData: {
                firstPage?: number;
                lastPage?: number;
                pageNumbers?: number[];
                maxPageBytes?: number;
                maxBatchBytes?: number;
                purpose?: string;
            };
            resourceLimits?: {
                maxOldGenerationSizeMb?: number;
                maxYoungGenerationSizeMb?: number;
            };
            onProgressMessage: (message: unknown) => boolean;
            signal?: AbortSignal;
        }) {
            const callIndex = state.workerCalls.length;
            state.workerCalls.push({
                ...(options.workerData.firstPage === undefined ? {} : {firstPage: options.workerData.firstPage}),
                ...(options.workerData.lastPage === undefined ? {} : {lastPage: options.workerData.lastPage}),
                ...(options.workerData.pageNumbers === undefined ? {} : {pageNumbers: [...options.workerData.pageNumbers]}),
                ...(options.workerData.maxPageBytes === undefined ? {} : {maxPageBytes: options.workerData.maxPageBytes}),
                ...(options.workerData.maxBatchBytes === undefined ? {} : {maxBatchBytes: options.workerData.maxBatchBytes}),
                ...(options.workerData.purpose === undefined ? {} : {purpose: options.workerData.purpose}),
                ...(options.resourceLimits === undefined ? {} : {resourceLimits: options.resourceLimits}),
            });
            const firstPage = options.workerData.firstPage ?? 1;
            const lastPage = options.workerData.lastPage ?? firstPage;
            const pages =
                options.workerData.pageNumbers && options.workerData.pageNumbers.length > 0
                    ? options.workerData.pageNumbers
                    : Array.from({length: lastPage - firstPage + 1}, (_, index) => firstPage + index);
            for (const pageNumber of pages) {
                options.signal?.throwIfAborted();
                options.onProgressMessage({
                    type: 'page',
                    page: {
                        pageNumber,
                        text: state.pageTexts.get(pageNumber) ?? `page ${pageNumber}`,
                    },
                });
                await state.onWorkerAfterPage?.(pageNumber, callIndex, options.signal);
                if (state.workerBatchLimitAfterPage !== null && pageNumber === state.workerBatchLimitAfterPage) {
                    const nextIndex = pages.indexOf(pageNumber) + 1;
                    if (nextIndex < pages.length) {
                        await state.onWorkerAfterPages?.(callIndex);
                        return {
                            batchLimitReached: true,
                            nextPage: pages[nextIndex],
                        };
                    }
                }
            }
            await state.onWorkerAfterPages?.(callIndex);
            return undefined;
        },
    };
});

const {streamPdfjsPageTexts, streamPdfPageTexts} = await import('@electron/features/search/pdfPageTexts');
const {getAppTempDir} = await import('@electron/utils/appTempDir');

beforeEach(async () => {
    const {JobBroker} = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
    state.broker = new JobBroker({
        cpuTokens: 1,
        nativeProcesses: 2,
        estimatedResidentBytes: 512 * 1024 * 1024,
        ioWeight: 1,
    });
    state.pageCount = 1;
    state.onGetPageCount = null;
    state.pageTexts = new Map();
    state.workerCalls = [];
    state.onWorkerAfterPage = null;
    state.onWorkerAfterPages = null;
    state.workerBatchLimitAfterPage = null;
    state.visibilityPages = null;
});

afterEach(() => {
    vi.restoreAllMocks();
});

describe('pdfPageTexts witness, queue budget, and visibility-window staging regressions', () => {
    it('S1: captures source witness before counting pages and rejects atomic replacement between count and extraction', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s1-'));
        const pdfPath = join(dir, 'doc.pdf');
        const replacementPath = join(dir, 'replacement.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%original-1-page\n%%EOF\n');
            await writeFile(replacementPath, '%PDF-1.4\n%replacement-2-page-longer-content\n%%EOF\n');
            state.pageCount = 1;
            state.pageTexts.set(1, 'new page 1');
            state.pageTexts.set(2, 'new page 2');
            // Simulate atomic replacement after counting 1 page and before extraction planning.
            state.onGetPageCount = async () => {
                await rename(replacementPath, pdfPath);
            };

            const yielded: number[] = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(pdfPath)) {
                        yielded.push(page.pageNumber);
                    }
                })(),
            ).rejects.toThrow('PDF source changed during text extraction');

            expect(yielded).toEqual([]);
            // Witness failed before launching any text extraction worker.
            expect(state.workerCalls).toHaveLength(0);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('S3: streams large documents without staging scratch directories and rejects mid-stream replacement with zero post-replacement pages', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s3-stream-'));
        const pdfPath = join(dir, 'large-window.pdf');
        const replacementPath = join(dir, 'large-window-v2.pdf');
        const listStageDirs = async () => (await readdir(getAppTempDir())).filter((entry) => entry.startsWith('evb-pdf-text-stage-'));
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%large-v1\n%%EOF\n');
            state.pageCount = 36;
            const payload = 'm'.repeat(600 * 1024);
            for (let pageNumber = 1; pageNumber <= 36; pageNumber += 1) {
                state.pageTexts.set(pageNumber, `p${pageNumber}:${payload}`);
            }

            const beforeDirs = new Set(await listStageDirs());
            const collected: number[] = [];
            for await (const page of streamPdfPageTexts(pdfPath)) {
                expect(page.text.startsWith(`p${page.pageNumber}:`)).toBe(true);
                expect(page.text.length).toBe(`p${page.pageNumber}:`.length + payload.length);
                collected.push(page.pageNumber);
            }
            expect(collected).toEqual(Array.from({length: 36}, (_, idx) => idx + 1));
            expect(state.workerCalls).toHaveLength(1);
            const leakedAfterSuccess = (await listStageDirs()).filter((entry) => !beforeDirs.has(entry));
            expect(leakedAfterSuccess).toEqual([]);

            // Replace the PDF mid-stream after page 10 and mutate subsequent mock page texts:
            // stream must reject with witness error, any yielded pages must be a valid ascending
            // pre-replacement prefix, and zero post-replacement pages may be yielded.
            await writeFile(replacementPath, '%PDF-1.4\n%large-v2-changed\n%%EOF\n');
            state.workerCalls = [];
            const replaceGate = Promise.withResolvers<void>();
            state.onWorkerAfterPage = async (pageNumber, _callIndex, signal) => {
                if (pageNumber === 10) {
                    await rename(replacementPath, pdfPath);
                    for (let next = 11; next <= 36; next += 1) {
                        state.pageTexts.set(next, `replacement-${next}:${payload}`);
                    }
                    replaceGate.resolve();
                } else if (pageNumber === 11) {
                    await replaceGate.promise;
                    signal?.throwIfAborted();
                }
            };
            const yieldedOnChange: Array<{pageNumber: number; text: string}> = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(pdfPath)) {
                        yieldedOnChange.push({pageNumber: page.pageNumber, text: page.text});
                    }
                })(),
            ).rejects.toThrow('PDF source changed during text extraction');

            for (let index = 0; index < yieldedOnChange.length; index += 1) {
                const entry = yieldedOnChange[index]!;
                expect(entry.pageNumber).toBe(index + 1);
                expect(entry.pageNumber).toBeLessThanOrEqual(10);
                expect(entry.text.startsWith(`p${entry.pageNumber}:`)).toBe(true);
                expect(entry.text).not.toContain('replacement-');
            }
            const leakedAfterFailure = (await listStageDirs()).filter((entry) => !beforeDirs.has(entry));
            expect(leakedAfterFailure).toEqual([]);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('SFS-2: runs a multi-window inspection group (>256 pages) in a single worker with raised 96 MiB heap limit', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-sfs2-group-'));
        const pdfPath = join(dir, 'book260.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%book-260\n%%EOF\n');
            state.pageCount = 260;

            const collected: number[] = [];
            for await (const page of streamPdfPageTexts(pdfPath, {purpose: 'visible-search', visiblePageOnly: true})) {
                collected.push(page.pageNumber);
            }

            expect(collected).toHaveLength(260);
            expect(collected[0]).toBe(1);
            expect(collected.at(-1)).toBe(260);
            expect(state.workerCalls).toHaveLength(1);
            expect(state.workerCalls[0]).toMatchObject({
                firstPage: 1,
                lastPage: 260,
                purpose: 'visible-search',
                resourceLimits: {
                    maxOldGenerationSizeMb: 96,
                    maxYoungGenerationSizeMb: 8,
                },
            });
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('SFS-3: yields validated pages and advances progress while the worker is still running', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-sfs3-live-stream-'));
        const pdfPath = join(dir, 'streaming.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%streaming\n%%EOF\n');
            state.pageCount = 2;
            state.pageTexts.set(1, 'live page 1');
            state.pageTexts.set(2, 'live page 2');

            const workerPausedAfterPage1 = Promise.withResolvers<void>();
            const releaseWorkerForPage2 = Promise.withResolvers<void>();
            let workerFinished = false;
            state.onWorkerAfterPage = async (pageNumber) => {
                if (pageNumber === 1) {
                    workerPausedAfterPage1.resolve();
                    await releaseWorkerForPage2.promise;
                }
            };
            state.onWorkerAfterPages = () => {
                workerFinished = true;
            };

            const progressPages: number[] = [];
            const stream = streamPdfPageTexts(pdfPath, {purpose: 'visible-search', visiblePageOnly: true}, (pageNumber) =>
                progressPages.push(pageNumber),
            );

            const first = await stream.next();
            await workerPausedAfterPage1.promise;
            expect(workerFinished).toBe(false);
            expect(first).toEqual({
                done: false,
                value: {
                    pageNumber: 1,
                    text: 'live page 1',
                },
            });
            // Progress advances strictly as each page is yielded.
            expect(progressPages).toEqual([1]);

            releaseWorkerForPage2.resolve();
            const second = await stream.next();
            expect(second).toEqual({
                done: false,
                value: {
                    pageNumber: 2,
                    text: 'live page 2',
                },
            });
            expect(progressPages).toEqual([1, 2]);

            const done = await stream.next();
            expect(done).toEqual({done: true, value: undefined});
            expect(workerFinished).toBe(true);
            expect(progressPages).toEqual([1, 2]);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('revalidates the source during decoded-only EVB OCR groups so mid-group replacement rejects before the next page', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-decoded-group-replace-'));
        const pdfPath = join(dir, 'decoded300.pdf');
        const replacementPath = join(dir, 'replacement.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%original-decoded\n%%EOF\n');
            await writeFile(replacementPath, '%PDF-1.4\n%replaced-decoded-longer\n%%EOF\n');
            state.pageCount = 300;
            state.visibilityPages = new Map(
                Array.from({length: 300}, (_, index) => {
                    const pageNumber = index + 1;
                    return [
                        pageNumber,
                        {
                            evbOcrLayer: true as const,
                            paintedText: false as const,
                            hiddenText: false as const,
                            evbOcrLines: [{text: `ocr page ${pageNumber}`, words: [] as []}],
                        },
                    ];
                }),
            );

            const yielded: number[] = [];
            let caught: unknown;
            try {
                for await (const page of streamPdfPageTexts(pdfPath, {purpose: 'catalog'})) {
                    yielded.push(page.pageNumber);
                    if (page.pageNumber === 256) {
                        await rename(replacementPath, pdfPath);
                    }
                }
            } catch (error) {
                caught = error;
            }

            expect(caught).toBeInstanceOf(Error);
            expect((caught as Error).message).toBe('PDF source changed during text extraction');
            expect(yielded).toHaveLength(256);
            expect(yielded.at(-1)).toBe(256);
            expect(state.workerCalls).toHaveLength(0);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('waits for queued bytes to drain before launching a continuation worker so undelivered text stays within maxBufferedBytes', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-backpressure-continuation-'));
        const pdfPath = join(dir, 'backpressure.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%backpressure\n%%EOF\n');
            for (let pageNumber = 1; pageNumber <= 8; pageNumber += 1) {
                state.pageTexts.set(pageNumber, String(pageNumber).repeat(8));
            }
            state.workerBatchLimitAfterPage = 4;

            const stream = streamPdfjsPageTexts(pdfPath, {firstPage: 1, lastPage: 8}, undefined, {
                purpose: 'visible-search',
                maxBatchBytes: 32,
                maxBufferedBytes: 32,
            });

            const flushMicrotasks = async () => {
                for (let turn = 0; turn < 10; turn += 1) {
                    await Promise.resolve();
                }
            };

            // Pull page 1; pages 2..4 (24 bytes) remain buffered in the queue while consumer pauses.
            const p1 = await stream.next();
            expect(p1).toEqual({done: false, value: {pageNumber: 1, text: '11111111'}});
            await flushMicrotasks();
            // Continuation worker must NOT launch while 24 bytes remain buffered for a 32-byte batch cap.
            expect(state.workerCalls).toHaveLength(1);

            const p2 = await stream.next();
            const p3 = await stream.next();
            expect(p2.value?.pageNumber).toBe(2);
            expect(p3.value?.pageNumber).toBe(3);
            await flushMicrotasks();
            expect(state.workerCalls).toHaveLength(1);

            // Draining page 4 empties the 32-byte budget and allows continuation worker #2 to launch.
            const p4 = await stream.next();
            expect(p4.value?.pageNumber).toBe(4);
            const p5 = await stream.next();
            expect(p5.value?.pageNumber).toBe(5);
            expect(state.workerCalls).toHaveLength(2);

            const rest: number[] = [];
            for await (const page of stream) {
                rest.push(page.pageNumber);
            }
            expect(rest).toEqual([6, 7, 8]);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });
});
