import { readFile, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import { pairedHasFailure, runDesktopPilot, summarize, type IRunRecord } from '@scripts/diagnostics/desktopBaseline';
import { comparePilotPairs, METRICS, type TPilotLane } from '@scripts/diagnostics/desktopBaselinePilot';
import {
    evaluateCycles,
    evaluateTeardown,
    measureDesktopCycles,
    TEARDOWN_WARMUP_MAX_BYTES,
} from '@scripts/diagnostics/desktopBaselineCycles';
import { parseKwinGeometryLog, resolveKwinCaptureOrigin } from '@scripts/diagnostics/desktopBaselineNativeCapture';
import { electronAppUnderTest } from '@scripts/diagnostics/desktopBaselineElectronApp';
import type { IAppSession } from '@scripts/diagnostics/desktopBaselineTypes';
import * as memory from '@scripts/diagnostics/processTreeMemory';
import * as captures from '@scripts/diagnostics/pageCaptureMatch';

vi.mock('@scripts/diagnostics/desktopBaselineElectronApp', () => ({
    electronAppUnderTest: { name: 'electron', launch: vi.fn() },
}));

afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
});

const linux = process.platform === 'linux' && process.arch === 'x64';

describe('M07 measurement controls', () => {
    it.skipIf(!linux)('runs the same four workloads in pairs and keeps missing and failed observations in their slots', async () => {
        const out = await createTestTemporaryDirectory('evb-pilot-');
        vi.useFakeTimers();
        vi.spyOn(console, 'log').mockImplementation(() => {});
        vi.spyOn(memory, 'sampleProcessTreeMemory').mockImplementation(async () => ({
            atEpochMs: Date.now(),
            bytes: 1024 * 1024,
            privateCommitBytes: null,
            pids: [1],
        }));
        vi.spyOn(captures, 'matchCaptureToEnginePage').mockImplementation(async ({ page, capture }) => ({
            page,
            pass: capture.png[0] === page,
            score: capture.png[0] === page ? 1 : 0,
            neighbourScores: [],
        }));
        const launches: string[] = [];
        const makeSession =
            (native: boolean) =>
            async (path: string | null): Promise<IAppSession> => {
                const id = path ? basename(path).slice(0, 3) : 'P01';
                const key = `${id}-${native ? 'E' : 'A'}`;
                const index = launches.filter((launch) => launch === key).length;
                launches.push(key);
                if (native && id === 'P04' && index === 2) {
                    throw new Error('launch control');
                }
                const start = Date.now();
                const shellTimes = native ? [999, 120, 240, 300, 480, 500] : [1, 100, 200, 300, 400, 500];
                const trace = (ms: number, stale: number[]) => ({
                    atEpochMs: start + ms,
                    scroll: { top: ms, left: ms },
                    visible: [1],
                    blank: [],
                    stale,
                });
                return {
                    rootPid: 1,
                    processStartEpochMs: start,
                    clockOffsetMs: 0,
                    waitForShellSignal: async () => start + shellTimes[index]!,
                    waitForFirstPageSignal: async () => (!native && id === 'P05' ? null : start + 100),
                    waitForPageReady: async (page) => Date.now() + page,
                    waitForViewSettled: async () => Date.now(),
                    pageCount: async () => 80,
                    capturePage: async (page) => ({
                        png: Uint8Array.of(native && id === 'P04' && index === 3 ? 2 : page),
                        pageFraction: { top: 0, left: 0, bottom: 1, right: 1 },
                    }),
                    startVisualTrace: async () => {},
                    pauseVisualTrace: async () => Date.now(),
                    resumeVisualTrace: async () => Date.now(),
                    stopVisualTrace: async () => [trace(0, native ? [1] : []), trace(140, [])],
                    wheel: async () => {},
                    setZoom: async () => {},
                    fitWidth: async () => {},
                    goToPage: async () => {},
                    describe: async () => ({
                        displayServer: 'x11',
                        backend: 'vulkan',
                        adapter: 'llvmpipe',
                        software: id !== 'P04' || index !== 4,
                    }),
                    stop: async () => {},
                };
            };
        vi.mocked(electronAppUnderTest.launch).mockImplementation(makeSession(false));
        const pilot = runDesktopPilot(
            out,
            { platform: 'linux', display: 'x11', renderer: 'lavapipe' },
            {
                name: 'evb-viewer-next',
                launch: makeSession(true),
            },
        );
        await vi.runAllTimersAsync();
        const cases = await pilot;
        expect(cases.map(({ caseId }) => caseId)).toEqual(['P01', 'P02', 'P04', 'P05']);
        expect(launches).toHaveLength(48);
        expect(launches.slice(0, 6)).toEqual(['P01-A', 'P01-E', 'P01-A', 'P01-E', 'P01-E', 'P01-A']);
        const metric = (id: string, key: string) => cases.find((entry) => entry.caseId === id)?.metrics.find((item) => item.key === key);
        expect(metric('P01', 'firstSignalMs')).toMatchObject({ aMedian: 300, eMedian: 300, pairedRatio: 1.2, status: 'investigate' });
        expect(metric('P02', 'longestBlankOrStaleMs')).toMatchObject({
            aMedian: 0,
            eMedian: 140,
            pairedRatio: null,
            status: 'investigate',
        });
        expect(metric('P04', 'busyPeakMiB')).toMatchObject({ matched: 2, status: 'incomplete' });
        expect(cases.find(({ caseId }) => caseId === 'P04')?.failures).toMatchObject([
            { run: 2, reason: 'launch: launch control' },
            { run: 3, reason: 'First page not confirmed' },
            { run: 4, reason: 'Unconfirmed software renderer' },
        ]);
        expect(metric('P04', 'busyPeakMiB')?.raw[1]).toMatchObject({ run: 2, a: 1, e: null, valid: false });
        expect(metric('P05', 'firstSignalMs')).toMatchObject({ aMedian: null, eMedian: 100, matched: 0, status: 'incomplete' });
        const table = await readFile(join(out, 'linux-x64-x11-lavapipe', 'paired.md'), 'utf8');
        expect(table).toContain(
            '| P05 | Process start to app signal (ms) | - (-, -, -, -, -) | 100 (100, 100, 100, 100, 100) | 0/5 | - | incomplete |',
        );
        expect(metric('P05', 'slowestJumpMs')).toMatchObject({ aMedian: 80, eMedian: 80, matched: 5 });
    });

    it('compares the medians of quiescent cycles 2–4 and 8–10, with a strict 10% threshold and an independent ledger check', () => {
        const samples = Array.from({ length: 10 }, (_, index) => ({
            mark: { cycle: index + 1, t: index, ledger: { empty: true, cpu: 0, gpu: 0, leases: 0 } },
            memory: { bytes: index < 5 ? 100 : 110, atEpochMs: index, privateCommitBytes: null, pids: [1] },
        }));
        expect(evaluateCycles(samples)).toEqual({ growthPercent: 10, retainedCycles: [], investigate: false });
        // One low sample, like the Windows cycle-3 dip, moves neither median.
        samples[2]!.memory.bytes = 80;
        samples[9]!.memory.bytes = 130;
        expect(evaluateCycles(samples)).toMatchObject({ growthPercent: 10, investigate: false });
        samples[8]!.memory.bytes = 111;
        expect(evaluateCycles(samples).investigate).toBe(true);
        samples[2]!.memory.bytes = 100;
        samples[8]!.memory.bytes = 110;
        samples[9]!.memory.bytes = 110;
        samples[4]!.mark.ledger.leases++;
        expect(evaluateCycles(samples)).toMatchObject({ retainedCycles: [5], investigate: true });
        expect(() => evaluateCycles(samples.slice(1))).toThrow('ten ordered');
    });

    it('judges second-window teardown after warmup by after-close growth and late-cycle kept fraction', () => {
        const sample = (phase: 'idle' | 'open' | 'closed', cycle: number, bytes: number) => ({
            mark: { phase, cycle, t: 0, ...(phase === 'closed' ? { windows: 1 } : {}) },
            memory: { bytes, atEpochMs: 0, privateCommitBytes: null, pids: [1] },
        });
        // One-time warmup can settle on cycle 1 or cycle 2 (glibc M_MMAP_THRESHOLD):
        // idle=100, closed(1)=100, closed(2)=125, closed(3..7)=120 (median 2..4 = 120),
        // open(8..10)=160, closed(8..10)=130 -> keptFraction = (130 - 120) / (160 - 120) = 0.25.
        const samples = [
            sample('idle', 0, 100),
            sample('open', 1, 140),
            sample('closed', 1, 100),
            sample('open', 2, 160),
            sample('closed', 2, 125),
            ...Array.from({ length: 5 }, (_, index) => [sample('open', index + 3, 160), sample('closed', index + 3, 120)]).flat(),
            ...Array.from({ length: 3 }, (_, index) => [sample('open', index + 8, 160), sample('closed', index + 8, 130)]).flat(),
        ];
        expect(evaluateTeardown(samples)).toMatchObject({
            idleBytes: 100,
            warmupBaselineBytes: 120,
            warmupDeltaBytes: 20,
            keptFraction: 0.25,
            investigate: false,
        });
        // One single-cycle PSS step on cycle 10 does not move the cycles 8-10 median.
        samples[20]!.memory.bytes = 190;
        expect(evaluateTeardown(samples)).toMatchObject({ keptFraction: 0.25, investigate: false });
        // Sustained retention across late cycles (8-10) over 50% of open delta flags investigation.
        samples[16]!.memory.bytes = 141;
        samples[18]!.memory.bytes = 141;
        samples[20]!.memory.bytes = 141;
        expect(evaluateTeardown(samples).keptFraction).toBeCloseTo(0.525);
        expect(evaluateTeardown(samples).investigate).toBe(true);
        samples[16]!.memory.bytes = 130;
        samples[18]!.memory.bytes = 130;
        samples[20]!.memory.bytes = 130;
        samples[4]!.mark.windows = 2;
        expect(() => evaluateTeardown(samples)).toThrow('one window left');
        samples[4]!.mark.windows = 1;
        expect(() => evaluateTeardown([...samples.slice(0, 3), ...samples.slice(4)])).toThrow('ordered');
    });

    it('flags a large one-time retention after cycle 1 even when later cycles stay flat', () => {
        const MiB = 1024 * 1024;
        const sample = (phase: 'idle' | 'open' | 'closed', cycle: number, bytes: number) => ({
            mark: { phase, cycle, t: 0, ...(phase === 'closed' ? { windows: 1 } : {}) },
            memory: { bytes, atEpochMs: 0, privateCommitBytes: null, pids: [1] },
        });
        const buildFlatAfterCycle1 = (keptAfterCycle1Bytes: number) => {
            const idle = 100 * MiB;
            const closed = idle + keptAfterCycle1Bytes;
            const open = closed + 10 * MiB;
            return [
                sample('idle', 0, idle),
                ...Array.from({ length: 10 }, (_, index) => [sample('open', index + 1, open), sample('closed', index + 1, closed)]).flat(),
            ];
        };
        // Exactly at the warmup cap (16 MiB) stays green when flat.
        expect(evaluateTeardown(buildFlatAfterCycle1(TEARDOWN_WARMUP_MAX_BYTES))).toMatchObject({
            warmupDeltaBytes: TEARDOWN_WARMUP_MAX_BYTES,
            maxWarmupDeltaBytes: TEARDOWN_WARMUP_MAX_BYTES,
            growthPercent: 0,
            keptFraction: 0,
            investigate: false,
        });
        // Retaining an extra window (~40 MiB) on cycle 1 and staying flat must still fail.
        expect(evaluateTeardown(buildFlatAfterCycle1(40 * MiB))).toMatchObject({
            warmupDeltaBytes: 40 * MiB,
            maxWarmupDeltaBytes: TEARDOWN_WARMUP_MAX_BYTES,
            growthPercent: 0,
            keptFraction: 0,
            investigate: true,
        });
    });

    it('requires a painted second page, a fresh surviving frame and exactly the outstanding pool charges', () => {
        const sample = (phase: 'idle' | 'open' | 'closed', cycle: number) => {
            const windows = phase === 'open' ? 2 : 1;
            const readers = Array.from({ length: windows }, () => ({
                frames: 1 + 2 * cycle + Number(phase === 'closed'),
                ledger: {
                    empty: false,
                    cpu: 12,
                    gpu: 8,
                    leases: 2,
                    windows,
                    share: 100 / windows,
                    pool: [12 * windows, 8 * windows] satisfies [number, number],
                },
            }));
            return {
                mark: { phase, cycle, t: 0, windows, readers },
                memory: { bytes: 100 * windows, atEpochMs: 0, privateCommitBytes: null, pids: [1] },
            };
        };
        const samples = [
            sample('idle', 0),
            ...Array.from({ length: 10 }, (_, i) => [sample('open', i + 1), sample('closed', i + 1)]).flat(),
        ];
        expect(evaluateTeardown(samples, true)).toMatchObject({ investigate: false, retainedPoolCycles: [] });
        const surviving = samples[2]!.mark.readers[0]!;
        surviving.ledger.pool[1] += 8;
        expect(evaluateTeardown(samples, true)).toMatchObject({ investigate: true, retainedPoolCycles: [1] });
        surviving.ledger.pool[1] -= 8;
        surviving.frames--;
        expect(() => evaluateTeardown(samples, true)).toThrow('Missing painted reader at closed 1');
        surviving.frames++;
        samples[1]!.mark.readers[1]!.ledger.gpu = 0;
        expect(() => evaluateTeardown(samples, true)).toThrow('Missing painted reader at open 1');
    });

    it.skipIf(!linux)('samples real Linux PSS only while the console control holds a quiet M05 mark', async () => {
        const directory = await createTestTemporaryDirectory('evb-cycle-');
        const binary = join(directory, 'cycle-control.cjs');
        // This headless log producer waits for each sample before advancing. No app or renderer is involved.
        await writeFile(
            binary,
            `#!/usr/bin/env node
const fs = require('node:fs');
const [flag, log, mode, count] = process.argv.slice(2);
if (flag !== '--log' || mode !== '--cycles' || count !== '10') process.exit(2);
const output = require('node:path').join(require('node:path').dirname(log), 'samples.json');
const emit = (event) => fs.appendFileSync(log, JSON.stringify(event) + '\\n');
const ledger = { empty: true, cpu: 0, gpu: 0, leases: 0 };
const timeout = setTimeout(() => process.exit(3), 10000);
let cycle = 0;
const timer = setInterval(() => {
    if (cycle && (!fs.existsSync(output) || JSON.parse(fs.readFileSync(output)).samples.length !== cycle)) return;
    if (cycle === 10) {
        clearInterval(timer);
        clearTimeout(timeout);
        emit({event:'script-done', ledger});
    } else {
        emit({event:'cycle', cycle:++cycle, t:performance.now(), ledger});
    }
}, 20);
`,
            { mode: 0o700 },
        );
        const result = await measureDesktopCycles(binary, join(directory, 'P02.pdf'), directory);
        expect(result.retainedCycles).toEqual([]);
        expect(Number.isFinite(result.growthPercent)).toBe(true);
    });

    it('compares capture and jump windows on the same sub-millisecond clock without false Date.now truncation overlaps', async () => {
        const target: TPilotLane =
            process.platform === 'linux'
                ? { platform: 'linux', display: 'x11', renderer: 'default' }
                : process.platform === 'win32'
                  ? { platform: 'win32', finalBatch: true }
                  : { platform: 'darwin' };
        const displayServer = target.platform === 'linux' ? target.display : target.platform === 'win32' ? 'windows' : 'macos';
        const out = await createTestTemporaryDirectory('evb-subms-');
        vi.spyOn(console, 'log').mockImplementation(() => {});
        // Force a real wall-clock millisecond where Date.now() truncates a fractional epoch downward
        // (simulating paintEpochMs = X.75 ms followed immediately by capture start at X.85 ms).
        const baseMs = 1_797_817_500_467;
        let fakeNow = baseMs + 0.2;
        vi.spyOn(Date, 'now').mockImplementation(() => Math.floor(fakeNow));
        vi.spyOn(performance, 'timeOrigin', 'get').mockReturnValue(baseMs);
        vi.spyOn(performance, 'now').mockImplementation(() => fakeNow - baseMs);
        vi.spyOn(memory, 'sampleProcessTreeMemory').mockImplementation(async () => ({
            atEpochMs: fakeNow,
            bytes: 1024 * 1024,
            privateCommitBytes: null,
            pids: [1],
        }));
        vi.spyOn(captures, 'matchCaptureToEnginePage').mockImplementation(async ({ page }) => ({
            page,
            pass: true,
            score: 1,
            neighbourScores: [],
        }));
        const makeSubMsSession = (native: boolean) => async (): Promise<IAppSession> => ({
            rootPid: 1,
            processStartEpochMs: fakeNow,
            clockOffsetMs: 0,
            waitForShellSignal: async () => fakeNow + 10,
            waitForFirstPageSignal: async () => (native ? fakeNow + 20 : null),
            waitForPageReady: async () => {
                // Paint completed at X.75 ms; capture starts immediately at X.85 ms (same integer ms).
                fakeNow = Math.floor(fakeNow) + 10.75;
                const readyAt = fakeNow;
                fakeNow += 0.1;
                return readyAt;
            },
            waitForViewSettled: async () => fakeNow,
            pageCount: async () => 80,
            capturePage: async (page) => {
                fakeNow += 50;
                return {
                    png: Uint8Array.of(page),
                    pageFraction: { top: 0, left: 0, bottom: 1, right: 1 },
                };
            },
            startVisualTrace: async () => {},
            pauseVisualTrace: async () => fakeNow,
            resumeVisualTrace: async () => fakeNow,
            stopVisualTrace: async () => [
                { atEpochMs: baseMs + 1, scroll: { top: 0, left: 0 }, visible: [1], blank: [], stale: [] },
                { atEpochMs: baseMs + 2, scroll: { top: 0, left: 0 }, visible: [1], blank: [], stale: [] },
            ],
            wheel: async () => {},
            setZoom: async () => {},
            fitWidth: async () => {},
            goToPage: async () => {
                fakeNow += 10;
            },
            describe: async () => ({
                displayServer,
                backend: 'metal',
                adapter: 'Apple Paravirtual device',
                software: false,
            }),
            stop: async () => {},
        });
        vi.mocked(electronAppUnderTest.launch).mockImplementation(makeSubMsSession(false));
        const originalSetTimeout = globalThis.setTimeout;
        vi.spyOn(globalThis, 'setTimeout').mockImplementation(((fn: (...args: unknown[]) => void) =>
            originalSetTimeout(fn, 0)) as typeof setTimeout);
        const results = await runDesktopPilot(out, target, { name: 'evb-viewer-next', launch: makeSubMsSession(true) }, ['P05']);
        expect(results[0]!.failures).toEqual([]);
        expect(pairedHasFailure(results)).toBe(false);
    });

    it('treats P05 Electron firstSignalMs as N/A only for that one-sided case and fails on any other incomplete metric', () => {
        const fullMetric = (
            key: 'firstSignalMs' | 'slowestJumpMs',
            status: 'within-screen' | 'incomplete',
            eValues: Array<number | null> = [1, 1, 1, 1, 1],
        ) => ({
            key,
            label: METRICS[key].label,
            raw: eValues.map((e, i) => ({ run: i + 1, a: key === 'firstSignalMs' ? null : 1, e, valid: false, ratio: null })),
            aMedian: key === 'firstSignalMs' ? null : 1,
            eMedian: eValues.every((e) => e !== null) ? 1 : null,
            matched: status === 'within-screen' ? 5 : 0,
            pairedRatio: null,
            status,
        });
        const p05Ok = {
            caseId: 'P05' as const,
            attempts: 5,
            failures: [],
            metrics: [fullMetric('firstSignalMs', 'incomplete'), fullMetric('slowestJumpMs', 'within-screen')],
        };
        expect(pairedHasFailure([p05Ok])).toBe(false);
        // Missing even one native P05 startup sample must still fail.
        expect(
            pairedHasFailure([
                {
                    ...p05Ok,
                    metrics: [fullMetric('firstSignalMs', 'incomplete', [1, 1, null, 1, 1]), fullMetric('slowestJumpMs', 'within-screen')],
                },
            ]),
        ).toBe(true);
        // Any other incomplete metric on P05 or another case must still fail.
        expect(
            pairedHasFailure([
                {
                    ...p05Ok,
                    metrics: [fullMetric('firstSignalMs', 'incomplete'), fullMetric('slowestJumpMs', 'incomplete')],
                },
            ]),
        ).toBe(true);
        expect(
            pairedHasFailure([
                {
                    caseId: 'P02' as const,
                    attempts: 5,
                    failures: [],
                    metrics: [fullMetric('firstSignalMs', 'incomplete')],
                },
            ]),
        ).toBe(true);
        // Any run failure must still fail.
        expect(
            pairedHasFailure([
                {
                    ...p05Ok,
                    failures: [{ app: 'evb-viewer-next', run: 5, warmup: false, reason: 'Capture isolation not confirmed' }],
                },
            ]),
        ).toBe(true);
    });

    it('resolves KWin capture origin from buffer geometry under client-side decorations and rejects mismatched extents', () => {
        const tag = 'm07-geom-123-1';
        const log = [
            'unrelated kwin line',
            `js: ${tag} {"frame":{"x":40,"y":40,"width":1000,"height":800},"client":{"x":20,"y":20,"width":1040,"height":840},"buffer":{"x":20,"y":20,"width":1040,"height":840}}`,
            `js: ${tag} end`,
        ].join('\n');
        const csd = parseKwinGeometryLog(log, tag);
        expect(csd).not.toBeNull();
        expect(resolveKwinCaptureOrigin(csd!, [2080, 1680], 2, { width: 3840, height: 2160 })).toEqual({ x: 40, y: 40 });

        // Server-side decorated window where frame == client == buffer at KWIN_ORIGIN (40, 40).
        const ssd = {
            frame: { x: 40, y: 40, width: 1000, height: 800 },
            client: { x: 40, y: 40, width: 1000, height: 800 },
            buffer: { x: 40, y: 40, width: 1000, height: 800 },
        };
        expect(resolveKwinCaptureOrigin(ssd, [2000, 1600], 2, { width: 3840, height: 2160 })).toEqual({ x: 80, y: 80 });

        // Incomplete journal output returns null so the caller retries.
        expect(parseKwinGeometryLog(`js: ${tag} {"frame":{}}`, tag)).toBeNull();

        // Mismatched geometry extent fails explicitly instead of silently cropping an offset region.
        expect(() => resolveKwinCaptureOrigin(csd!, [1600, 1200], 2, { width: 3840, height: 2160 })).toThrow(
            'KWin window geometry does not match painted frame',
        );
        // Out-of-bounds screen origin still fails.
        expect(() => resolveKwinCaptureOrigin(csd!, [2080, 1680], 2, { width: 2000, height: 1600 })).toThrow(
            'Placed window lies outside the screen capture',
        );
    });

    it('preserves native graphics adapter and software flag in paired and single case summaries', () => {
        const makeRecord = (app: 'electron' | 'evb-viewer-next', run: number, adapter: string, software: boolean): IRunRecord => ({
            app,
            lane: 'windows-11-x64',
            caseId: 'P02',
            run,
            warmup: false,
            startedAt: '2026-12-21T00:00:00.000Z',
            fixture: null,
            clock: null,
            captureWindows: [],
            failure: null,
            firstSignal: { name: 'first-content', epochMs: 120, msFromProcessStart: 120 },
            memory: {
                method: 'test',
                firstContent: { atEpochMs: 1, bytes: 100 * 1024 * 1024, privateCommitBytes: null, pids: [1] },
                busyPeak: { atEpochMs: 2, bytes: 140 * 1024 * 1024, privateCommitBytes: null, pids: [1] },
                busySampleCount: 5,
                settled45s: { atEpochMs: 3, bytes: 90 * 1024 * 1024, privateCommitBytes: null, pids: [1] },
            },
            firstPageMatch: { page: 1, pass: true, score: 1, neighbourScores: [] },
            jumps: [],
            blankOrStale: {
                sampleCount: 10,
                traceMs: 1000,
                longestMs: 0,
                longestAtMs: null,
                longestBlankOnlyMs: 0,
                unrecovered: false,
                scrollRange: { top: 400, left: 0 },
            },
            measurementOverlap: { busySamples: 0, traceSamples: 0, jumpWindows: 0 },
            environment:
                app === 'evb-viewer-next'
                    ? { displayServer: 'windows', backend: 'd3d11', adapter, software }
                    : { displayServer: 'windows' },
        });

        const hardwarePairs = Array.from({ length: 5 }, (_, index) => ({
            baseline: makeRecord('electron', index + 1, 'Intel UHD Graphics 630', false),
            candidate: makeRecord('evb-viewer-next', index + 1, 'Intel UHD Graphics 630', false),
        }));
        const paired = comparePilotPairs(hardwarePairs, { platform: 'win32', finalBatch: true });
        expect(paired.failures).toEqual([]);
        expect(paired.nativeGraphics).toEqual([{ backend: 'd3d11', adapter: 'Intel UHD Graphics 630', software: false }]);

        const single = summarize([makeRecord('evb-viewer-next', 1, 'Microsoft Basic Render Driver', true)]);
        expect(single[0]?.nativeGraphics).toEqual([{ backend: 'd3d11', adapter: 'Microsoft Basic Render Driver', software: true }]);
    });
});
