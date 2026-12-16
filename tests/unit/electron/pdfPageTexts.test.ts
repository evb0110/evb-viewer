import { EventEmitter } from 'node:events';
import { mkdtemp, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import { createPdfTextBatchWriter } from '@electron/features/search/pdfTextWorkerProtocol';
import type { IDesktopEngineLane, IDesktopEngineLaneReadyInfo } from '@electron/utils/desktopEngineHostClient';
import {
    DesktopEngineHostExitError,
    isBoundedDesktopEnginePlainData,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({
    broker: null as TJobBrokerModule.JobBroker | null,
    brokerRequests: [] as TJobBrokerModule.IJobBrokerRequest[],
    pageCount: 1,
    onGetPageCount: null as (() => Promise<void> | void) | null,
    pageTexts: new Map<number, string>(),
    workerCalls: [] as Array<{
        kind: string;
        op?: string;
        firstPage?: number;
        lastPage?: number;
        pageNumbers?: number[];
        maxPageBytes?: number;
        maxBatchBytes?: number;
        purpose?: string;
        outputPath?: string;
        maxResultBytes?: number;
        resourceLimits?: IDesktopEngineLaneStartDescriptor['resourceLimits'];
    }>,
    onWorkerAfterPage: null as ((pageNumber: number, callIndex: number, signal?: AbortSignal) => Promise<void> | void) | null,
    onWorkerAfterPages: null as ((callIndex: number) => Promise<void> | void) | null,
    workerBatchLimitAfterPage: null as number | null,
    customLaneRun: null as ((lane: FakePdfTextLane, start: IDesktopEngineLaneStartDescriptor) => Promise<void> | void) | null,
    visibilitySessionOptions: [] as Array<{ reuseSession?: boolean | undefined }>,
    visibilityInspectCalls: [] as Array<readonly number[]>,
    visibilityInspectSignals: [] as Array<AbortSignal | undefined>,
    onVisibilityInspect: null as ((pageNumbers: readonly number[], callIndex: number, signal?: AbortSignal) => Promise<void> | void) | null,
    onVisibilityClose: null as (() => void) | null,
    visibilityPages: null as Map<
        number,
        {
            evbOcrLayer: true;
            paintedText: false;
            hiddenText: false;
            evbOcrLines: Array<{ text: string; words: [] }>;
        }
    > | null,
}));

class FakePdfTextLane extends EventEmitter implements IDesktopEngineLane {
    static nextId = 1;
    readonly id = FakePdfTextLane.nextId++;
    readonly family = 'page-ops' as const;
    readonly kind = 'pdf-text' as const;
    readonly ready: Promise<IDesktopEngineLaneReadyInfo>;
    readonly exitProof: Promise<number>;
    failure: Error | undefined;
    exited = false;
    private readonly exitDeferred = Promise.withResolvers<number>();

    constructor() {
        super();
        this.ready = Promise.resolve({});
        this.exitProof = this.exitDeferred.promise;
    }

    postMessage() {
        // Not used by one-shot pdf-text lanes.
    }

    cancel() {
        // Not used by one-shot pdf-text lanes.
    }

    emitExit(code = 0) {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.exitDeferred.resolve(code);
        this.emit('exit', code);
    }

    terminate(): Promise<number> {
        this.emitExit(0);
        return this.exitProof;
    }
}

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: {
            run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: () => Promise<T>) => {
                state.brokerRequests.push(request);
                return state.broker!.run(request, work);
            },
        },
    };
});

