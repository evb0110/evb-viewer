/**
 * M01 desktop baseline harness (docs/gpui-migration.md, sections 6 and 14.1).
 *
 * Launches the application under test with a case document, waits for the
 * app's own first-correct-page signal, confirms it against an engine render,
 * replays the case's fixed input script and samples process-tree memory. Five
 * warm runs per case follow one discarded warm-up launch (D20, W11).
 *
 *   pnpm diag:desktop-baseline --out DIR [--app electron] [--cases P01,P02,P04,P05] [--runs 5] [--warmup 1]
 *   pnpm diag:desktop-baseline --installers --out DIR
 *   pnpm diag:desktop-baseline --app evb-viewer-next --cycles --binary PATH --out DIR
 *   pnpm diag:desktop-baseline --app evb-viewer-next --teardown --binary PATH --out DIR
 *   pnpm diag:desktop-baseline --app evb-viewer-next --reader-teardown --binary PATH --out DIR
 *
 *   pnpm diag:desktop-baseline --app evb-viewer-next --binary PATH --cases P01,P02,P04 --runs 1 --warmup 0 --out DIR
 *   pnpm diag:desktop-baseline --app evb-viewer-next --binary PATH --paired [--renderer default|lavapipe|llvmpipe] --out DIR
 *
 * Native measurement runs on Linux x64 (X11 or Wayland, whichever the
 * session names), Windows 11 x64 and macOS arm64, with EVB_ENGINE_PATH
 * pointing at the same engine that lives beside the native executable.
 *
 * Fixtures are located by the size and SHA-256 that appendix C pins, so no
 * document name appears here. Raw runs and summaries go to DIR/<lane>/.
 */
