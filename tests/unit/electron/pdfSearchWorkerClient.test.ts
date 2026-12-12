import { wasmJobTelemetryRing } from '@wasm-runtime/wasmJobTelemetry';
import { EventEmitter } from 'node:events';
import { existsSync, lstatSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TPdfSearchWorkerCommand } from '@electron/features/search/pdfSearchWorkerOps';
import {
    evictPdfSearchWorkerIndexCache,
    runPdfSearchWorkerCommand,
    setPdfSearchLaneFactoryForTests,
    shutdownPdfSearchWorkers,
} from '@electron/features/search/pdfSearchWorkerClient';
import { searchPdfPages } from '@electron/features/search/searchIndex';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { sweepStaleManagedScratchTempDirs } from '@electron/utils/managedScratchTemp';
import type {
    IDesktopEngineLane,
    IDesktopEngineLaneReadyInfo,
    IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import { isBoundedDesktopEnginePlainData, type IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';

type TPostedLaneMessage =
    | { id: number; command: TPdfSearchWorkerCommand }
    | { control: 'evict'; indexPath?: string }
    | { control: 'commitPending'; pendingCacheToken: string; indexPath: string; fileStamp?: unknown }
    | { control: 'discardPending'; pendingCacheToken?: string };

class FakeSearchLane extends EventEmitter implements IDesktopEngineLane {
    static nextId = 1;
    readonly id = FakeSearchLane.nextId++;
    readonly family = 'search' as const;
    readonly kind = 'pdf-search' as const;
    readonly posted: TPostedLaneMessage[] = [];
    terminateCalls = 0;
    exited = false;
    failure: Error | undefined;
    private readonly readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
    private readonly exitDeferred = Promise.withResolvers<number>();
    readonly start: IDesktopEngineLaneStartDescriptor;
    private readonly onPost: (lane: FakeSearchLane, message: TPostedLaneMessage) => void;
    private readonly onTerminate: (lane: FakeSearchLane) => Promise<number>;

    constructor(
        start: IDesktopEngineLaneStartDescriptor,
        onPost: (lane: FakeSearchLane, message: TPostedLaneMessage) => void,
        onTerminate: (lane: FakeSearchLane) => Promise<number>,
        readyPromise?: Promise<IDesktopEngineLaneReadyInfo>,
    ) {
        super();
        this.start = start;
        this.onPost = onPost;
        this.onTerminate = onTerminate;
        void this.readyDeferred.promise.catch(() => undefined);
        if (readyPromise) {
            readyPromise.then(
                (info) => this.readyDeferred.resolve(info),
                (error: unknown) => {
                    const err = error instanceof Error ? error : new Error(String(error));
                    this.failure ??= err;
                    this.readyDeferred.reject(err);
                },
            );
        } else {
            this.readyDeferred.resolve({});
        }
    }

    get ready(): Promise<IDesktopEngineLaneReadyInfo> {
        return this.readyDeferred.promise;
    }

    get exitProof(): Promise<number> {
        return this.exitDeferred.promise;
    }

    postMessage(message: unknown) {
        expect(isBoundedDesktopEnginePlainData(message)).toBe(true);
        const typed = message as TPostedLaneMessage;
        this.posted.push(typed);
        this.onPost(this, typed);
    }

    cancel() {
        // Not used by search pool.
    }

    markExited(code = 0) {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.exitDeferred.resolve(code);
        this.emit('exit', code);
    }

    terminate(): Promise<number> {
        this.terminateCalls += 1;
        return this.onTerminate(this);
    }
}

const mockState = {
    openReady: null as
        | ((
              callIndex: number,
              start: IDesktopEngineLaneStartDescriptor,
              options?: IOpenDesktopEngineLaneOptions,
          ) => Promise<IDesktopEngineLaneReadyInfo>)
        | null,
    onPost: null as ((lane: FakeSearchLane, message: TPostedLaneMessage) => void) | null,
    onTerminate: null as ((lane: FakeSearchLane) => Promise<number>) | null,
    lanes: [] as FakeSearchLane[],
    liveLanes: 0,
    peakLiveLanes: 0,
};

function makeStatCommand(indexPath: string): TPdfSearchWorkerCommand {
    return {
        op: 'stat',
        indexPath,
        documentRevision: 'rev-1',
    };
}

describe('pdfSearchWorkerClient hosted lane pool, deadlines, and staged index publication', () => {
    beforeEach(() => {
        FakeSearchLane.nextId = 1;
        mockState.lanes = [];
        mockState.liveLanes = 0;
        mockState.peakLiveLanes = 0;
        mockState.openReady = null;
        mockState.onPost = (lane, message) => {
            if ('control' in message) {
                return;
            }
            queueMicrotask(() => {
                lane.emit(
                    'message',
                    {
                        id: message.id,
                        ok: true,
                        data: {
                            echo: message.command.op === 'stat' ? message.command.indexPath : message.command.op,
                        },
                    },
                    { requestId: message.id },
                );
            });
        };
        mockState.onTerminate = (lane) => {
            if (!lane.exited) {
                mockState.liveLanes = Math.max(0, mockState.liveLanes - 1);
                lane.markExited(0);
            }
            return Promise.resolve(0);
        };
        setPdfSearchLaneFactoryForTests((start, options) => {
            expect(start.kind).toBe('pdf-search');
            expect(start.wasm?.role).toBe('search');
            expect(isBoundedDesktopEnginePlainData(start)).toBe(true);
            const callIndex = mockState.lanes.length;
            const readyPromise = mockState.openReady?.(callIndex, start, options);
            const lane = new FakeSearchLane(
                start,
                (activeLane, message) => mockState.onPost?.(activeLane, message),
                (activeLane) => mockState.onTerminate?.(activeLane) ?? Promise.resolve(0),
                readyPromise,
            );
            mockState.lanes.push(lane);
            mockState.liveLanes += 1;
            mockState.peakLiveLanes = Math.max(mockState.peakLiveLanes, mockState.liveLanes);
            return lane;
        });
    });

    afterEach(async () => {
        await shutdownPdfSearchWorkers();
        setPdfSearchLaneFactoryForTests(null);
        vi.useRealTimers();
    });

    it('ignores stale terminal telemetry and exposes only current Search data', async () => {
        wasmJobTelemetryRing.clear();
        mockState.onPost = (lane, message) => {
            if ('control' in message) {
                return;
            }
            const { id } = message;
            lane.emit(
                'message',
                {
                    id: id - 1,
                    ok: false,
                    error: 'stale',
                    telemetry: { phases: { executeMs: 999 }, trapped: true, trap: { functionIndex: 1, moduleOffset: 2 } },
                },
                { requestId: id - 1 },
            );
            lane.emit(
                'message',
                {
                    id,
                    ok: true,
                    data: { stale: true },
                    scope: 'search',
                    generation: 1,
                    peakLinearBytes: 65536,
                    retainedLinearBytes: 65536,
                    telemetry: { phases: { executeMs: 1.25 }, trap: null, payload: 'private' },
                },
                { requestId: id },
            );
        };

        await expect(runPdfSearchWorkerCommand(makeStatCommand('/tmp/pw02b-private.idx'))).resolves.toEqual({ stale: true });
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'search',
                host: 'desktop',
                outcome: 'ok',
                phases: { executeMs: 1.25, queueMs: expect.any(Number), releaseMs: expect.any(Number) },
                trap: null,
            },
        ]);
        expect(JSON.stringify(wasmJobTelemetryRing.snapshot())).not.toContain('private');
    });

    it('records cancellation before admission without starting a lane or running phases', async () => {
        wasmJobTelemetryRing.clear();
        const controller = new AbortController();
        controller.abort();
        await expect(runPdfSearchWorkerCommand(makeStatCommand('/tmp/canceled.idx'), controller.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(mockState.lanes).toHaveLength(0);
        expect(wasmJobTelemetryRing.snapshot()).toMatchObject([
            {
                engine: 'search',
                host: 'desktop',
                outcome: 'canceled',
                phases: {
                    queueMs: expect.any(Number),
                    compileReadyMs: null,
                    downloadMs: null,
                    instantiateMs: null,
                    executeMs: null,
                    releaseMs: null,
                },
                io: null,
                trap: null,
            },
        ]);
    });

    it('releases reserved startup slots when hosted lane startup fails or a cold request aborts', async () => {
        wasmJobTelemetryRing.clear();
        const firstGate = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
        const secondGate = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
        let openCalls = 0;
        let firstUnabortedGateAssigned = false;
        mockState.openReady = (_callIndex, _start, options) => {
            openCalls += 1;
            if (options?.signal === abortController.signal) {
                return secondGate.promise;
            }
            if (!firstUnabortedGateAssigned) {
                firstUnabortedGateAssigned = true;
                return firstGate.promise;
            }
            return Promise.resolve({});
        };

        const abortController = new AbortController();
        const first = runPdfSearchWorkerCommand(makeStatCommand('/tmp/fail.idx'));
        const second = runPdfSearchWorkerCommand(makeStatCommand('/tmp/abort.idx'), abortController.signal);
        const third = runPdfSearchWorkerCommand(makeStatCommand('/tmp/queued-1.idx'));
        const fourth = runPdfSearchWorkerCommand(makeStatCommand('/tmp/queued-2.idx'));

        await vi.waitFor(() => expect(openCalls).toBe(2));

        const abortError = new Error('aborted during startup');
        abortController.abort(abortError);
        firstGate.reject(new Error('wasm compile failed'));

        await expect(first).rejects.toThrow('wasm compile failed');
        await expect(second).rejects.toBe(abortError);
        expect(wasmJobTelemetryRing.snapshot()).toContainEqual(
            expect.objectContaining({
                outcome: 'startup-error',
                phases: expect.objectContaining({
                    compileReadyMs: expect.any(Number),
                    executeMs: null,
                    instantiateMs: null,
                    releaseMs: null,
                }),
                io: null,
            }),
        );
        await expect(Promise.all([third, fourth])).resolves.toEqual([{ echo: '/tmp/queued-1.idx' }, { echo: '/tmp/queued-2.idx' }]);
        expect(mockState.peakLiveLanes).toBeLessThanOrEqual(2);
    });

    it('commits staged index in main with cache handoff, and awaits lane exit before staged cleanup on shutdown', async () => {
        const tempDir = mkdtempSync(join(tmpdir(), 'evb-search-worker-shutdown-'));
        const terminateGate = Promise.withResolvers<number>();
        let createdStagedPath: string | null = null;
        try {
            const spoolPath = join(tempDir, 'pages.spool');
            writeFileSync(spoolPath, Buffer.from([1, 2, 3]));

            // 1) Normal staged index publication: worker writes stage only; main validates witness, renames, and posts commitPending.
            const publishedPath = join(tempDir, 'published.evb-search-index');
            mockState.onPost = (lane, message) => {
                if ('control' in message || message.command.op !== 'index') {
                    return;
                }
                const stagedPath = message.command.stagedIndexPath!;
                const pendingCacheToken = message.command.pendingCacheToken;
                expect(message.command.stageOnly).toBe(true);
                const payload = Buffer.from('EVBSIDX4-staged-bytes');
                writeFileSync(stagedPath, payload);
                const st = lstatSync(stagedPath, { bigint: true });
                queueMicrotask(() => {
                    lane.emit(
                        'message',
                        {
                            id: message.id,
                            ok: true,
                            data: {
                                staged: true,
                                coverage: {
                                    pageCount: 1,
                                    pagesScanned: 1,
                                    pagesWritten: 1,
                                    truncated: false,
                                    missingTextPageSample: [],
                                },
                                stagedIndexPath: stagedPath,
                                stageBytes: payload.byteLength,
                                stageIdentity: {
                                    dev: st.dev.toString(),
                                    ino: st.ino.toString(),
                                    size: st.size.toString(),
                                    mtimeNs: st.mtimeNs.toString(),
                                },
                                pendingCacheToken,
                            },
                        },
                        { requestId: message.id },
                    );
                });
            };

            const coverage = await runPdfSearchWorkerCommand({
                op: 'index',
                indexPath: publishedPath,
                documentRevision: 'rev-pub',
                maxPageTextBytes: 1024,
                maxTotalTextBytes: 4096,
                pagesSpool: { path: spoolPath, offset: 0, length: 3 },
            });
            expect(coverage).toMatchObject({ pagesWritten: 1 });
            expect(readFileSync(publishedPath, 'utf8')).toBe('EVBSIDX4-staged-bytes');
            expect(mockState.lanes[0]!.posted).toContainEqual(
                expect.objectContaining({
                    control: 'commitPending',
                    indexPath: publishedPath,
                }),
            );

            // 2) Shutdown while an index stage is active waits for exit proof before removing the stage file.
            mockState.onPost = (_lane, message) => {
                if (!('control' in message) && message.command.op === 'index') {
                    createdStagedPath = message.command.stagedIndexPath ?? null;
                    if (createdStagedPath) {
                        writeFileSync(createdStagedPath, Buffer.from('shutdown-partial'));
                    }
                }
            };
            mockState.onTerminate = (lane) =>
                terminateGate.promise.then((code) => {
                    if (!lane.exited) {
                        mockState.liveLanes = Math.max(0, mockState.liveLanes - 1);
                        lane.markExited(code);
                    }
                    return code;
                });

            const indexPath = join(tempDir, 'doc.evb-search-index');
            const activeIndex = runPdfSearchWorkerCommand({
                op: 'index',
                indexPath,
                documentRevision: 'rev-1',
                maxPageTextBytes: 1024,
                maxTotalTextBytes: 4096,
                pagesSpool: { path: spoolPath, offset: 0, length: 3 },
            });

            await vi.waitFor(() => {
                expect(createdStagedPath).not.toBeNull();
            });

            let shutdownSettled = false;
            const shutdownPromise = shutdownPdfSearchWorkers().then(() => {
                shutdownSettled = true;
            });
            await expect(activeIndex).rejects.toThrow('Search worker pool shut down');
            await Promise.resolve();
            expect(shutdownSettled).toBe(false);
            expect(existsSync(createdStagedPath!)).toBe(true);

            terminateGate.resolve(0);
            await shutdownPromise;
            expect(shutdownSettled).toBe(true);
            expect(existsSync(createdStagedPath!)).toBe(false);
        } finally {
            terminateGate.resolve(0);
            rmSync(tempDir, {
                force: true,
                recursive: true,
            });
        }
    });

    it('rejects a stale staged index commit atomically when eviction races destination publication (S3)', async () => {
        const tempDir = mkdtempSync(join(tmpdir(), 'evb-search-worker-s3-'));
        try {
            const spoolPath = join(tempDir, 'pages.spool');
            writeFileSync(spoolPath, Buffer.from([1, 2, 3]));
            const indexPath = join(tempDir, 'doc.evb-search-index');
            writeFileSync(indexPath, 'newer-revision-index-bytes');

            let stagedPathSeen: string | null = null;
            mockState.onPost = (lane, message) => {
                if ('control' in message || message.command.op !== 'index') {
                    return;
                }
                const stagedPath = message.command.stagedIndexPath!;
                stagedPathSeen = stagedPath;
                const payload = Buffer.from('stale-revision-index-bytes');
                writeFileSync(stagedPath, payload);
                const st = lstatSync(stagedPath, { bigint: true });
                lane.emit(
                    'message',
                    {
                        id: message.id,
                        ok: true,
                        data: {
                            staged: true,
                            coverage: {
                                pageCount: 1,
                                pagesScanned: 1,
                                pagesWritten: 1,
                                truncated: false,
                                missingTextPageSample: [],
                            },
                            stagedIndexPath: stagedPath,
                            stageBytes: payload.byteLength,
                            stageIdentity: {
                                dev: st.dev.toString(),
                                ino: st.ino.toString(),
                                size: st.size.toString(),
                                mtimeNs: st.mtimeNs.toString(),
                            },
                            pendingCacheToken: message.command.pendingCacheToken,
                        },
                    },
                    { requestId: message.id },
                );
                // Evict immediately while commitStagedIndex awaits readFileIdentity, before synchronous renameSync.
                evictPdfSearchWorkerIndexCache(indexPath);
            };

            await expect(
                runPdfSearchWorkerCommand({
                    op: 'index',
                    indexPath,
                    documentRevision: 'rev-stale',
                    maxPageTextBytes: 1024,
                    maxTotalTextBytes: 4096,
                    pagesSpool: { path: spoolPath, offset: 0, length: 3 },
                }),
            ).rejects.toThrow('Search index commit superseded by eviction');

            expect(readFileSync(indexPath, 'utf8')).toBe('newer-revision-index-bytes');
            await vi.waitFor(() => expect(existsSync(stagedPathSeen!)).toBe(false), { interval: 2 });
            expect(mockState.lanes[0]!.posted).toContainEqual(
                expect.objectContaining({
                    control: 'discardPending',
                }),
            );
            expect(mockState.lanes[0]!.posted).not.toContainEqual(
                expect.objectContaining({
                    control: 'commitPending',
                }),
            );
        } finally {
            rmSync(tempDir, { force: true, recursive: true });
        }
    });

    it('places search spools in managed scratch dirs swept on startup while retaining the reader-exit fence (S2)', async ({
        onTestFinished,
    }) => {
        // A zero-age sweep must only inspect this test's spools.
        const stateDir = mkdtempSync(join(tmpdir(), 'evb-search-state-'));
        vi.stubEnv('EVB_APP_STATE_DIR', stateDir);
        onTestFinished(() => {
            vi.unstubAllEnvs();
            rmSync(stateDir, { recursive: true, force: true });
        });

        const terminateGate = Promise.withResolvers<number>();
        let observedSpoolDir: string | null = null;
        mockState.onPost = (_lane, message) => {
            if (!('control' in message) && message.command.op === 'searchPages' && message.command.pagesSpool) {
                observedSpoolDir = dirname(message.command.pagesSpool.path);
            }
        };
        mockState.onTerminate = (lane) =>
            terminateGate.promise.then((code) => {
                if (!lane.exited) {
                    mockState.liveLanes = Math.max(0, mockState.liveLanes - 1);
                    lane.markExited(code);
                }
                return code;
            });

        const controller = new AbortController();
        const searchPromise = searchPdfPages(
            {
                indexPath: join(getAppTempDir(), 'dummy.evb-search-index'),
                documentRevision: 'rev-s2',
                readPages: async function* () {},
            },
            [{ pageNumber: 1, text: 'hello world' }],
            'hello',
            { matchCase: false, wholeWord: false, useRegex: false },
            { signal: controller.signal },
        );

        try {
            await vi.waitFor(() => expect(observedSpoolDir).not.toBeNull(), { interval: 2 });
            const spoolDir = observedSpoolDir!;
            expect(dirname(spoolDir)).toBe(getAppTempDir());
            expect(basename(spoolDir).startsWith('pdf-page-ops-')).toBe(true);
            const marker = JSON.parse(readFileSync(join(spoolDir, '.evb-managed-scratch.json'), 'utf8')) as {
                pid: number;
                prefix: string;
            };
            expect(marker).toMatchObject({ pid: process.pid, prefix: 'pdf-page-ops-' });

            // Abort keeps the spool dir alive until the worker lane exit proof settles.
            controller.abort();
            await expect(searchPromise).rejects.toMatchObject({ name: 'AbortError' });
            await Promise.resolve();
            expect(existsSync(spoolDir)).toBe(true);

            // The same sweep must remove a dead reader's spool and preserve the live one.
            const stale = mkdtempSync(join(getAppTempDir(), 'pdf-page-ops-'));
            writeFileSync(join(stale, '.evb-managed-scratch.json'), JSON.stringify({ ...marker, pid: 2_147_483_647 }));
            expect(await sweepStaleManagedScratchTempDirs(getAppTempDir(), 0)).toBe(1);
            expect(existsSync(stale)).toBe(false);
            expect(existsSync(spoolDir)).toBe(true);
        } finally {
            terminateGate.resolve(0);
        }
        await vi.waitFor(() => expect(existsSync(observedSpoolDir!)).toBe(false), { interval: 2 });
    });
});