vi.mock('@electron/pdf/pdfPageCount', () => ({
    async getPdfPageCount(_pdfPath: string, options?: { signal?: AbortSignal }) {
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
    openPdfPageTextVisibilitySession: (options: { reuseSession?: boolean | undefined }) => {
        state.visibilitySessionOptions.push({ reuseSession: options.reuseSession });
        return {
            inspectPages: async (pageNumbers: readonly number[], signal?: AbortSignal) => {
                const callIndex = state.visibilityInspectCalls.length;
                state.visibilityInspectCalls.push([...pageNumbers]);
                state.visibilityInspectSignals.push(signal);
                await state.onVisibilityInspect?.(pageNumbers, callIndex, signal);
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
            close: async () => {
                state.onVisibilityClose?.();
            },
        };
    },
}));

const { probePdfOcrPageBatches, setPdfTextLaneFactoryForTests, streamPdfWorkerPageTexts, streamPdfPageTexts } =
    await import('@electron/features/search/pdfPageTexts');
const { getAppTempDir } = await import('@electron/utils/appTempDir');

function installDefaultPdfTextLaneFactory() {
    setPdfTextLaneFactoryForTests((start, options) => {
        expect(start.kind).toBe('pdf-text');
        expect(isBoundedDesktopEnginePlainData(start)).toBe(true);
        const wd = (start.workerData ?? {}) as {
            op?: string;
            firstPage?: number;
            lastPage?: number;
            pageNumbers?: number[];
            maxPageBytes?: number;
            maxBatchBytes?: number;
            purpose?: string;
            outputPath?: string;
            maxResultBytes?: number;
        };
        const callIndex = state.workerCalls.length;
        state.workerCalls.push({
            kind: start.kind,
            ...(wd.op === undefined ? {} : { op: wd.op }),
            ...(wd.firstPage === undefined ? {} : { firstPage: wd.firstPage }),
            ...(wd.lastPage === undefined ? {} : { lastPage: wd.lastPage }),
            ...(wd.pageNumbers === undefined ? {} : { pageNumbers: [...wd.pageNumbers] }),
            ...(wd.maxPageBytes === undefined ? {} : { maxPageBytes: wd.maxPageBytes }),
            ...(wd.maxBatchBytes === undefined ? {} : { maxBatchBytes: wd.maxBatchBytes }),
            ...(wd.purpose === undefined ? {} : { purpose: wd.purpose }),
            ...(wd.outputPath === undefined ? {} : { outputPath: wd.outputPath }),
            ...(wd.maxResultBytes === undefined ? {} : { maxResultBytes: wd.maxResultBytes }),
            ...(start.resourceLimits === undefined ? {} : { resourceLimits: start.resourceLimits }),
        });
        const lane = new FakePdfTextLane();
        if (state.customLaneRun) {
            const customRun = state.customLaneRun;
            queueMicrotask(() => {
                void customRun(lane, start);
            });
            return lane;
        }
        queueMicrotask(() => {
            void (async () => {
                if (options?.signal?.aborted || lane.exited) {
                    return;
                }
                const firstPage = wd.firstPage ?? 1;
                const lastPage = wd.lastPage ?? firstPage;
                const pages =
                    wd.pageNumbers && wd.pageNumbers.length > 0
                        ? wd.pageNumbers
                        : Array.from({ length: lastPage - firstPage + 1 }, (_, index) => firstPage + index);
                const writer = createPdfTextBatchWriter(wd.outputPath!, wd.maxResultBytes ?? 64 * 1024 * 1024);
                try {
                    let batchLimitReached = false;
                    let nextPage: number | undefined;
                    for (let index = 0; index < pages.length; index += 1) {
                        const pageNumber = pages[index]!;
                        if (options?.signal?.aborted || lane.exited) {
                            writer.abortAndCleanup();
                            return;
                        }
                        writer.writeRecord({
                            pageNumber,
                            text: state.pageTexts.get(pageNumber) ?? `page ${pageNumber}`,
                        });
                        lane.emit('message', {
                            type: 'progress',
                            pageNumber,
                            bytesWritten: writer.getBytesWritten(),
                        });
                        await state.onWorkerAfterPage?.(pageNumber, callIndex, options?.signal);
                        if (state.workerBatchLimitAfterPage !== null && pageNumber === state.workerBatchLimitAfterPage) {
                            const followingPage = pages[index + 1];
                            if (followingPage !== undefined) {
                                batchLimitReached = true;
                                nextPage = followingPage;
                                break;
                            }
                        }
                    }
                    await state.onWorkerAfterPages?.(callIndex);
                    if (options?.signal?.aborted || lane.exited) {
                        writer.abortAndCleanup();
                        return;
                    }
                    const witness = writer.closeAndWitness();
                    lane.emit('message', {
                        type: 'result',
                        ok: true,
                        data: {
                            resultPath: witness.resultPath,
                            resultBytes: witness.resultBytes,
                            resultIdentity: witness.resultIdentity,
                            recordCount: witness.recordCount,
                            batchLimitReached,
                            ...(nextPage === undefined ? {} : { nextPage }),
                        },
                    });
                } catch (error) {
                    writer.abortAndCleanup();
                    lane.emit('error', error instanceof Error ? error : new Error(String(error)));
                }
            })();
        });
        return lane;
    });
}

beforeEach(async () => {
    const { JobBroker } = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
    state.broker = new JobBroker({
        cpuTokens: 1,
        nativeProcesses: 2,
        estimatedResidentBytes: 512 * 1024 * 1024,
        ioWeight: 1,
    });
    state.brokerRequests = [];
    state.pageCount = 1;
    state.onGetPageCount = null;
    state.pageTexts = new Map();
    state.workerCalls = [];
    state.onWorkerAfterPage = null;
    state.onWorkerAfterPages = null;
    state.workerBatchLimitAfterPage = null;
    state.customLaneRun = null;
    state.visibilitySessionOptions = [];
    state.visibilityInspectCalls = [];
    state.visibilityInspectSignals = [];
    state.onVisibilityInspect = null;
    state.onVisibilityClose = null;
    state.visibilityPages = null;
    installDefaultPdfTextLaneFactory();
});

afterEach(() => {
    setPdfTextLaneFactoryForTests(null);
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
            // Witness failed before launching any text extraction lane.
            expect(state.workerCalls).toHaveLength(0);
        } finally {
            await rm(dir, { recursive: true, force: true });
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
            expect(collected).toEqual(Array.from({ length: 36 }, (_, idx) => idx + 1));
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
            const yieldedOnChange: Array<{ pageNumber: number; text: string }> = [];
            await expect(
                (async () => {
                    for await (const page of streamPdfPageTexts(pdfPath)) {
                        yieldedOnChange.push({ pageNumber: page.pageNumber, text: page.text });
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
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-2: runs a multi-window inspection group (260 pages) in a single lane with raised 96/8 MiB heap limits', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-sfs2-group-'));
        const pdfPath = join(dir, 'book260.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%book-260\n%%EOF\n');
            state.pageCount = 260;

            const collected: number[] = [];
            for await (const page of streamPdfPageTexts(pdfPath, { purpose: 'visible-search', visiblePageOnly: true })) {
                collected.push(page.pageNumber);
            }

            expect(collected).toHaveLength(260);
            expect(collected[0]).toBe(1);
            expect(collected.at(-1)).toBe(260);
            expect(state.workerCalls).toHaveLength(1);
            expect(state.workerCalls[0]).toMatchObject({
                kind: 'pdf-text',
                op: 'extract-pages',
                firstPage: 1,
                lastPage: 260,
                purpose: 'visible-search',
                resourceLimits: {
                    maxOldGenerationSizeMb: 96,
                    maxYoungGenerationSizeMb: 8,
                },
            });
            // <= 2 windows (<= 512 pages) inspects all pages in one group with session reuse enabled.
            expect(state.visibilitySessionOptions).toEqual([{ reuseSession: true }]);
            expect(state.visibilityInspectCalls).toHaveLength(1);
            expect(state.visibilityInspectCalls[0]).toHaveLength(260);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-3: yields validated pages and advances progress live before the lane posts its terminal result', async () => {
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
            const stream = streamPdfPageTexts(pdfPath, { purpose: 'visible-search', visiblePageOnly: true }, (pageNumber) =>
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
            expect(done).toEqual({ done: true, value: undefined });
            expect(workerFinished).toBe(true);
            expect(progressPages).toEqual([1, 2]);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-3: revalidates the source during decoded-only EVB OCR groups so mid-group replacement rejects before page 257', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-decoded-group-replace-'));
        const pdfPath = join(dir, 'decoded300.pdf');
        const replacementPath = join(dir, 'replacement.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%original-decoded\n%%EOF\n');
            await writeFile(replacementPath, '%PDF-1.4\n%replaced-decoded-longer\n%%EOF\n');
            state.pageCount = 300;
            state.visibilityPages = new Map(
                Array.from({ length: 300 }, (_, index) => {
                    const pageNumber = index + 1;
                    return [
                        pageNumber,
                        {
                            evbOcrLayer: true as const,
                            paintedText: false as const,
                            hiddenText: false as const,
                            evbOcrLines: [{ text: `ocr page ${pageNumber}`, words: [] as [] }],
                        },
                    ];
                }),
            );

            const yielded: number[] = [];
            let caught: unknown;
            try {
                for await (const page of streamPdfPageTexts(pdfPath, { purpose: 'catalog' })) {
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
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-3: rejects mid-stream source replacement before yielding an already-buffered PDF.js page', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-buffered-pdfjs-replace-'));
        const pdfPath = join(dir, 'buffered.pdf');
        const replacementPath = join(dir, 'buffered-v2.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%original-buffered\n%%EOF\n');
            await writeFile(replacementPath, '%PDF-1.4\n%replaced-buffered-longer\n%%EOF\n');
            state.pageCount = 3;
            state.pageTexts.set(1, 'v1 page 1');
            state.pageTexts.set(2, 'v1 page 2');
            state.pageTexts.set(3, 'v1 page 3');

            const workerDone = Promise.withResolvers<void>();
            state.onWorkerAfterPages = () => {
                workerDone.resolve();
            };

            const stream = streamPdfPageTexts(pdfPath, { purpose: 'visible-search', visiblePageOnly: true });
            const first = await stream.next();
            expect(first).toEqual({ done: false, value: { pageNumber: 1, text: 'v1 page 1' } });

            // Wait for the lane to finish writing and pumping pages 2 and 3 into the buffer.
            await workerDone.promise;
            // Replace the PDF while pages 2 and 3 are buffered ahead of the consumer.
            await rename(replacementPath, pdfPath);

            await expect(stream.next()).rejects.toThrow('PDF source changed during text extraction');
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-3: waits for queued bytes to drain before launching a continuation lane so undelivered text stays within maxBufferedBytes', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-backpressure-continuation-'));
        const pdfPath = join(dir, 'backpressure.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%backpressure\n%%EOF\n');
            for (let pageNumber = 1; pageNumber <= 8; pageNumber += 1) {
                state.pageTexts.set(pageNumber, String(pageNumber).repeat(8));
            }
            state.workerBatchLimitAfterPage = 4;

            const stream = streamPdfWorkerPageTexts(pdfPath, { firstPage: 1, lastPage: 8 }, undefined, {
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
            expect(p1).toEqual({ done: false, value: { pageNumber: 1, text: '11111111' } });
            await flushMicrotasks();
            // Continuation lane must NOT launch while 24 bytes remain buffered for a 32-byte batch cap.
            expect(state.workerCalls).toHaveLength(1);

            const p2 = await stream.next();
            const p3 = await stream.next();
            expect(p2.value?.pageNumber).toBe(2);
            expect(p3.value?.pageNumber).toBe(3);
            await flushMicrotasks();
            expect(state.workerCalls).toHaveLength(1);

            // Draining page 4 empties the 32-byte budget and allows continuation lane #2 to launch.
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
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-6: forwards priority user to mainJobBroker.run when passed and defaults to background', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-sfs6-priority-'));
        const pdfPath = join(dir, 'priority.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%priority\n%%EOF\n');
            state.pageCount = 1;
            state.pageTexts.set(1, 'priority text');

            for await (const _page of streamPdfPageTexts(pdfPath, { purpose: 'catalog' })) {
                // Drain default background priority.
            }
            for await (const _page of streamPdfPageTexts(pdfPath, { purpose: 'visible-search', visiblePageOnly: true, priority: 'user' })) {
                // Drain user priority.
            }

            expect(state.brokerRequests.map((request) => request.priority)).toEqual(['background', 'user']);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('SFS-7: inspects window 0 first for >2 windows (600 pages) and prefetches the next visibility group concurrently while extracting window 0', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-sfs7-prefetch-'));
        const pdfPath = join(dir, 'large600.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%large-600\n%%EOF\n');
            state.pageCount = 600;
            // Available (non-EVB) visibility keeps inspection active across groups.
            state.visibilityPages = new Map();

            const firstLaneStarted = Promise.withResolvers<void>();
            const releaseFirstLane = Promise.withResolvers<void>();
            const secondInspectStarted = Promise.withResolvers<void>();
            state.onVisibilityInspect = (_pages, callIndex) => {
                if (callIndex === 1) {
                    secondInspectStarted.resolve();
                }
            };
            state.onWorkerAfterPage = async (pageNumber, callIndex) => {
                if (callIndex === 0 && pageNumber === 1) {
                    firstLaneStarted.resolve();
                    await releaseFirstLane.promise;
                }
            };

            const stream = streamPdfPageTexts(pdfPath, { purpose: 'visible-search', visiblePageOnly: true });
            const first = await stream.next();
            expect(first.value?.pageNumber).toBe(1);
            await firstLaneStarted.promise;

            // While window 0 (pages 1..256) is still extracting, group 1 (pages 257..600) is ALREADY being prefetched!
            await secondInspectStarted.promise;
            expect(state.visibilitySessionOptions).toEqual([{ reuseSession: true }]);
            expect(state.visibilityInspectCalls).toHaveLength(2);
            expect(state.visibilityInspectCalls[0]).toHaveLength(256);
            expect(state.visibilityInspectCalls[0]?.[0]).toBe(1);
            expect(state.visibilityInspectCalls[0]?.at(-1)).toBe(256);
            expect(state.visibilityInspectCalls[1]).toHaveLength(344);
            expect(state.visibilityInspectCalls[1]?.[0]).toBe(257);
            expect(state.visibilityInspectCalls[1]?.at(-1)).toBe(600);
            expect(state.workerCalls).toHaveLength(1);
            expect(state.workerCalls[0]).toMatchObject({ firstPage: 1, lastPage: 256 });

            releaseFirstLane.resolve();
            let count = 1;
            let lastPageNumber = 1;
            for await (const page of stream) {
                count += 1;
                lastPageNumber = page.pageNumber;
            }
            expect(count).toBe(600);
            expect(lastPageNumber).toBe(600);
            // Total 2 lanes (window 0 = 1..256, group 1 = 257..600) and 2 inspections.
            expect(state.visibilityInspectCalls).toHaveLength(2);
            expect(state.workerCalls).toHaveLength(2);
            expect(state.workerCalls[1]).toMatchObject({ firstPage: 257, lastPage: 600 });
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('routes extraction and OCR probe to hosted pdf-text lanes, consumes authorized result paths, and rejects forged path/length or host loss', async () => {
        // 1) Extraction consumes authorized path with 96/8 MiB limits.
        state.pageTexts.set(1, 'hosted extract ok');
        const extracted: Array<{ pageNumber: number; text: string }> = [];
        for await (const page of streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 1 }, undefined, {
            purpose: 'catalog',
        })) {
            extracted.push(page);
        }
        expect(extracted).toEqual([{ pageNumber: 1, text: 'hosted extract ok' }]);
        expect(state.workerCalls[0]).toMatchObject({
            kind: 'pdf-text',
            op: 'extract-pages',
            resourceLimits: { maxOldGenerationSizeMb: 96, maxYoungGenerationSizeMb: 8 },
        });

        // 2) Extraction rejects a forged resultPath and an out-of-bounds resultBytes.
        for (const mode of ['forged-path', 'out-of-bounds-length'] as const) {
            state.customLaneRun = (lane, start) => {
                const wd = start.workerData as { outputPath: string; maxResultBytes: number };
                const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                writer.writeRecord({ pageNumber: 1, text: 'tampered' });
                const witness = writer.closeAndWitness();
                lane.emit('message', {
                    type: 'result',
                    ok: true,
                    data: {
                        resultPath: mode === 'forged-path' ? '/etc/passwd' : witness.resultPath,
                        resultBytes: mode === 'out-of-bounds-length' ? wd.maxResultBytes + 1 : witness.resultBytes,
                        resultIdentity: witness.resultIdentity,
                        recordCount: 1,
                        batchLimitReached: false,
                    },
                });
            };
            await expect(
                (async () => {
                    for await (const _page of streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 1 }, undefined, {
                        purpose: 'catalog',
                    })) {
                        // Drain.
                    }
                })(),
            ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_PROTOCOL' });
        }

        // 3) OCR probe selects hosted pdf-text lane, consumes authorized path, rejects forged path/length, and propagates host loss.
        state.customLaneRun = (lane, start) => {
            const wd = start.workerData as { outputPath: string; maxResultBytes: number };
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            writer.writeRecord({ kind: 'entry', pageNumber: 1, result: { status: 'available', text: 'probe hosted ok' } });
            const witness = writer.closeAndWitness();
            lane.emit('message', {
                type: 'result',
                ok: true,
                data: {
                    resultPath: witness.resultPath,
                    resultBytes: witness.resultBytes,
                    resultIdentity: witness.resultIdentity,
                    entryCount: 1,
                    warningCount: 0,
                },
            });
        };
        const warnings: string[] = [];
        const probeOk = await probePdfOcrPageBatches({
            pdfPath: '/fake/doc.pdf',
            batches: [{ firstPage: 1, lastPage: 1 }],
            timeoutMs: 5_000,
            maxOutputBytes: 1024,
            signal: new AbortController().signal,
            onWarning: (msg) => warnings.push(msg),
        });
        expect(warnings).toEqual([]);
        expect(probeOk.get(1)).toEqual({ status: 'available', text: 'probe hosted ok' });
        expect(state.workerCalls.at(-1)).toMatchObject({ kind: 'pdf-text', op: 'probe-ocr-batch' });

        for (const mode of ['forged-path', 'out-of-bounds-length'] as const) {
            state.customLaneRun = (lane, start) => {
                const wd = start.workerData as { outputPath: string; maxResultBytes: number };
                const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                writer.writeRecord({ kind: 'entry', pageNumber: 1, result: { status: 'available', text: 'probe' } });
                const witness = writer.closeAndWitness();
                lane.emit('message', {
                    type: 'result',
                    ok: true,
                    data: {
                        resultPath: mode === 'forged-path' ? '/tmp/forged-probe.bin' : witness.resultPath,
                        resultBytes: mode === 'out-of-bounds-length' ? wd.maxResultBytes + 1 : witness.resultBytes,
                        resultIdentity: witness.resultIdentity,
                        entryCount: 1,
                        warningCount: 0,
                    },
                });
            };
            await expect(
                probePdfOcrPageBatches({
                    pdfPath: '/fake/doc.pdf',
                    batches: [{ firstPage: 1, lastPage: 1 }],
                    timeoutMs: 5_000,
                    maxOutputBytes: 1024,
                    signal: new AbortController().signal,
                    onWarning: () => undefined,
                }),
            ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_PROTOCOL' });
        }

        // Typed host exit propagates as a failure rather than turning into empty or unavailable text.
        state.customLaneRun = (lane) => {
            const hostExit = new DesktopEngineHostExitError({
                family: 'page-ops',
                generation: 1,
                pid: 9999,
                exitCode: 137,
                lanes: 1,
            });
            lane.failure = hostExit;
            lane.emit('error', hostExit);
            lane.emitExit(137);
        };
        await expect(
            probePdfOcrPageBatches({
                pdfPath: '/fake/doc.pdf',
                batches: [{ firstPage: 1, lastPage: 1 }],
                timeoutMs: 5_000,
                maxOutputBytes: 1024,
                signal: new AbortController().signal,
                onWarning: () => undefined,
            }),
        ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_EXITED' });
    });

    it('holds overBudget markers until batch witness verification completes and rejects unverified or budget-violating lanes', async () => {
        // 1) Worker writes page 1 + overBudget page 2, posts progress for both, then exits with host error before witness.
        // A consumer that breaks immediately on `overBudget: true` must NOT observe `overBudget` before witness validation.
        const page2ProgressSent = Promise.withResolvers<void>();
        const releaseHostExit = Promise.withResolvers<void>();
        state.customLaneRun = async (lane, start) => {
            const wd = start.workerData as { outputPath: string; maxResultBytes: number };
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            writer.writeRecord({ pageNumber: 1, text: 'page 1 ok' });
            lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: writer.getBytesWritten() });
            writer.writeRecord({ pageNumber: 2, text: '', overBudget: true });
            lane.emit('message', { type: 'progress', pageNumber: 2, bytesWritten: writer.getBytesWritten() });
            page2ProgressSent.resolve();
            await releaseHostExit.promise;
            writer.abortAndCleanup();
            const hostExit = new DesktopEngineHostExitError({
                family: 'page-ops',
                generation: 1,
                pid: 4242,
                exitCode: 137,
                lanes: 1,
            });
            lane.failure = hostExit;
            lane.emit('error', hostExit);
            lane.emitExit(137);
        };

        const stream = streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 2 }, undefined, {
            purpose: 'visible-search',
            maxPageBytes: 64,
            maxTotalTextBytes: 128,
        });
        const first = await stream.next();
        expect(first).toEqual({ done: false, value: { pageNumber: 1, text: 'page 1 ok' } });
        await page2ProgressSent.promise;
        releaseHostExit.resolve();
        await expect(stream.next()).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_EXITED' });

        // 2) When the lane DOES return a valid witness, the deferred `overBudget: true` marker is emitted after finish().
        state.customLaneRun = (lane, start) => {
            const wd = start.workerData as { outputPath: string; maxResultBytes: number };
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            writer.writeRecord({ pageNumber: 1, text: 'page 1 ok' });
            lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: writer.getBytesWritten() });
            writer.writeRecord({ pageNumber: 2, text: '', overBudget: true });
            lane.emit('message', { type: 'progress', pageNumber: 2, bytesWritten: writer.getBytesWritten() });
            const witness = writer.closeAndWitness();
            lane.emit('message', {
                type: 'result',
                ok: true,
                data: {
                    resultPath: witness.resultPath,
                    resultBytes: witness.resultBytes,
                    resultIdentity: witness.resultIdentity,
                    recordCount: witness.recordCount,
                    batchLimitReached: false,
                },
            });
        };
        const verified: Array<{ pageNumber: number; text: string; overBudget?: true }> = [];
        for await (const page of streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 2 }, undefined, {
            purpose: 'visible-search',
            maxPageBytes: 64,
            maxTotalTextBytes: 128,
        })) {
            verified.push(page);
        }
        expect(verified).toEqual([
            { pageNumber: 1, text: 'page 1 ok' },
            { pageNumber: 2, text: '', overBudget: true },
        ]);

        // 3) A misbehaving lane that emits normal text exceeding maxTotalTextBytes is rejected with a protocol error.
        state.customLaneRun = (lane, start) => {
            const wd = start.workerData as { outputPath: string; maxResultBytes: number };
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            writer.writeRecord({ pageNumber: 1, text: 'a'.repeat(10) });
            lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: writer.getBytesWritten() });
            writer.writeRecord({ pageNumber: 2, text: 'b'.repeat(10) });
            lane.emit('message', { type: 'progress', pageNumber: 2, bytesWritten: writer.getBytesWritten() });
            const witness = writer.closeAndWitness();
            lane.emit('message', {
                type: 'result',
                ok: true,
                data: {
                    resultPath: witness.resultPath,
                    resultBytes: witness.resultBytes,
                    resultIdentity: witness.resultIdentity,
                    recordCount: witness.recordCount,
                    batchLimitReached: false,
                },
            });
        };
        await expect(
            (async () => {
                for await (const _page of streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 2 }, undefined, {
                    purpose: 'visible-search',
                    maxPageBytes: 64,
                    maxTotalTextBytes: 15,
                })) {
                    // Drain.
                }
            })(),
        ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_PROTOCOL' });
    });

    it('unblocks a pump waiting on a paused consumer when host loss occurs so broker lease and reader settle immediately', async () => {
        const page1Pulled = Promise.withResolvers<void>();
        const pumpStartedPage2 = Promise.withResolvers<void>();
        const pumpStartedPage3 = Promise.withResolvers<void>();
        let assertSourceCalls = 0;

        state.customLaneRun = async (lane, start) => {
            const wd = start.workerData as { outputPath: string; maxResultBytes: number };
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            // Page 1 is pulled immediately by the consumer.
            writer.writeRecord({ pageNumber: 1, text: '1'.repeat(16) });
            lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: writer.getBytesWritten() });
            await page1Pulled.promise;

            // Consumer is now paused. Page 2 fills 16 of 32 buffered bytes.
            writer.writeRecord({ pageNumber: 2, text: '2'.repeat(16) });
            lane.emit('message', { type: 'progress', pageNumber: 2, bytesWritten: writer.getBytesWritten() });
            await pumpStartedPage2.promise;

            // Page 3 is 48 bytes (individually permitted, exceeds remaining 16 bytes),
            // so once readUpTo finishes reading page 3 the pump blocks in waitForDrain(48, batchSignal).
            writer.writeRecord({ pageNumber: 3, text: '3'.repeat(48) });
            lane.emit('message', { type: 'progress', pageNumber: 3, bytesWritten: writer.getBytesWritten() });
            await pumpStartedPage3.promise;
            // Let the libuv file read for page 3 complete so the pump is parked inside waitForDrain.
            await readdir(tmpdir());
            await readdir(tmpdir());

            writer.abortAndCleanup();
            const hostExit = new DesktopEngineHostExitError({
                family: 'page-ops',
                generation: 1,
                pid: 5152,
                exitCode: 137,
                lanes: 1,
            });
            lane.failure = hostExit;
            lane.emit('error', hostExit);
            lane.emitExit(137);
        };

        const pausedStream = streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 3 }, undefined, {
            purpose: 'visible-search',
            maxPageBytes: 128,
            maxBatchBytes: 32,
            maxBufferedBytes: 32,
            assertSource: async () => {
                assertSourceCalls += 1;
                // Call 1 = pre-lane, Call 2 = page 1 pump, Call 3 = page 2 pump, Call 4 = page 3 pump.
                if (assertSourceCalls === 3) {
                    pumpStartedPage2.resolve();
                } else if (assertSourceCalls === 4) {
                    pumpStartedPage3.resolve();
                }
            },
        });
        const p1 = await pausedStream.next();
        expect(p1).toEqual({ done: false, value: { pageNumber: 1, text: '1'.repeat(16) } });
        page1Pulled.resolve();

        // A second broker job needing the single cpuToken must acquire immediately once host loss occurs,
        // without the paused consumer ever pulling page 2.
        const brokerAcquired = await state.broker!.run(
            {
                ownerId: 'probe',
                kind: 'pdf-text',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 1024, nativeProcesses: 0, ioWeight: 1 },
            },
            async () => 'acquired',
        );
        expect(brokerAcquired).toBe('acquired');

        // Draining the remaining queued page then surfaces the original host error.
        const p2 = await pausedStream.next();
        expect(p2).toEqual({ done: false, value: { pageNumber: 2, text: '2'.repeat(16) } });
        await expect(pausedStream.next()).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_EXITED' });
    });

    it('aborts in-flight visibility prefetch before closing the session when extraction fails', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-sfs7-prefetch-abort-'));
        const pdfPath = join(dir, 'fail600.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%fail-600\n%%EOF\n');
            state.pageCount = 600;
            state.visibilityPages = new Map();

            const prefetchStarted = Promise.withResolvers<void>();
            const neverFinishPrefetch = Promise.withResolvers<void>();
            let prefetchAbortedBeforeClose: boolean | null = null;
            state.onVisibilityInspect = async (_pages, callIndex, signal) => {
                if (callIndex === 1) {
                    prefetchStarted.resolve();
                    await new Promise<void>((resolve) => {
                        if (signal?.aborted) {
                            resolve();
                            return;
                        }
                        signal?.addEventListener('abort', () => resolve(), { once: true });
                        void neverFinishPrefetch.promise.then(resolve);
                    });
                }
            };
            state.onVisibilityClose = () => {
                prefetchAbortedBeforeClose = state.visibilityInspectSignals[1]?.aborted ?? false;
            };
            state.customLaneRun = async (lane) => {
                await prefetchStarted.promise;
                const hostExit = new DesktopEngineHostExitError({
                    family: 'page-ops',
                    generation: 1,
                    pid: 6060,
                    exitCode: 137,
                    lanes: 1,
                });
                lane.failure = hostExit;
                lane.emit('error', hostExit);
                lane.emitExit(137);
            };

            await expect(
                (async () => {
                    for await (const _page of streamPdfPageTexts(pdfPath, { purpose: 'visible-search', visiblePageOnly: true })) {
                        // Drain.
                    }
                })(),
            ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_EXITED' });

            expect(state.visibilityInspectSignals[1]?.aborted).toBe(true);
            expect(prefetchAbortedBeforeClose).toBe(true);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('rejects decreasing, out-of-bounds, and contradictory progress bytesWritten claims even when the final file witness is valid', async () => {
        for (const mode of ['decreasing', 'out-of-bounds', 'exceeds-terminal-length'] as const) {
            state.customLaneRun = (lane, start) => {
                const wd = start.workerData as { outputPath: string; maxResultBytes: number };
                const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                writer.writeRecord({ pageNumber: 1, text: 'page 1' });
                const bytes1 = writer.getBytesWritten();
                writer.writeRecord({ pageNumber: 2, text: 'page 2' });
                const bytes2 = writer.getBytesWritten();
                const witness = writer.closeAndWitness();

                if (mode === 'decreasing') {
                    lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: bytes2 });
                    lane.emit('message', { type: 'progress', pageNumber: 2, bytesWritten: bytes1 });
                } else if (mode === 'out-of-bounds') {
                    lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: wd.maxResultBytes + 1 });
                } else {
                    lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: bytes2 + 64 });
                }

                lane.emit('message', {
                    type: 'result',
                    ok: true,
                    data: {
                        resultPath: witness.resultPath,
                        resultBytes: witness.resultBytes,
                        resultIdentity: witness.resultIdentity,
                        recordCount: witness.recordCount,
                        batchLimitReached: false,
                    },
                });
            };

            await expect(
                (async () => {
                    for await (const _page of streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 2 }, undefined, {
                        purpose: 'catalog',
                    })) {
                        // Drain.
                    }
                })(),
            ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_PROTOCOL' });
        }
    });

    it('stops after verifying the active lane when an interleaved decoded page crosses maxTotalTextBytes without opening future continuation lanes', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-interleaved-budget-stop-'));
        const pdfPath = join(dir, 'mixed.pdf');
        try {
            await writeFile(pdfPath, '%PDF-1.4\n%mixed\n%%EOF\n');
            state.pageCount = 5;
            // Page 2 is decoded EVB OCR (12 bytes), pages 1, 3, 4, 5 are PDF.js (6 bytes each).
            // Lane 1 yields pages 1 and 3 and requests continuation at page 4.
            // With maxTotalTextBytes = 15, page 1 (6 bytes) fits, then interleaved decoded page 2 (+12 = 18 > 15)
            // triggers deferred overBudget: lane 1 must finish witness verification, and lane 2 (pages 4..5) must NOT open.
            state.visibilityPages = new Map([
                [
                    2,
                    {
                        evbOcrLayer: true as const,
                        paintedText: false as const,
                        hiddenText: false as const,
                        evbOcrLines: [{ text: 'decoded12345', words: [] as [] }],
                    },
                ],
            ]);
            state.pageTexts.set(1, 'page 1');
            state.pageTexts.set(3, 'page 3');
            state.pageTexts.set(4, 'page 4');
            state.pageTexts.set(5, 'page 5');
            state.workerBatchLimitAfterPage = 3;

            const collected: Array<{ pageNumber: number; text: string; overBudget?: true }> = [];
            for await (const page of streamPdfPageTexts(pdfPath, { purpose: 'catalog', maxTotalTextBytes: 15 })) {
                collected.push(page);
            }

            expect(collected).toEqual([
                { pageNumber: 1, text: 'page 1' },
                { pageNumber: 2, text: '', overBudget: true },
            ]);
            expect(state.workerCalls).toHaveLength(1);
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('releases the broker lease immediately when an invalid or contradictory terminal reply arrives while a consumer is paused', async () => {
        for (const mode of ['malformed-result', 'contradictory-result-bytes'] as const) {
            const page1Pulled = Promise.withResolvers<void>();
            const pumpStartedPage2 = Promise.withResolvers<void>();
            const pumpStartedPage3 = Promise.withResolvers<void>();
            let assertSourceCalls = 0;

            state.customLaneRun = async (lane, start) => {
                const wd = start.workerData as { outputPath: string; maxResultBytes: number };
                const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                writer.writeRecord({ pageNumber: 1, text: '1'.repeat(16) });
                lane.emit('message', { type: 'progress', pageNumber: 1, bytesWritten: writer.getBytesWritten() });
                await page1Pulled.promise;

                writer.writeRecord({ pageNumber: 2, text: '2'.repeat(16) });
                const bytes2 = writer.getBytesWritten();
                lane.emit('message', { type: 'progress', pageNumber: 2, bytesWritten: bytes2 });
                await pumpStartedPage2.promise;

                writer.writeRecord({ pageNumber: 3, text: '3'.repeat(48) });
                const bytes3 = writer.getBytesWritten();
                lane.emit('message', { type: 'progress', pageNumber: 3, bytesWritten: bytes3 });
                await pumpStartedPage3.promise;
                await readdir(tmpdir());
                await readdir(tmpdir());

                const witness = writer.closeAndWitness();
                if (mode === 'malformed-result') {
                    lane.emit('message', { type: 'result', ok: true, data: { invalid: true } });
                } else {
                    lane.emit('message', {
                        type: 'result',
                        ok: true,
                        data: {
                            resultPath: witness.resultPath,
                            resultBytes: bytes2,
                            resultIdentity: witness.resultIdentity,
                            recordCount: 2,
                            batchLimitReached: false,
                        },
                    });
                }
            };

            const stream = streamPdfWorkerPageTexts('/fake/doc.pdf', { firstPage: 1, lastPage: 3 }, undefined, {
                purpose: 'visible-search',
                maxPageBytes: 128,
                maxBatchBytes: 32,
                maxBufferedBytes: 32,
                assertSource: async () => {
                    assertSourceCalls += 1;
                    if (assertSourceCalls === 3) {
                        pumpStartedPage2.resolve();
                    } else if (assertSourceCalls === 4) {
                        pumpStartedPage3.resolve();
                    }
                },
            });

            const p1 = await stream.next();
            expect(p1).toEqual({ done: false, value: { pageNumber: 1, text: '1'.repeat(16) } });
            page1Pulled.resolve();

            const brokerAcquired = await state.broker!.run(
                {
                    ownerId: `probe-${mode}`,
                    kind: 'pdf-text',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: { cpuTokens: 1, estimatedResidentBytes: 1024, nativeProcesses: 0, ioWeight: 1 },
                },
                async () => 'acquired',
            );
            expect(brokerAcquired).toBe('acquired');

            const p2 = await stream.next();
            expect(p2).toEqual({ done: false, value: { pageNumber: 2, text: '2'.repeat(16) } });
            if (mode === 'malformed-result') {
                await expect(stream.next()).rejects.toThrow('PDF text worker returned an invalid payload');
            } else {
                await expect(stream.next()).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_PROTOCOL' });
            }
        }
    });
});
