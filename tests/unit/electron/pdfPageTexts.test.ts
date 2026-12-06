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
    }>,
    onWorkerAfterPages: null as ((callIndex: number) => Promise<void> | void) | null,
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

const {streamPdfPageTexts} = await import('@electron/features/search/pdfPageTexts');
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
});
