import {EventEmitter} from 'node:events';
import {mkdtemp, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import {createPdfTextBatchWriter} from '@electron/features/search/pdfTextWorkerProtocol';
import type {IDesktopEngineLane, IDesktopEngineLaneReadyInfo} from '@electron/utils/desktopEngineHostClient';
import {
    DesktopEngineHostExitError,
    isBoundedDesktopEnginePlainData,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

const state = vi.hoisted(() => ({
    broker: null as TJobBrokerModule.JobBroker | null,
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
    onWorkerAfterPages: null as ((callIndex: number) => Promise<void> | void) | null,
    customLaneRun: null as ((lane: FakePdfTextLane, start: IDesktopEngineLaneStartDescriptor) => Promise<void> | void) | null,
}));

class FakePdfTextLane extends EventEmitter implements IDesktopEngineLane {
    static nextId = 1;
    readonly id = FakePdfTextLane.nextId++;
    readonly family = 'search' as const;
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

const {probePdfjsOcrPageBatches, setPdfTextLaneFactoryForTests, streamPdfjsPageTexts, streamPdfPageTexts} =
    await import('@electron/features/search/pdfPageTexts');
const {getAppTempDir} = await import('@electron/utils/appTempDir');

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
            ...(wd.op === undefined ? {} : {op: wd.op}),
            ...(wd.firstPage === undefined ? {} : {firstPage: wd.firstPage}),
            ...(wd.lastPage === undefined ? {} : {lastPage: wd.lastPage}),
            ...(wd.pageNumbers === undefined ? {} : {pageNumbers: [...wd.pageNumbers]}),
            ...(wd.maxPageBytes === undefined ? {} : {maxPageBytes: wd.maxPageBytes}),
            ...(wd.maxBatchBytes === undefined ? {} : {maxBatchBytes: wd.maxBatchBytes}),
            ...(wd.purpose === undefined ? {} : {purpose: wd.purpose}),
            ...(wd.outputPath === undefined ? {} : {outputPath: wd.outputPath}),
            ...(wd.maxResultBytes === undefined ? {} : {maxResultBytes: wd.maxResultBytes}),
            ...(start.resourceLimits === undefined ? {} : {resourceLimits: start.resourceLimits}),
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
                        : Array.from({length: lastPage - firstPage + 1}, (_, index) => firstPage + index);
                const writer = createPdfTextBatchWriter(wd.outputPath!, wd.maxResultBytes ?? 64 * 1024 * 1024);
                try {
                    for (const pageNumber of pages) {
                        if (options?.signal?.aborted || lane.exited) {
                            writer.abortAndCleanup();
                            return;
                        }
                        writer.writeRecord({
                            pageNumber,
                            text: state.pageTexts.get(pageNumber) ?? `page ${pageNumber}`,
                        });
                        lane.emit('message', {type: 'progress', pageNumber});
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
                            batchLimitReached: false,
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
    state.customLaneRun = null;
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

    it('routes extraction and OCR probe to hosted pdf-text lanes, consumes authorized result paths, and rejects forged path/length or host loss', async () => {
        // 1) Extraction consumes authorized path with 48/8 MiB limits.
        state.pageTexts.set(1, 'hosted extract ok');
        const extracted: Array<{pageNumber: number; text: string}> = [];
        for await (const page of streamPdfjsPageTexts('/fake/doc.pdf', {firstPage: 1, lastPage: 1}, undefined, {purpose: 'catalog'})) {
            extracted.push(page);
        }
        expect(extracted).toEqual([{pageNumber: 1, text: 'hosted extract ok'}]);
        expect(state.workerCalls[0]).toMatchObject({
            kind: 'pdf-text',
            op: 'extract-pages',
            resourceLimits: {maxOldGenerationSizeMb: 48, maxYoungGenerationSizeMb: 8},
        });

        // 2) Extraction rejects a forged resultPath and an out-of-bounds resultBytes.
        for (const mode of ['forged-path', 'out-of-bounds-length'] as const) {
            state.customLaneRun = (lane, start) => {
                const wd = start.workerData as {outputPath: string; maxResultBytes: number};
                const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                writer.writeRecord({pageNumber: 1, text: 'tampered'});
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
                    for await (const _page of streamPdfjsPageTexts('/fake/doc.pdf', {firstPage: 1, lastPage: 1}, undefined, {
                        purpose: 'catalog',
                    })) {
                        // Drain.
                    }
                })(),
            ).rejects.toMatchObject({code: 'DESKTOP_ENGINE_HOST_PROTOCOL'});
        }

        // 3) OCR probe selects hosted pdf-text lane, consumes authorized path, rejects forged path/length, and propagates host loss.
        state.customLaneRun = (lane, start) => {
            const wd = start.workerData as {outputPath: string; maxResultBytes: number};
            const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
            writer.writeRecord({kind: 'entry', pageNumber: 1, result: {status: 'available', text: 'probe hosted ok'}});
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
        const probeOk = await probePdfjsOcrPageBatches({
            pdfPath: '/fake/doc.pdf',
            batches: [{firstPage: 1, lastPage: 1}],
            timeoutMs: 5_000,
            maxOutputBytes: 1024,
            signal: new AbortController().signal,
            onWarning: (msg) => warnings.push(msg),
        });
        expect(warnings).toEqual([]);
        expect(probeOk.get(1)).toEqual({status: 'available', text: 'probe hosted ok'});
        expect(state.workerCalls.at(-1)).toMatchObject({kind: 'pdf-text', op: 'probe-ocr-batch'});

        for (const mode of ['forged-path', 'out-of-bounds-length'] as const) {
            state.customLaneRun = (lane, start) => {
                const wd = start.workerData as {outputPath: string; maxResultBytes: number};
                const writer = createPdfTextBatchWriter(wd.outputPath, wd.maxResultBytes);
                writer.writeRecord({kind: 'entry', pageNumber: 1, result: {status: 'available', text: 'probe'}});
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
                probePdfjsOcrPageBatches({
                    pdfPath: '/fake/doc.pdf',
                    batches: [{firstPage: 1, lastPage: 1}],
                    timeoutMs: 5_000,
                    maxOutputBytes: 1024,
                    signal: new AbortController().signal,
                    onWarning: () => undefined,
                }),
            ).rejects.toMatchObject({code: 'DESKTOP_ENGINE_HOST_PROTOCOL'});
        }

        // Typed host exit propagates as a failure rather than turning into empty or unavailable text.
        state.customLaneRun = (lane) => {
            const hostExit = new DesktopEngineHostExitError({
                family: 'search',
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
            probePdfjsOcrPageBatches({
                pdfPath: '/fake/doc.pdf',
                batches: [{firstPage: 1, lastPage: 1}],
                timeoutMs: 5_000,
                maxOutputBytes: 1024,
                signal: new AbortController().signal,
                onWarning: () => undefined,
            }),
        ).rejects.toMatchObject({code: 'DESKTOP_ENGINE_HOST_EXITED'});
    });
});
