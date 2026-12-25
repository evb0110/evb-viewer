import { readFile, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import { measureDesktopCases, summarize, type IRunRecord } from '@scripts/diagnostics/desktopBaseline';
import type { TPilotLane } from '@scripts/diagnostics/desktopBaselinePilot';
import {
    evaluateCycles,
    evaluateTeardown,
    measureDesktopCycles,
    TEARDOWN_WARMUP_MAX_BYTES,
} from '@scripts/diagnostics/desktopBaselineCycles';
import { parseKwinGeometryLog, resolveKwinCaptureOrigin } from '@scripts/diagnostics/desktopBaselineNativeCapture';
import type { IAppSession } from '@scripts/diagnostics/desktopBaselineSession';
import * as memory from '@scripts/diagnostics/processTreeMemory';
import * as captures from '@scripts/diagnostics/pageCaptureMatch';

afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
});

const linux = process.platform === 'linux' && process.arch === 'x64';

describe('M07 measurement controls', () => {
    it.skipIf(!linux)('runs the four workloads and keeps failed observations in their slots', async () => {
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
        const makeSession = async (path: string | null): Promise<IAppSession> => {
            const id = path ? basename(path).slice(0, 3) : 'P01';
            const index = launches.filter((launch) => launch === id).length;
            launches.push(id);
            if (id === 'P04' && index === 2) {
                throw new Error('launch control');
            }
            const start = Date.now();
            const shellTimes = [999, 120, 240, 300, 480, 500];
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
                waitForFirstPageSignal: async () => start + 100,
                waitForPageReady: async (page) => Date.now() + page,
                waitForViewSettled: async () => Date.now(),
                pageCount: async () => 80,
                capturePage: async (page) => ({
                    png: Uint8Array.of(id === 'P04' && index === 3 ? 2 : page),
                    pageFraction: { top: 0, left: 0, bottom: 1, right: 1 },
                }),
                startVisualTrace: async () => {},
                pauseVisualTrace: async () => Date.now(),
                resumeVisualTrace: async () => Date.now(),
                stopVisualTrace: async () => [trace(0, [1]), trace(140, [])],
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
        const pilot = measureDesktopCases({
            outDir: out,
            target: { platform: 'linux', display: 'x11', renderer: 'lavapipe' },
            app: { name: 'evb-viewer-next', launch: makeSession },
        });
        await vi.runAllTimersAsync();
        const { runs, summary, invalid } = await pilot;
        expect(summary.map(({ caseId }) => caseId)).toEqual(['P01', 'P02', 'P04', 'P05']);
        expect(runs).toHaveLength(24);
        const metric = (id: string, key: string) => summary.find((entry) => entry.caseId === id)?.metrics.find((item) => item.key === key);
        // The warm-up's 999 ms never enters a median.
        expect(metric('P01', 'firstSignalMs')).toMatchObject({ median: 300, values: [120, 240, 300, 480, 500] });
        expect(metric('P02', 'longestBlankOrStaleMs')).toMatchObject({ median: 140 });
        expect(metric('P04', 'busyPeakMiB')?.values[1]).toBeNull();
        expect(metric('P05', 'slowestJumpMs')).toMatchObject({ median: 80 });
        expect(invalid).toEqual([
            { caseId: 'P04', run: 2, warmup: false, reason: 'launch: launch control' },
            { caseId: 'P04', run: 3, warmup: false, reason: 'First page not confirmed' },
            { caseId: 'P04', run: 4, warmup: false, reason: 'Unconfirmed software renderer' },
        ]);
        const table = await readFile(join(out, 'linux-x64-x11-lavapipe', 'summary.md'), 'utf8');
        expect(table).toContain('| P05 | Process start to app signal (ms) | 100 | 100, 100, 100, 100, 100 |');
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
        const makeSubMsSession = async (): Promise<IAppSession> => ({
            rootPid: 1,
            processStartEpochMs: fakeNow,
            clockOffsetMs: 0,
            waitForShellSignal: async () => fakeNow + 10,
            waitForFirstPageSignal: async () => fakeNow + 20,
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
        const originalSetTimeout = globalThis.setTimeout;
        vi.spyOn(globalThis, 'setTimeout').mockImplementation(((fn: (...args: unknown[]) => void) =>
            originalSetTimeout(fn, 0)) as typeof setTimeout);
        const { invalid } = await measureDesktopCases({
            outDir: out,
            target,
            app: { name: 'evb-viewer-next', launch: makeSubMsSession },
            caseIds: ['P05'],
        });
        expect(invalid).toEqual([]);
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

    it('preserves native graphics adapter and software flag in case summaries', () => {
        const makeRecord = (run: number, adapter: string, software: boolean): IRunRecord => ({
            app: 'evb-viewer-next',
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
            environment: { displayServer: 'windows', backend: 'd3d11', adapter, software },
        });

        const summary = summarize([makeRecord(1, 'Intel UHD Graphics 630', false), makeRecord(2, 'Microsoft Basic Render Driver', true)]);
        expect(summary[0]?.nativeGraphics).toEqual([
            { backend: 'd3d11', adapter: 'Intel UHD Graphics 630', software: false },
            { backend: 'd3d11', adapter: 'Microsoft Basic Render Driver', software: true },
        ]);
    });
});
