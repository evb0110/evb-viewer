import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { createPdfPageViewport } from 'evb-pdf-rs';
import { PDFDocument, rgb } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime } from '@electron/utils/processIdentity';

const TEST_TIMEOUT_MS = 120_000;
const TYPESET_PDF_PATH = join(import.meta.dirname, '../../../fixtures/optimize-typeset-photo.pdf');

interface IRecordedEngineProcess {
    pid: number;
    mode: string;
    startTime: string | null;
    startTimeReady: Promise<void>;
}

const state = vi.hoisted(() => ({
    appTempRoot: '',
    spawnedEngines: [] as IRecordedEngineProcess[],
    onEngineSpawned: null as ((entry: IRecordedEngineProcess) => void) | null,
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.appTempRoot,
}));

vi.mock('@electron/utils/nativeChildProcess', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/utils/nativeChildProcess')>();
    return {
        ...actual,
        spawnNativeChildProcess: (...args: Parameters<typeof actual.spawnNativeChildProcess>) => {
            const binaryName = basename(args[0])
                .toLowerCase()
                .replace(/\.exe$/u, '');
            const child = actual.spawnNativeChildProcess(...args);
            if (binaryName === 'evb-engine' && typeof child.pid === 'number' && child.pid > 0) {
                const pid = child.pid;
                const entry: IRecordedEngineProcess = {
                    pid,
                    mode: args[1][0] ?? 'unknown',
                    startTime: null,
                    startTimeReady: Promise.resolve(),
                };
                entry.startTimeReady = readProcessStartTime(pid)
                    .then((startTime) => {
                        entry.startTime = startTime;
                    })
                    .catch(() => undefined);
                state.spawnedEngines.push(entry);
                state.onEngineSpawned?.(entry);
            }
            return child;
        },
    };
});

const { runDesktopEngine, shutdownDesktopEngine } = await import('@electron/engine');

async function listEngineScratchEntries(dir: string) {
    const entries = await readdir(dir).catch(() => [] as string[]);
    return entries.filter((name) => name.startsWith('engine-'));
}

async function assertEnginesExited(entries: readonly IRecordedEngineProcess[]) {
    await Promise.all(entries.map((entry) => entry.startTimeReady));
    for (const entry of entries) {
        expect(entry.pid).not.toBe(process.pid);
        expect(await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)).toBe(false);
    }
}