import { createHash } from 'node:crypto';
import { execFile, execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { arch, cpus, loadavg, release, totalmem } from 'node:os';
import { extname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseArgs, promisify } from 'node:util';
import { delay } from 'es-toolkit/promise';
import * as v from 'valibot';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { assertNever } from '@contracts/assertNever';
import { projectRoot } from '@scripts/lib/projectRoot';
import { electronAppUnderTest } from '@scripts/diagnostics/desktopBaselineElectronApp';
import type { IAppSession, IAppUnderTest, IVisualSample } from '@scripts/diagnostics/desktopBaselineTypes';
import { matchCaptureToEnginePage, type IPageMatchResult } from '@scripts/diagnostics/pageCaptureMatch';
import {
    memoryMethodForPlatform,
    nowEpochMs,
    sampleProcessTreeMemory,
    type IProcessTreeMemorySample,
} from '@scripts/diagnostics/processTreeMemory';
import { nativeAppUnderTest } from '@scripts/diagnostics/desktopBaselineNativeApp';
import { measureDesktopCycles, measureDesktopTeardown } from '@scripts/diagnostics/desktopBaselineCycles';
import {
    collectNativeGraphics,
    comparePilotPairs,
    currentPilotLane,
    invalidObservation,
    formatPilotTable,
    pilotLane,
    median,
    METRICS,
    mib,
    P05_JUMPS,
    WARM_RUNS,
    type TPilotLane,
} from '@scripts/diagnostics/desktopBaselinePilot';

const execFileAsync = promisify(execFile);

const CASE_IDS = ['P01', 'P02', 'P04', 'P05'] as const;
type TCaseId = (typeof CASE_IDS)[number];

interface ICaseFixture {
    bytes: number;
    sha256: string;
}

/** Appendix C pins: exact tracked blobs at BASE. */
const CASE_FIXTURES = {
    P01: null,
    P02: { bytes: 1_115_445, sha256: '9ff191ef66b863760e6fe95c45971cca20818b2da89175d32a415ed008d3017b' },
    P04: { bytes: 382_426, sha256: 'e5d9403113c708f88b97953ee39ceab8e74dea7ee5f874eb3226b42f81cb5ebc' },
    P05: { bytes: 1_635_789, sha256: '3b6921b03219be852b4785beabf622bf37be2156c079e00351fdbf0e81bcd763' },
} as const satisfies Readonly<Record<TCaseId, ICaseFixture | null>>;

const LAUNCH_TIMEOUT_MS = 90_000;
const PAGE_TIMEOUT_MS = 30_000;
const SETTLE_TIMEOUT_MS = 15_000;
const IDLE_AFTER_INPUT_MS = 45_000;
const BUSY_SAMPLE_INTERVAL_MS = 250;

export interface IRunRecord {
    caseId: TCaseId;
    app: string;
    lane: string;
    run: number;
    warmup: boolean;
    startedAt: string;
    fixture: ICaseFixture | null;
    environment: Record<string, unknown>;
    clock: { processStartEpochMs: number; rendererClockOffsetMs: number } | null;
    /** Process start to the app's own signal: first correct page, or interactive shell for P01. */
    firstSignal: { name: string; epochMs: number | null; msFromProcessStart: number | null } | null;
    firstPageMatch: IPageMatchResult | null;
    jumps: Array<{ page: number; ms: number; match: IPageMatchResult }>;
    blankOrStale: IBlankSummary | null;
    memory: {
        method: string;
        firstContent: IProcessTreeMemorySample | null;
        busyPeak: IProcessTreeMemorySample | null;
        settled45s: IProcessTreeMemorySample | null;
        busySampleCount: number;
    };
    /** Harness-clock windows in which a capture (and its frame stream) was open. */
    captureWindows: IWindow[];
    measurementOverlap: ReturnType<typeof countMeasurementOverlap> | null;
    failure: string | null;
}

interface IBlankSummary {
    longestMs: number;
    longestBlankOnlyMs: number;
    unrecovered: boolean;
    sampleCount: number;
    traceMs: number;
    longestAtMs: number | null;
    /** Scroll travel during the trace; zero means the input script did not move the view. */
    scrollRange: { top: number; left: number };
}

function laneName() {
    const os = process.platform === 'darwin' ? 'macos' : process.platform === 'win32' ? 'windows' : process.platform;
    return `${os}-${arch()}`;
}

/**
 * Sizes come from the working tree, not `git ls-tree -l`: in CI's blobless
 * sparse checkout that reads every excluded blob over the network.
 */
function locateFixture(fixture: ICaseFixture) {
    const listing = execFileSync('git', ['ls-files', '-z'], {
        cwd: projectRoot,
        encoding: 'utf8',
        maxBuffer: 64 * 1024 * 1024,
    });
    for (const file of listing.split('\0')) {
        const path = join(projectRoot, file);
        if (file && statSync(path, { throwIfNoEntry: false })?.size === fixture.bytes) {
            if (createHash('sha256').update(readFileSync(path)).digest('hex') === fixture.sha256) {
                return path;
            }
        }
    }
    throw new Error(`No tracked file matches fixture ${fixture.sha256.slice(0, 12)} (${fixture.bytes} bytes)`);
}

/** Longest interval in which a visible page showed no final content: from its first bad frame to the next good one. */
function summarizeBlankOrStale(samples: readonly IVisualSample[]): IBlankSummary {
    const longest = (isBad: (sample: IVisualSample) => boolean) => {
        let best = { ms: 0, atMs: null as number | null };
        let runStart: number | null = null;
        for (const sample of samples) {
            if (isBad(sample)) {
                runStart ??= sample.atEpochMs;
            } else if (runStart !== null) {
                if (sample.atEpochMs - runStart > best.ms) {
                    best = { ms: sample.atEpochMs - runStart, atMs: runStart };
                }
                runStart = null;
            }
        }
        const last = samples.at(-1);
        const open = runStart !== null && last ? { ms: last.atEpochMs - runStart, atMs: runStart } : null;
        return { best: open && open.ms > best.ms ? open : best, unrecovered: runStart !== null };
    };
    const either = longest((sample) => sample.blank.length > 0 || sample.stale.length > 0);
    const blankOnly = longest((sample) => sample.blank.length > 0);
    const first = samples[0];
    const last = samples.at(-1);
    return {
        longestMs: Math.round(either.best.ms),
        longestBlankOnlyMs: Math.round(blankOnly.best.ms),
        unrecovered: either.unrecovered,
        sampleCount: samples.length,
        traceMs: first && last ? Math.round(last.atEpochMs - first.atEpochMs) : 0,
        longestAtMs: either.best.atMs !== null && first ? Math.round(either.best.atMs - first.atEpochMs) : null,
        scrollRange: {
            top: travel(samples.map((sample) => sample.scroll.top)),
            left: travel(samples.map((sample) => sample.scroll.left)),
        },
    };
}

function travel(values: readonly number[]) {
    return values.length === 0 ? 0 : Math.round(Math.max(...values) - Math.min(...values));
}

interface IBusySample extends IProcessTreeMemorySample {
    startedAtEpochMs: number;
}

/** Samples memory every 250 ms; `pause` waits for the sample in flight, so no sample spans a capture. */
function startBusyMemorySampler(rootPid: number) {
    const samples: IBusySample[] = [];
    let stopped = false;
    const gate: { paused: PromiseWithResolvers<void> | null } = { paused: null };
    let inFlight: Promise<unknown> = Promise.resolve();
    const loop = (async () => {
        while (!stopped) {
            if (gate.paused) {
                // Re-check after waking: the check and the sample start must share one synchronous turn.
                await gate.paused.promise;
                continue;
            }
            const startedAtEpochMs = nowEpochMs();
            const sample = sampleProcessTreeMemory(rootPid);
            inFlight = sample;
            samples.push({ ...(await sample), startedAtEpochMs });
            await delay(BUSY_SAMPLE_INTERVAL_MS);
        }
    })();
    return {
        async pause() {
            gate.paused ??= Promise.withResolvers<void>();
            await inFlight;
        },
        resume() {
            gate.paused?.resolve();
            gate.paused = null;
        },
        async stop() {
            stopped = true;
            gate.paused?.resolve();
            await loop;
            return samples;
        },
    };
}

interface IWindow {
    startEpochMs: number;
    endEpochMs: number;
}

const overlaps = (a: IWindow, b: IWindow) => a.startEpochMs < b.endEpochMs && b.startEpochMs < a.endEpochMs;

/** Measured intervals that intersect a capture window; every count must be zero for the numbers to stand. */
function countMeasurementOverlap(options: {
    captures: readonly IWindow[];
    busySamples: readonly IBusySample[];
    traceSamples: readonly IVisualSample[];
    jumps: readonly IWindow[];
    /** Renderer-clock windows in which the visual trace was paused; each encloses one capture. */
    tracePauses: readonly IWindow[];
}) {
    const hits = (window: IWindow) => options.captures.some((capture) => overlaps(capture, window));
    return {
        busySamples: options.busySamples.filter((sample) => hits({ startEpochMs: sample.startedAtEpochMs, endEpochMs: sample.atEpochMs }))
            .length,
        // Trace samples and their pauses share the renderer clock, so no cross-clock offset enters this count.
        traceSamples: options.traceSamples.filter((sample) =>
            options.tracePauses.some((pause) => sample.atEpochMs > pause.startEpochMs && sample.atEpochMs < pause.endEpochMs),
        ).length,
        jumpWindows: options.jumps.filter(hits).length,
    };
}

/** The fixed input script of each case. Returns the harness time of the last input. */
async function replayInputScript(
    caseId: Exclude<TCaseId, 'P01'>,
    app: IAppSession,
    onJump: (page: number, timed: IWindow) => Promise<void>,
) {
    switch (caseId) {
        case 'P02': {
            for (const deltaY of [120, -120]) {
                for (let notch = 0; notch < 16; notch += 1) {
                    await app.wheel({ deltaY });
                    await delay(60);
                }
                await delay(800);
            }
            await app.setZoom(1);
            await delay(1_000);
            await app.setZoom(2.1);
            await delay(1_500);
            await app.fitWidth();
            return Date.now();
        }
        case 'P04': {
            await app.setZoom(1.25);
            await delay(1_000);
            await app.setZoom(1.5);
            await delay(1_000);
            for (let notch = 0; notch < 4; notch += 1) {
                await app.wheel({ deltaY: -100, zoomModifier: true, atFraction: { x: 0.35, y: 0.3 } });
                await delay(120);
            }
            await delay(1_000);
            for (const deltaX of [40, -40]) {
                for (let step = 0; step < 20; step += 1) {
                    await app.wheel({ deltaX });
                    await delay(100);
                }
            }
            return Date.now();
        }
        case 'P05': {
            for (const page of P05_JUMPS) {
                const issuedAt = nowEpochMs();
                await app.goToPage(page);
                const readyAt = (await app.waitForPageReady(page, PAGE_TIMEOUT_MS)) - app.clockOffsetMs;
                await onJump(page, { startEpochMs: issuedAt, endEpochMs: readyAt });
                await delay(500);
            }
            return nowEpochMs();
        }
        default:
            return assertNever(caseId);
    }
}

async function measureRun(options: {
    app: IAppUnderTest;
    lane: string;
    caseId: TCaseId;
    run: number;
    warmup: boolean;
    documentPath: string | null;
    referenceDir: string;
}): Promise<IRunRecord> {
    const fixture = CASE_FIXTURES[options.caseId];
    const record: IRunRecord = {
        caseId: options.caseId,
        app: options.app.name,
        lane: options.lane,
        run: options.run,
        warmup: options.warmup,
        startedAt: new Date().toISOString(),
        fixture,
        environment: {
            platform: process.platform,
            arch: arch(),
            osRelease: release(),
            cpus: cpus().length,
            totalMemBytes: totalmem(),
            loadAverage: loadavg(),
        },
        clock: null,
        firstSignal: null,
        firstPageMatch: null,
        jumps: [],
        blankOrStale: null,
        memory: { method: memoryMethodForPlatform(), firstContent: null, busyPeak: null, settled45s: null, busySampleCount: 0 },
        captureWindows: [],
        measurementOverlap: null,
        failure: null,
    };
    const session = await options.app.launch(options.documentPath).catch((error: unknown) => {
        record.failure = `launch: ${getErrorMessage(error)}`;
        return null;
    });
    if (!session) {
        return record;
    }
    try {
        record.clock = { processStartEpochMs: session.processStartEpochMs, rendererClockOffsetMs: session.clockOffsetMs };
        const sinceStart = (epochMs: number | null) =>
            epochMs === null ? null : Math.round(epochMs - session.clockOffsetMs - session.processStartEpochMs);
        if (options.caseId === 'P01' || !options.documentPath) {
            const shellAt = await session.waitForShellSignal(LAUNCH_TIMEOUT_MS);
            record.firstSignal = { name: 'shell-interactive', epochMs: shellAt, msFromProcessStart: sinceStart(shellAt) };
            record.memory.firstContent = await sampleProcessTreeMemory(session.rootPid);
            await delay(IDLE_AFTER_INPUT_MS);
            record.memory.settled45s = await sampleProcessTreeMemory(session.rootPid);
            record.environment = { ...record.environment, ...(await session.describe()) };
            return record;
        }
        const documentPath = options.documentPath;
        const firstPageAt = await session.waitForFirstPageSignal(LAUNCH_TIMEOUT_MS);
        record.firstSignal = { name: 'first-correct-page', epochMs: firstPageAt, msFromProcessStart: sinceStart(firstPageAt) };
        await session.waitForPageReady(1, PAGE_TIMEOUT_MS);
        record.memory.firstContent = await sampleProcessTreeMemory(session.rootPid);
        const pageCount = await session.pageCount();
        const captureWindows: IWindow[] = [];
        const match = async (page: number) => {
            const startEpochMs = nowEpochMs();
            try {
                const capture = await session.capturePage(page);
                return await matchCaptureToEnginePage({ capture, documentPath, page, pageCount, referenceCacheDir: options.referenceDir });
            } finally {
                captureWindows.push({ startEpochMs, endEpochMs: nowEpochMs() });
            }
        };
        record.firstPageMatch = await match(1);
        record.environment = { ...record.environment, pageCount, ...(await session.describe()) };

        await session.startVisualTrace();
        const busy = startBusyMemorySampler(session.rootPid);
        const jumpWindows: IWindow[] = [];
        const tracePauses: IWindow[] = [];
        let lastInputAt: number;
        try {
            lastInputAt = await replayInputScript(options.caseId, session, async (page, timed) => {
                jumpWindows.push(timed);
                // Captures run with a frame stream open, so no memory or trace sample may share their window.
                await busy.pause();
                const pausedAt = await session.pauseVisualTrace();
                try {
                    record.jumps.push({ page, ms: Math.round(timed.endEpochMs - timed.startEpochMs), match: await match(page) });
                } finally {
                    tracePauses.push({ startEpochMs: pausedAt, endEpochMs: await session.resumeVisualTrace() });
                    busy.resume();
                }
            });
            if ((await session.waitForViewSettled(SETTLE_TIMEOUT_MS)) === null) {
                record.failure = 'View did not settle after the input script';
            }
        } finally {
            const busySamples = await busy.stop();
            const traceSamples = await session.stopVisualTrace();
            record.memory.busySampleCount = busySamples.length;
            record.memory.busyPeak = busySamples.reduce<IProcessTreeMemorySample | null>(
                (peak, sample) => (peak === null || sample.bytes > peak.bytes ? sample : peak),
                null,
            );
            record.blankOrStale = summarizeBlankOrStale(traceSamples);
            record.captureWindows = captureWindows;
            record.measurementOverlap = countMeasurementOverlap({
                captures: captureWindows,
                busySamples,
                traceSamples,
                jumps: jumpWindows,
                tracePauses,
            });
        }
        record.environment = { ...record.environment, afterScript: await session.describe() };
        await delay(Math.max(0, lastInputAt + IDLE_AFTER_INPUT_MS - Date.now()));
        record.memory.settled45s = await sampleProcessTreeMemory(session.rootPid);
    } catch (error) {
        record.failure = getErrorMessage(error);
    } finally {
        await session.stop().catch((error: unknown) => {
            record.failure ??= `stop: ${getErrorMessage(error)}`;
        });
    }
    return record;
}

export function summarize(runs: readonly IRunRecord[]) {
    const counted = runs.filter((run) => !run.warmup);
    const cases = [...new Set(counted.map((run) => run.caseId))];
    return cases.map((caseId) => {
        const caseRuns = counted.filter((run) => run.caseId === caseId);
        const metrics = Object.entries(METRICS).flatMap(([key, metric]) => {
            const values = caseRuns.map(metric.read);
            if (values.every((value) => value === null)) {
                return [];
            }
            const present = values.filter((value) => value !== null);
            return [{ key, label: metric.label, median: median(present), values }];
        });
        return {
            caseId,
            runs: caseRuns.length,
            failures: caseRuns.filter((run) => run.failure !== null).map((run) => ({ run: run.run, failure: run.failure })),
            pageMatchFailures: caseRuns.flatMap((run) =>
                [run.firstPageMatch, ...run.jumps.map((jump) => jump.match)]
                    .filter((match) => match !== null && !match.pass)
                    .map((match) => ({ run: run.run, page: match!.page, score: match!.score })),
            ),
            nativeGraphics: collectNativeGraphics(caseRuns),
            metrics,
        };
    });
}

function formatSummaryMarkdown(lane: string, app: string, summary: ReturnType<typeof summarize>) {
    const label = app === 'evb-viewer-next' ? 'M07 native only' : 'M01 baseline';
    const lines = [`# ${label} · ${app} · ${lane}`, '', '| Case | Metric | Median | Raw (run order) |', '|---|---|---:|---|'];
    for (const entry of summary) {
        for (const metric of entry.metrics) {
            lines.push(
                `| ${entry.caseId} | ${metric.label} | ${metric.median ?? 'n/a'} | ${metric.values.map((value) => value ?? 'missing').join(', ')} |`,
            );
        }
        if (entry.failures.length > 0 || entry.pageMatchFailures.length > 0) {
            lines.push(
                `| ${entry.caseId} | Failures | ${entry.failures.length + entry.pageMatchFailures.length} | ${JSON.stringify([...entry.failures, ...entry.pageMatchFailures])} |`,
            );
        }
    }
    return `${lines.join('\n')}\n`;
}

const releaseSchema = v.object({
    tag_name: v.string(),
    assets: v.array(v.object({ name: v.string(), size: v.number() })),
});

/** Installer bytes of the current Stable release, from its published assets. */
async function collectInstallerBytes() {
    const { stdout } = await execFileAsync('gh', ['api', 'repos/{owner}/{repo}/releases/latest'], {
        cwd: projectRoot,
        maxBuffer: 16 * 1024 * 1024,
    });
    const stable = v.parse(releaseSchema, JSON.parse(stdout));
    const pick = (suffix: string) => stable.assets.find((asset) => asset.name.endsWith(suffix)) ?? null;
    return {
        release: stable.tag_name,
        installers: {
            'windows-x64': pick('-x64-setup.exe'),
            'windows-arm64': pick('-arm64-setup.exe'),
            'macos-arm64': pick('-arm64.dmg'),
            'linux-x64': pick('-amd64.deb'),
            'linux-arm64': pick('-arm64.deb'),
        },
    };
}

function prepareDocument(caseDir: string, caseId: TCaseId) {
    mkdirSync(caseDir, { recursive: true });
    const fixture = CASE_FIXTURES[caseId];
    if (!fixture) {
        return null;
    }
    // Keep document names out of both window titles and evidence.
    const source = locateFixture(fixture);
    const path = join(caseDir, `${caseId}${extname(source)}`);
    copyFileSync(source, path);
    return path;
}

async function recordLaunch(caseDir: string, options: Parameters<typeof measureRun>[0]) {
    const record = await measureRun(options);
    const { lane, caseId, app, run, warmup } = record;
    writeFileSync(join(caseDir, `${warmup ? 'warmup' : 'run'}-${run}.json`), `${JSON.stringify(record, null, 2)}\n`);
    console.log(
        `[${lane}] ${app} ${caseId} ${warmup ? 'warm-up' : 'run'} ${run}: signal=${record.firstSignal?.msFromProcessStart ?? 'n/a'}ms ` +
            `blank=${record.blankOrStale?.longestMs ?? 'n/a'}ms settled=${mib(record.memory.settled45s) ?? 'n/a'}MiB` +
            (record.failure ? ` FAILED: ${record.failure}` : ''),
    );
    return record;
}

/** Same process, host and fixture for each A/E block. Never zip separate historical summaries. */
export async function runDesktopPilot(outDir: string, target: TPilotLane, native: IAppUnderTest, caseIds: readonly TCaseId[] = CASE_IDS) {
    if (native.name !== 'evb-viewer-next') {
        throw new Error('M07 requires evb-viewer-next');
    }
    const lane = pilotLane(target);
    const laneDir = join(outDir, lane);
    mkdirSync(outDir, { recursive: true });
    mkdirSync(laneDir); // A new batch must never overwrite earlier attempts.
    const cases = [];
    for (const caseId of caseIds) {
        const caseDir = join(laneDir, caseId);
        const documentPath = prepareDocument(caseDir, caseId);
        const referenceDir = join(caseDir, 'reference');
        const pairs = [];
        for (let block = 0; block <= WARM_RUNS; block += 1) {
            const warmup = block === 0;
            const launch = (app: IAppUnderTest) => {
                const dir = join(caseDir, app.name);
                mkdirSync(dir, { recursive: true });
                return recordLaunch(dir, { app, lane, caseId, run: block || 1, warmup, documentPath, referenceDir });
            };
            // Alternate which process starts first. Neither is alive during the other's run.
            const baselineFirst = warmup || block % 2 === 1;
            const first = await launch(baselineFirst ? electronAppUnderTest : native);
            const second = await launch(baselineFirst ? native : electronAppUnderTest);
            pairs.push(baselineFirst ? { baseline: first, candidate: second } : { baseline: second, candidate: first });
        }
        cases.push(comparePilotPairs(pairs, target));
        writeFileSync(join(laneDir, 'paired.md'), formatPilotTable(lane, cases));
        writeFileSync(join(laneDir, 'paired.json'), `${JSON.stringify({ lane, cases }, null, 2)}\n`);
    }
    return cases;
}

function readCases(value: string) {
    return v.parse(
        v.array(v.picklist(CASE_IDS)),
        value.split(',').map((entry) => entry.trim()),
    );
}

export function pairedHasFailure(
    results: readonly Pick<ReturnType<typeof comparePilotPairs>, 'caseId' | 'attempts' | 'failures' | 'metrics'>[],
) {
    return results.some(
        (result) =>
            result.failures.length > 0 ||
            result.metrics.some((metric) => {
                if (metric.status !== 'incomplete') {
                    return false;
                }
                // Electron emits no DjVu first-page signal (P05): treat that one-sided pair as N/A
                // while still failing if native missed any measured P05 startup sample.
                if (result.caseId === 'P05' && metric.key === 'firstSignalMs') {
                    return metric.raw.some((entry) => entry.e === null);
                }
                return true;
            }),
    );
}

async function main() {
    const { values } = parseArgs({
        options: {
            app: { type: 'string', default: 'electron' },
            cases: { type: 'string' },
            paired: { type: 'boolean', default: false },
            renderer: { type: 'string' },
            runs: { type: 'string', default: String(WARM_RUNS) },
            warmup: { type: 'string', default: '1' },
            out: { type: 'string' },
            installers: { type: 'boolean', default: false },
            cycles: { type: 'boolean', default: false },
            teardown: { type: 'boolean', default: false },
            'reader-teardown': { type: 'boolean', default: false },
            binary: { type: 'string' },
        },
    });
    if (!values.out) {
        throw new Error('Pass --out DIR for raw runs and summaries.');
    }
    const outDir = resolve(values.out);
    const renderer = v.parse(v.picklist(['default', 'lavapipe', 'llvmpipe']), values.renderer ?? 'default');
    const reader = values['reader-teardown'];
    const checks = [values.cycles, values.teardown, reader].filter(Boolean).length;
    if (checks) {
        if (values.app !== 'evb-viewer-next' || values.paired || values.renderer || !values.binary || values.installers || checks !== 1) {
            throw new Error('Use --app evb-viewer-next --cycles|--teardown|--reader-teardown --binary PATH for G09 or a teardown check');
        }
        const laneDir = join(outDir, pilotLane(currentPilotLane('default')));
        mkdirSync(laneDir, { recursive: true });
        const checkDir = join(laneDir, values.cycles ? 'G09' : reader ? 'reader-teardown' : 'teardown');
        mkdirSync(checkDir); // Never overwrite an earlier attempt.
        const result = values.cycles
            ? await measureDesktopCycles(resolve(values.binary), prepareDocument(checkDir, 'P02')!, checkDir)
            : await measureDesktopTeardown(
                  resolve(values.binary),
                  checkDir,
                  reader ? [prepareDocument(join(checkDir, 'a'), 'P02')!, prepareDocument(join(checkDir, 'b'), 'P02')!] : undefined,
              );
        console.log(JSON.stringify(result, null, 2));
        if (result.investigate) {
            process.exitCode = 1;
        }
        return;
    }
    const native = values.app === 'evb-viewer-next';
    if (native !== Boolean(values.binary) || ((values.paired || values.renderer) && !native) || (values.installers && native)) {
        throw new Error('Native measurements require --app evb-viewer-next --binary PATH');
    }
    if (values.installers) {
        mkdirSync(outDir, { recursive: true });
        const installers = await collectInstallerBytes();
        writeFileSync(join(outDir, 'installers.json'), `${JSON.stringify(installers, null, 2)}\n`);
        console.log(JSON.stringify(installers, null, 2));
        return;
    }
    if (!native && values.app !== 'electron') {
        throw new Error(`Unknown --app '${values.app}'`);
    }
    const target = native ? currentPilotLane(renderer) : null;
    const app = values.binary && target ? nativeAppUnderTest(resolve(values.binary), target) : electronAppUnderTest;
    const cases = readCases(values.cases ?? CASE_IDS.join(','));
    const warmups = v.parse(v.pipe(v.number(), v.integer(), v.minValue(0)), Number(values.warmup));
    const runsToKeep = v.parse(v.pipe(v.number(), v.integer(), v.minValue(1)), Number(values.runs));
    if (values.paired) {
        if (warmups !== 1 || runsToKeep !== WARM_RUNS) {
            throw new Error('Paired measurements require one warm-up and five measured runs');
        }
        const results = await runDesktopPilot(outDir, target!, app, cases);
        if (pairedHasFailure(results)) {
            process.exitCode = 1;
        }
        return;
    }
    const lane = target ? pilotLane(target) : laneName();
    const laneDir = join(outDir, lane);
    if (native) {
        mkdirSync(outDir, { recursive: true });
        mkdirSync(laneDir);
    }
    const runs: IRunRecord[] = [];
    for (const caseId of cases) {
        const caseDir = join(laneDir, caseId);
        const documentPath = prepareDocument(caseDir, caseId);
        const total = warmups + runsToKeep;
        for (let index = 0; index < total; index += 1) {
            const warmup = index < warmups;
            const run = warmup ? index + 1 : index - warmups + 1;
            runs.push(
                await recordLaunch(caseDir, { app, lane, caseId, run, warmup, documentPath, referenceDir: join(caseDir, 'reference') }),
            );
        }
    }
    if (target) {
        for (const run of runs) {
            const reason = invalidObservation(run, target);
            if (reason) {
                console.error(`${run.caseId} run ${run.run}: ${reason}`);
                process.exitCode = 1;
            }
        }
    }
    const summary = summarize(runs);
    writeFileSync(join(laneDir, 'summary.json'), `${JSON.stringify({ lane, app: app.name, summary }, null, 2)}\n`);
    writeFileSync(join(laneDir, 'summary.md'), formatSummaryMarkdown(lane, app.name, summary));
    console.log(formatSummaryMarkdown(lane, app.name, summary));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    await main().catch((error: unknown) => {
        console.error(getErrorMessage(error));
        process.exitCode = 1;
    });
}
