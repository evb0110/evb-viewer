import {mkdtemp, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type * as TStreamItemsModule from '@electron/features/search/streamItems';
import type * as TWorkerTaskModule from '@electron/utils/workerTask';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

const ONE_MIB = 1024 * 1024;
const THIRTY_TWO_MIB = 32 * ONE_MIB;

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
    }>,
    onWorkerAfterPages: null as ((callIndex: number) => Promise<void> | void) | null,
    queuedBytes: 0,
    peakQueuedBytes: 0,
    streamEmitCount: 0,
    streamYieldCount: 0,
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

vi.mock('@electron/features/search/streamItems', async (importOriginal) => {
    const actual = await importOriginal<typeof TStreamItemsModule>();
    return {
        ...actual,
        streamItems<T>(
            produce: (
                emit: (item: T) => void,
                signal: AbortSignal,
                waitForDrain: TStreamItemsModule.TStreamItemsWaitForDrain,
            ) => Promise<unknown>,
            signal?: AbortSignal,
            options: TStreamItemsModule.IStreamItemsOptions<T> = {},
        ) {
            const measure = options.measureItemBytes;
            const inner = actual.streamItems<T>(
                (emit, workerSignal, waitForDrain) =>
                    produce(
                        (item) => {
                            const bytes = measure ? Math.max(0, measure(item)) : 0;
                            state.queuedBytes += bytes;
                            state.peakQueuedBytes = Math.max(state.peakQueuedBytes, state.queuedBytes);
                            state.streamEmitCount += 1;
                            emit(item);
                        },
                        workerSignal,
                        waitForDrain,
                    ),
                signal,
                options,
            );
            const wrapped = (async function* () {
                try {
                    for await (const item of inner) {
                        const bytes = measure ? Math.max(0, measure(item)) : 0;
                        state.queuedBytes = Math.max(0, state.queuedBytes - bytes);
                        state.streamYieldCount += 1;
                        yield item;
                    }
                } finally {
                    await inner.return(undefined);
                }
            })();
            return wrapped;
        },
    };
});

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
            }
            await state.onWorkerAfterPages?.(callIndex);
            return undefined;
        },
    };
});