describe('Electron engine process lifecycle', () => {
    let workRoot = '';
    let scratchDir = '';
    let pdfPath = '';

    beforeAll(async () => {
        workRoot = await mkdtemp(join(tmpdir(), 'evb-engine-lifecycle-'));
        scratchDir = join(workRoot, 'scratch');
        state.appTempRoot = join(workRoot, 'app-temp');
        pdfPath = join(workRoot, 'eight-pages.pdf');
        await Promise.all([mkdir(scratchDir), mkdir(state.appTempRoot)]);
        const pdf = await PDFDocument.create();
        for (let page = 0; page < 8; page += 1) {
            pdf.addPage([200, 100]).drawRectangle({ x: 0, y: 0, width: 200, height: 100, color: rgb(0.2, 0.4, 0.7) });
        }
        await writeFile(pdfPath, await pdf.save({ useObjectStreams: false }));
    }, TEST_TIMEOUT_MS);

    afterAll(async () => {
        await shutdownDesktopEngine();
        await rm(workRoot, { recursive: true, force: true });
    });

    it(
        'ends each child process and clears its scratch after success, cancellation and shutdown',
        async () => {
            // 1. One-shot 'run' job (image-export) exits its OS child immediately after resolving with zero leaked scratch.
            const oneShotStartIndex = state.spawnedEngines.length;
            const oneShotOut = join(scratchDir, 'one-shot.png');
            const oneShotRes = await runDesktopEngine(
                { kind: 'image-export', options: { source: 'pdf', format: 'png', pageNumbers: [1], desktop: true, print: true } },
                [pdfPath],
                { outputPath: oneShotOut },
            );
            expect(oneShotRes.output).toBe(oneShotOut);
            expect(existsSync(oneShotOut)).toBe(true);
            const oneShotEngines = state.spawnedEngines.slice(oneShotStartIndex);
            expect(oneShotEngines).toHaveLength(1);
            await assertEnginesExited(oneShotEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 2. Pre-aborted AbortSignal rejects immediately without spawning a child or writing output.
            const preAbortStartIndex = state.spawnedEngines.length;
            const preAborted = new AbortController();
            preAborted.abort(new DOMException('Pre-aborted raster request', 'AbortError'));
            const preAbortOut = join(scratchDir, 'pre-abort.png');
            await expect(
                runDesktopEngine(
                    { kind: 'image-export', options: { source: 'pdf', format: 'png', pageNumbers: [1], desktop: true, print: true } },
                    [pdfPath],
                    { outputPath: preAbortOut, signal: preAborted.signal },
                ),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(state.spawnedEngines.slice(preAbortStartIndex)).toHaveLength(0);
            expect(existsSync(preAbortOut)).toBe(false);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 3. Mid-flight AbortSignal cancellation during multi-page image-export via onProgress proves OS child exit & cleanup.
            const cancelExportStartIndex = state.spawnedEngines.length;
            const exportAbort = new AbortController();
            let cancelTriggered = false;
            let observedCompleted = 0;
            let observedTotal = 0;
            const cancelExportOut = join(scratchDir, 'cancel-export.jpg');
            await expect(
                runDesktopEngine(
                    { kind: 'image-export', options: { source: 'pdf', format: 'jpeg', desktop: true, print: true } },
                    [pdfPath],
                    {
                        outputPath: cancelExportOut,
                        signal: exportAbort.signal,
                        onProgress: (completed, total) => {
                            observedCompleted = Math.max(observedCompleted, completed);
                            observedTotal = Math.max(observedTotal, total);
                            if (completed >= 1 && !cancelTriggered) {
                                cancelTriggered = true;
                                exportAbort.abort(new DOMException('Canceled raster export mid-stream', 'AbortError'));
                            }
                        },
                    },
                ),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(cancelTriggered).toBe(true);
            expect(observedCompleted).toBeGreaterThanOrEqual(1);
            expect(observedTotal).toBe(8);
            expect(existsSync(cancelExportOut)).toBe(false);
            const cancelExportEngines = state.spawnedEngines.slice(cancelExportStartIndex);
            expect(cancelExportEngines).toHaveLength(1);
            await assertEnginesExited(cancelExportEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 4. Mid-flight AbortSignal cancellation during cold renderPageTile terminates OS child & engine recovers cleanly.
            await shutdownDesktopEngine();
            await assertEnginesExited(state.spawnedEngines);
            const cancelTileStartIndex = state.spawnedEngines.length;
            const tileAbort = new AbortController();
            const cancelTileOut = join(scratchDir, 'cancel-tile.rgba');
            state.onEngineSpawned = () => {
                state.onEngineSpawned = null;
                queueMicrotask(() => {
                    tileAbort.abort(new DOMException('Canceled tile render after spawn', 'AbortError'));
                });
            };
            try {
                await expect(
                    runDesktopEngine(
                        {
                            kind: 'pdf-operation',
                            options: {
                                operation: 'renderPageTile',
                                pages: [1],
                                payload: {
                                    width: 1275,
                                    height: 1650,
                                    opaque: true,
                                    matrix: createPdfPageViewport({ viewBox: [0, 0, 612, 792], userUnit: 1, scale: 150 / 72, rotation: 0 })
                                        .transform,
                                    slice: { intent: 'none' },
                                },
                            },
                        },
                        [TYPESET_PDF_PATH],
                        { outputPath: cancelTileOut, signal: tileAbort.signal },
                    ),
                ).rejects.toMatchObject({ name: 'AbortError' });
            } finally {
                state.onEngineSpawned = null;
            }
            expect(existsSync(cancelTileOut)).toBe(false);
            const cancelTileEngines = state.spawnedEngines.slice(cancelTileStartIndex);
            expect(cancelTileEngines).toHaveLength(1);
            await assertEnginesExited(cancelTileEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // Engine immediately recovers for the next operation.
            const recovered = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [pdfPath]);
            expect(recovered.report.pageCount).toBe(8);

            // 5. Full shutdown terminates every warm and one-shot OS child cleanly with zero leaked scratch.
            await shutdownDesktopEngine();
            await assertEnginesExited(state.spawnedEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);
        },
        TEST_TIMEOUT_MS,
    );
});