const {streamPdfPageTexts, streamPdfjsPageTexts} = await import('@electron/features/search/pdfPageTexts');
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
    state.onWorkerAfterPages = null;
    state.queuedBytes = 0;
    state.peakQueuedBytes = 0;
    state.streamEmitCount = 0;
    state.streamYieldCount = 0;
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

    it('S2: enforces the 32 MiB queue bound when admitting a >32 MiB staged worker batch while the consumer pauses', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s2-batch-'));
        const pdfPath = join(dir, 'dense.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%%EOF\n');
            // 32 pages * 1.1 MiB = 35.2 MiB from worker 1, plus 4 pages in worker 2.
            const pageText = 'a'.repeat(Math.round(1.1 * ONE_MIB));
            for (let pageNumber = 1; pageNumber <= 36; pageNumber += 1) {
                state.pageTexts.set(pageNumber, pageText);
            }

            const stream = streamPdfjsPageTexts(pdfPath, {firstPage: 1, lastPage: 36}, undefined, {
                purpose: 'catalog',
                maxPageBytes: 64 * ONE_MIB,
            });

            // Consume page 1 and pause.
            const first = await stream.next();
            expect(first.done).toBe(false);
            expect(first.value?.pageNumber).toBe(1);
            for (let turn = 0; turn < 6; turn += 1) {
                await new Promise<void>((resolve) => setImmediate(resolve));
            }

            // Worker was asked for the 32 MiB default batch cap, and even though the mock
            // returned 35.2 MiB (32 x 1.1 MiB) in batch 1, queue admission strictly admitted
            // only 29 queued pages (31.9 MiB <= 32 MiB) while holding pages 31-32 back.
            expect(state.workerCalls[0]?.maxBatchBytes).toBe(THIRTY_TWO_MIB);
            expect(state.workerCalls).toHaveLength(1);
            expect(state.streamEmitCount).toBe(30);
            expect(state.streamYieldCount).toBe(1);
            expect(state.queuedBytes).toBe(29 * pageText.length);
            expect(state.queuedBytes).toBeLessThanOrEqual(THIRTY_TWO_MIB);
            expect(state.peakQueuedBytes).toBeLessThanOrEqual(THIRTY_TWO_MIB);
            // Broker lease was released before waiting for the paused consumer.
            expect(state.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});

            // Consume page 2 and pause: exactly one more staged page (page 31) is admitted,
            // keeping queued bytes at 31.9 MiB <= 32 MiB while page 32 stays held back.
            const second = await stream.next();
            expect(second.value?.pageNumber).toBe(2);
            for (let turn = 0; turn < 6; turn += 1) {
                await new Promise<void>((resolve) => setImmediate(resolve));
            }
            expect(state.streamEmitCount).toBe(31);
            expect(state.streamYieldCount).toBe(2);
            expect(state.queuedBytes).toBe(29 * pageText.length);
            expect(state.queuedBytes).toBeLessThanOrEqual(THIRTY_TWO_MIB);
            expect(state.workerCalls).toHaveLength(1);

            // Drain all remaining pages and confirm total order + clean queue/broker state.
            const received = [first.value!.pageNumber, second.value!.pageNumber];
            for await (const page of stream) {
                received.push(page.pageNumber);
            }
            expect(received).toEqual(Array.from({length: 36}, (_, idx) => idx + 1));
            expect(state.queuedBytes).toBe(0);
            expect(state.workerCalls).toHaveLength(2);
            expect(state.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('S2: performs direct single-item handoff without deadlocking when an individually permitted page exceeds the 32 MiB queue cap', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s2-handoff-'));
        const pdfPath = join(dir, 'oversized-page.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%%EOF\n');
            const smallPage = 's'.repeat(ONE_MIB);
            const oversizedPage = 'x'.repeat(33 * ONE_MIB);
            state.pageTexts.set(1, smallPage);
            state.pageTexts.set(2, oversizedPage);
            state.pageTexts.set(3, smallPage);

            const stream = streamPdfjsPageTexts(pdfPath, {firstPage: 1, lastPage: 3}, undefined, {
                purpose: 'catalog',
                maxPageBytes: 64 * ONE_MIB,
            });

            // Consume page 1 (1 MiB) and pause: the 33 MiB page 2 must wait for a direct
            // consumer pull instead of buffering >32 MiB ahead in the queue.
            const p1 = await stream.next();
            expect(p1.value?.pageNumber).toBe(1);
            for (let turn = 0; turn < 6; turn += 1) {
                await new Promise<void>((resolve) => setImmediate(resolve));
            }
            expect(state.streamEmitCount).toBe(1);
            expect(state.queuedBytes).toBe(0);

            // Pulling page 2 triggers direct single-item handoff (no deadlock) and delivers all 33 MiB.
            const p2 = await stream.next();
            expect(p2.value?.pageNumber).toBe(2);
            expect(p2.value?.text.length).toBe(33 * ONE_MIB);

            // Page 3 then streams normally.
            const p3 = await stream.next();
            expect(p3.value?.pageNumber).toBe(3);
            expect(p3.value?.text.length).toBe(ONE_MIB);
            expect((await stream.next()).done).toBe(true);
            expect(state.queuedBytes).toBe(0);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('S3: yields 0 pages from a 40-page visibility window when the PDF is replaced during the second worker batch', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s3-40p-'));
        const pdfPath = join(dir, 'forty.pdf');
        const replacementPath = join(dir, 'forty-replacement.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%rev1\n%%EOF\n');
            await writeFile(replacementPath, '%PDF-1.4\n%rev2-replaced-during-batch-2\n%%EOF\n');
            state.pageCount = 40;
            for (let pageNumber = 1; pageNumber <= 40; pageNumber += 1) {
                state.pageTexts.set(pageNumber, `rev1 page ${pageNumber}`);
            }
            // Batch 1 (pages 1-32) passes; replace the PDF during batch 2 (pages 33-40).
            state.onWorkerAfterPages = async (callIndex) => {
                if (callIndex === 1) {
                    await rename(replacementPath, pdfPath);
                }
            };

            const yielded: number[] = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(pdfPath)) {
                        yielded.push(page.pageNumber);
                    }
                })(),
            ).rejects.toThrow('PDF source changed during text extraction');

            expect(state.workerCalls).toHaveLength(2);
            expect(yielded).toEqual([]);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('S3: spills large multi-batch windows to scratch storage, delivers all pages on valid witness, and cleans up scratch on both success and replacement', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s3-spill-'));
        const pdfPath = join(dir, 'large-window.pdf');
        const replacementPath = join(dir, 'large-window-v2.pdf');
        const listStageDirs = async () => (await readdir(getAppTempDir())).filter((entry) => entry.startsWith('evb-pdf-text-stage-'));
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%large-v1\n%%EOF\n');
            state.pageCount = 36;
            // 36 * 600 KiB ~= 21.1 MiB > 16 MiB in-memory window staging cap -> spills to disk.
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
            const leakedAfterSuccess = (await listStageDirs()).filter((entry) => !beforeDirs.has(entry));
            expect(leakedAfterSuccess).toEqual([]);

            // Now replace during batch 2 after batch 1 spilled to disk: 0 pages yielded and no leaked spill dir.
            await writeFile(replacementPath, '%PDF-1.4\n%large-v2-changed\n%%EOF\n');
            state.workerCalls = [];
            state.onWorkerAfterPages = async (callIndex) => {
                if (callIndex === 1) {
                    await rename(replacementPath, pdfPath);
                }
            };
            const yieldedOnChange: number[] = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(pdfPath)) {
                        yieldedOnChange.push(page.pageNumber);
                    }
                })(),
            ).rejects.toThrow('PDF source changed during text extraction');
            expect(yieldedOnChange).toEqual([]);
            const leakedAfterFailure = (await listStageDirs()).filter((entry) => !beforeDirs.has(entry));
            expect(leakedAfterFailure).toEqual([]);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });

    it('S5+S6: advances progress monotonically during window staging and stops batches early on maxTotalTextLength', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-p207-s5-s6-'));
        try {
            const pdfPath = join(dir, 'large-window.pdf');
            await writeFile(pdfPath, '%PDF-1.4\n%s5s6\n%%EOF\n');
            state.pageCount = 96;
            for (let pageNumber = 1; pageNumber <= 96; pageNumber += 1) {
                state.pageTexts.set(pageNumber, 'x'.repeat(100));
            }

            // S6: Progress advances across multi-batch staging BEFORE the first page is yielded, and stays monotonic.
            const progressEvents: number[] = [];
            let firstYieldedAtProgressCount = -1;
            const yieldedAll: number[] = [];
            for await (const page of streamPdfPageTexts(pdfPath, {purpose: 'visible-search'}, (p) => progressEvents.push(p))) {
                if (firstYieldedAtProgressCount === -1) {
                    firstYieldedAtProgressCount = progressEvents.length;
                }
                yieldedAll.push(page.pageNumber);
            }
            expect(yieldedAll).toHaveLength(96);
            expect(progressEvents.length).toBeGreaterThan(1);
            expect(firstYieldedAtProgressCount).toBe(progressEvents.length);
            expect(progressEvents.at(-1)).toBe(96);
            for (let i = 1; i < progressEvents.length; i += 1) {
                expect(progressEvents[i]!).toBeGreaterThan(progressEvents[i - 1]!);
            }

            // S5: Crossing maxTotalTextLength on page 20 stops extraction early (at most 1 prefetched batch, never reaching batch 3 [65..96]).
            state.workerCalls = [];
            const yieldedBudgeted: number[] = [];
            for await (const page of streamPdfPageTexts(pdfPath, {purpose: 'catalog', maxTotalTextLength: 1_950})) {
                yieldedBudgeted.push(page.pageNumber);
            }
            expect(yieldedBudgeted).toEqual(Array.from({length: 20}, (_, idx) => idx + 1));
            expect(state.workerCalls.length).toBeLessThanOrEqual(2);
            expect(Math.max(...state.workerCalls.map((call) => call.lastPage ?? 0))).toBeLessThan(65);
        } finally {
            await rm(dir, {recursive: true, force: true});
        }
    });
});
