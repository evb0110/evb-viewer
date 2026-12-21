/**
 * Single-command runner for the final M25 sweep (docs/gpui-migration.md,
 * sections 6, 14.2 M25 row, 18 and D27).
 *
 * Orchestrates the M01 harness (`desktopBaseline.ts`: paired 5x Electron vs
 * native, software fallbacks, G09 cycles and teardown), windowless native
 * checks (`--view-check`, `--djvu-check`, `--job-check`, `--version`),
 * P03 high-zoom rest, P07E key-boundary tests, Linux cgroup v2 `memory.high`
 * 3-tab pressure, and G01 installer accounting into one JSON + Markdown
 * report covering P01–P14, P07E and G01–G10.
 *
 * Usage:
 *   pnpm diag:m25-sweep --out DIR --binary PATH [--mode dry-run|full]
 *     [--lane linux-x64|windows-x64|macos-arm64] [--with-g09]
 *     [--skip-paired] [--skip-cargo] [--installer-dir DIR] [--manifest-only]
 *
 * Safety: on local macOS, windowed steps are never executed; the runner runs
 * only windowless checks and emits the hosted `process-safety-platform.yml`
 * dispatch commands.
 */
import { createHash } from 'node:crypto';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { basename, dirname, extname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { delay } from 'es-toolkit/promise';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { projectRoot } from '@scripts/electron-run/projectRoot';
import {
    buildM25SweepPlan,
    detectSweepLane,
    evaluateM25Targets,
    evaluateM25Workloads,
    formatM25SweepMarkdown,
    M25_PINNED_FIXTURES,
    M25_SECTION_18_ITEMS,
    M25_SWEEP_LANES,
    M25_SWEEP_MODES,
    type IM25G09Summary,
    type IM25InstallerSummary,
    type IM25PairedCaseSummary,
    type IM25PinnedFixture,
    type IM25PlannedStep,
    type IM25PressureScenarioSummary,
    type IM25SingleCaseSummary,
    type IM25StepExecution,
    type IM25SweepReport,
} from '@scripts/diagnostics/m25FinalSweepPlan';

const PNPM_CMD = process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm';

const graphicsObservationSchema = v.object({
    backend: v.nullable(v.string()),
    adapter: v.nullable(v.string()),
    software: v.nullable(v.boolean()),
});

const pairedJsonSchema = v.object({
    cases: v.array(
        v.object({
            caseId: v.picklist(['P01', 'P02', 'P04', 'P05']),
            failures: v.array(v.unknown()),
            nativeGraphics: v.optional(v.array(graphicsObservationSchema)),
            metrics: v.array(
                v.object({
                    key: v.string(),
                    aMedian: v.nullable(v.number()),
                    eMedian: v.nullable(v.number()),
                    pairedRatio: v.nullable(v.number()),
                    status: v.string(),
                }),
            ),
        }),
    ),
});

const singleSummaryJsonSchema = v.object({
    summary: v.array(
        v.object({
            caseId: v.picklist(['P01', 'P02', 'P04', 'P05']),
            runs: v.number(),
            failures: v.array(v.unknown()),
            pageMatchFailures: v.array(v.unknown()),
            nativeGraphics: v.optional(v.array(graphicsObservationSchema)),
            metrics: v.array(
                v.object({
                    key: v.string(),
                    median: v.nullable(v.number()),
                }),
            ),
        }),
    ),
});

const cyclesJsonSchema = v.object({
    growthPercent: v.number(),
    retainedCycles: v.array(v.number()),
    investigate: v.boolean(),
});

const teardownJsonSchema = v.object({
    growthPercent: v.number(),
    investigate: v.boolean(),
    retainedPoolCycles: v.optional(v.array(v.number())),
});

const installersJsonSchema = v.object({
    release: v.string(),
    installers: v.object({
        'windows-x64': v.nullable(v.object({ size: v.number() })),
    }),
});

const logEventSchema = v.object({
    event: v.string(),
    t: v.optional(v.number()),
    missing: v.optional(v.number()),
    trimMs: v.optional(v.nullable(v.number())),
});

const packageRepoSchema = v.object({
    repository: v.optional(
        v.object({
            url: v.string(),
        }),
    ),
});

function resolveGithubRepoSlug(): string | null {
    if (process.env.GH_REPO) {
        return process.env.GH_REPO;
    }
    try {
        const pkg = v.parse(packageRepoSchema, JSON.parse(readFileSync(join(projectRoot, 'package.json'), 'utf8')));
        const url = pkg.repository?.url ?? '';
        const match = /github\.com[/:]([^/]+\/[^/.]+?)(?:\.git)?$/u.exec(url);
        return match?.[1] ?? null;
    } catch {
        return null;
    }
}

function sha256File(path: string): string {
    return createHash('sha256').update(readFileSync(path)).digest('hex');
}

function resolveGitSha(): string {
    try {
        return execFileSync('git', ['rev-parse', 'HEAD'], { cwd: projectRoot, encoding: 'utf8' }).trim();
    } catch {
        return 'unknown';
    }
}

function resolvePinnedEngine(binaryPath: string): string {
    const exe = process.platform === 'win32' ? 'evb-engine.exe' : 'evb-engine';
    const sibling = join(dirname(binaryPath), exe);
    if (!existsSync(sibling)) {
        throw new Error(`Pinned ${exe} must live beside --binary (${sibling}) for M25`);
    }
    return sibling;
}

/** Locate tracked Appendix C fixture strictly by byte length and SHA-256. */
function locatePinnedFixture(fixture: IM25PinnedFixture): string {
    const listing = execFileSync('git', ['ls-files', '-z'], {
        cwd: projectRoot,
        encoding: 'utf8',
        maxBuffer: 64 * 1024 * 1024,
    });
    for (const file of listing.split('\0')) {
        if (!file) {
            continue;
        }
        const full = join(projectRoot, file);
        if (statSync(full, { throwIfNoEntry: false })?.size === fixture.bytes && sha256File(full) === fixture.sha256) {
            return full;
        }
    }
    throw new Error(`Missing tracked Appendix C fixture ${fixture.id} (${fixture.sha256.slice(0, 12)})`);
}

function stageFixtureCopy(fixture: IM25PinnedFixture, scratchDir: string, alias: string): string {
    mkdirSync(scratchDir, { recursive: true });
    const source = locatePinnedFixture(fixture);
    const dest = join(scratchDir, `${alias}${extname(source)}`);
    copyFileSync(source, dest);
    return dest;
}

function runCommandToLog(options: {
    command: string;
    args: readonly string[];
    env: NodeJS.ProcessEnv;
    logFile: string;
    cwd?: string;
    timeoutMs?: number;
}): { ok: boolean; status: number | null; output: string } {
    mkdirSync(dirname(options.logFile), { recursive: true });
    const result = spawnSync(options.command, options.args, {
        cwd: options.cwd ?? projectRoot,
        env: options.env,
        encoding: 'utf8',
        timeout: options.timeoutMs ?? 60 * 60 * 1000,
        maxBuffer: 32 * 1024 * 1024,
    });
    const combined = `${result.stdout ?? ''}${result.stderr ? `\n--- stderr ---\n${result.stderr}` : ''}`;
    writeFileSync(options.logFile, combined);
    if (result.error) {
        return { ok: false, status: null, output: getErrorMessage(result.error) };
    }
    return { ok: result.status === 0, status: result.status, output: combined };
}

function findFirstFileNamed(rootDir: string, filename: string): string | null {
    if (!existsSync(rootDir)) {
        return null;
    }
    for (const entry of readdirSync(rootDir, { withFileTypes: true })) {
        const full = join(rootDir, entry.name);
        if (entry.isFile() && entry.name === filename) {
            return full;
        }
        if (entry.isDirectory()) {
            const nested = findFirstFileNamed(full, filename);
            if (nested) {
                return nested;
            }
        }
    }
    return null;
}

function parseJsonlEvents(path: string): Array<v.InferOutput<typeof logEventSchema>> {
    if (!existsSync(path)) {
        return [];
    }
    const events: Array<v.InferOutput<typeof logEventSchema>> = [];
    for (const rawLine of readFileSync(path, 'utf8').split('\n')) {
        const line = rawLine.trim();
        if (!line) {
            continue;
        }
        const parsed = v.safeParse(logEventSchema, JSON.parse(line));
        if (parsed.success) {
            events.push(parsed.output);
        }
    }
    return events;
}

async function runP03HighZoomCheck(binaryPath: string, fixturePath: string, logPath: string, env: NodeJS.ProcessEnv): Promise<string> {
    mkdirSync(dirname(logPath), { recursive: true });
    if (existsSync(logPath)) {
        unlinkSync(logPath);
    }
    const child = spawn(binaryPath, ['--log', logPath, '--script', 'zoom:1.5,zoom:2.1,fit', fixturePath], {
        cwd: projectRoot,
        env,
        stdio: 'ignore',
    });
    const deadline = Date.now() + 30_000;
    let done = false;
    try {
        while (Date.now() < deadline) {
            const events = parseJsonlEvents(logPath);
            if (events.some((event) => event.event === 'script-done')) {
                done = true;
                break;
            }
            if (child.exitCode !== null || child.signalCode !== null) {
                break;
            }
            await delay(50);
        }
    } finally {
        if (child.exitCode === null && child.signalCode === null) {
            child.kill('SIGTERM');
            await delay(300);
            if (child.exitCode === null && child.signalCode === null) {
                child.kill('SIGKILL');
            }
        }
    }
    const events = parseJsonlEvents(logPath);
    const rests = events.filter((event) => event.event === 'rest');
    const badRests = rests.filter((event) => (event.missing ?? 0) > 0);
    const failures = events.filter((event) => ['render-stall', 'render-problem', 'paint-failed'].includes(event.event));
    if (!done || rests.length < 3 || badRests.length > 0 || failures.length > 0) {
        throw new Error(
            `P03 high-zoom check incomplete: done=${done}, rests=${rests.length}, missingRests=${badRests.length}, failures=${failures.length}`,
        );
    }
    return `script-done, rests=${rests.length}, missing=0, failures=0`;
}

function findCgroupScopeDir(unitName: string): string | null {
    const scopeName = `${unitName}.scope`;
    const roots = ['/sys/fs/cgroup/user.slice'];
    const queue = roots.filter((dir) => existsSync(dir));
    while (queue.length > 0) {
        const current = queue.shift()!;
        let entries;
        try {
            entries = readdirSync(current, { withFileTypes: true });
        } catch {
            continue;
        }
        for (const entry of entries) {
            if (!entry.isDirectory()) {
                continue;
            }
            const full = join(current, entry.name);
            if (entry.name === scopeName) {
                return full;
            }
            if (entry.name.startsWith('user-') || entry.name.startsWith('user@') || entry.name.endsWith('.slice')) {
                queue.push(full);
            }
        }
    }
    return null;
}

function readCgroupEvents(scopeDir: string): { high: number; oom: number } {
    const file = join(scopeDir, 'memory.events');
    if (!existsSync(file)) {
        return { high: 0, oom: 0 };
    }
    let high = 0;
    let oom = 0;
    for (const line of readFileSync(file, 'utf8').split('\n')) {
        const [key, value] = line.trim().split(/\s+/u);
        if (key === 'high' && value) {
            high = Number(value) || 0;
        } else if (key === 'oom' && value) {
            oom = Number(value) || 0;
        }
    }
    return { high, oom };
}

async function runLinuxCgroupPressureSuite(options: {
    binaryPath: string;
    scratchDir: string;
    outPath: string;
    env: NodeJS.ProcessEnv;
    dryRun: boolean;
}): Promise<IM25PressureScenarioSummary[]> {
    const tabs = [1, 2, 3].map((index) => stageFixtureCopy(M25_PINNED_FIXTURES.P02, options.scratchDir, `p10-tab${index}`));
    const scenarios: readonly { name: string; memoryHigh: string | null; extraEnv: Record<string, string> }[] = options.dryRun
        ? [{ name: 'cgroup_180M_default', memoryHigh: '180M', extraEnv: {} }]
        : [
              { name: 'unconstrained_default', memoryHigh: null, extraEnv: {} },
              { name: 'cgroup_180M_default', memoryHigh: '180M', extraEnv: {} },
              { name: 'cgroup_80M_default', memoryHigh: '80M', extraEnv: {} },
              { name: 'cgroup_80M_le2g', memoryHigh: '80M', extraEnv: { EVB_MEMORY_MIB: '2048' } },
          ];
    const hasSystemdRun = spawnSync('systemd-run', ['--user', '--scope', '--quiet', 'true'], { stdio: 'ignore' }).status === 0;
    if (!hasSystemdRun) {
        mkdirSync(dirname(options.outPath), { recursive: true });
        writeFileSync(options.outPath, `${JSON.stringify({ hasSystemdRun, scenarios: [] }, null, 2)}\n`);
        return [];
    }
    const results: IM25PressureScenarioSummary[] = [];

    for (const scenario of scenarios) {
        const logPath = join(dirname(options.outPath), `p10-${scenario.name}.jsonl`);
        if (existsSync(logPath)) {
            unlinkSync(logPath);
        }
        const unit = `evb-m25-${scenario.name}-${process.pid}`;
        const useCgroup = scenario.memoryHigh !== null && hasSystemdRun;
        const baseArgs = ['--size', '1900x1050', '--log', logPath, ...tabs];
        const command = useCgroup ? 'systemd-run' : options.binaryPath;
        const args = useCgroup
            ? ['--user', '--scope', `--unit=${unit}`, '-p', `MemoryHigh=${scenario.memoryHigh}`, options.binaryPath, ...baseArgs]
            : baseArgs;

        const child = spawn(command, args, {
            cwd: projectRoot,
            env: { ...options.env, ...scenario.extraEnv },
            stdio: 'ignore',
        });

        let scopeDir: string | null = null;
        let cgEvents = { high: 0, oom: 0 };
        let restMs: number | null = null;
        const deadline = Date.now() + 25_000;
        try {
            while (Date.now() < deadline) {
                if (useCgroup && !scopeDir) {
                    scopeDir = findCgroupScopeDir(unit);
                }
                if (scopeDir) {
                    cgEvents = readCgroupEvents(scopeDir);
                }
                const events = parseJsonlEvents(logPath);
                const rest = events.find((event) => event.event === 'rest' && (event.missing ?? 0) === 0);
                if (rest) {
                    restMs = rest.t !== undefined ? Math.round(rest.t * 10) / 10 : null;
                    await delay(1_000);
                    if (scopeDir) {
                        cgEvents = readCgroupEvents(scopeDir);
                    }
                    break;
                }
                if (child.exitCode !== null || child.signalCode !== null) {
                    break;
                }
                await delay(50);
            }
        } finally {
            if (child.exitCode === null && child.signalCode === null) {
                child.kill('SIGTERM');
                await delay(400);
                if (child.exitCode === null && child.signalCode === null) {
                    child.kill('SIGKILL');
                }
            }
            if (useCgroup) {
                spawnSync('systemctl', ['--user', 'stop', `${unit}.scope`], { stdio: 'ignore' });
            }
        }

        const events = parseJsonlEvents(logPath);
        const probe = events.find((event) => event.event === 'visibility-probe');
        const hidden = events.filter((event) => event.event === 'hidden-released');
        const trims = hidden.map((event) => event.trimMs).filter((value) => typeof value === 'number');
        const stalls = events.filter((event) => ['render-stall', 'render-problem', 'paint-failed'].includes(event.event)).length;
        results.push({
            scenario: scenario.name,
            memoryHigh: useCgroup ? scenario.memoryHigh : null,
            zeroMissingRestMs: restMs,
            visibilityProbeMs: probe?.t !== undefined ? Math.round(probe.t * 10) / 10 : null,
            hiddenReleasedCount: hidden.length,
            maxTrimMs: trims.length > 0 ? Math.max(...trims) : null,
            cgroupHighEvents: cgEvents.high,
            cgroupOomEvents: cgEvents.oom,
            stallsOrFailures: stalls + (restMs === null ? 1 : 0),
        });
    }

    mkdirSync(dirname(options.outPath), { recursive: true });
    writeFileSync(options.outPath, `${JSON.stringify({ hasSystemdRun, scenarios: results }, null, 2)}\n`);
    return results;
}

export function scanLocalInstallers(
    dir: string | null,
): Pick<IM25InstallerSummary, 'nativeWindowsX64Bytes' | 'nativeMacosArm64Bytes' | 'nativeLinuxX64Bytes'> {
    if (!dir || !existsSync(dir)) {
        return { nativeWindowsX64Bytes: null, nativeMacosArm64Bytes: null, nativeLinuxX64Bytes: null };
    }
    const files = readdirSync(dir, { withFileTypes: true })
        .filter((entry) => entry.isFile())
        .map((entry) => entry.name)
        .sort((left, right) => left.localeCompare(right));
    const isArm = /(?:^|[-_.])(?:arm64|aarch64)(?:[-_.]|$)/iu;
    const isX64 = /(?:^|[-_.])(?:x64|amd64|x86_64)(?:[-_.]|$)/iu;
    const pickArch = (exact: RegExp, ext: RegExp, wantArch: RegExp, rejectArch: RegExp) => {
        const match =
            files.find((name) => exact.test(name)) ?? files.find((name) => ext.test(name) && wantArch.test(name) && !rejectArch.test(name));
        return match ? statSync(join(dir, match)).size : null;
    };
    return {
        nativeWindowsX64Bytes: pickArch(/-x64-setup\.exe$/iu, /\.exe$/iu, isX64, isArm),
        nativeMacosArm64Bytes: pickArch(/-arm64\.dmg$/iu, /\.dmg$/iu, isArm, isX64),
        nativeLinuxX64Bytes: pickArch(/-amd64\.deb$/iu, /\.deb$/iu, isX64, isArm),
    };
}

function parseSingleSummary(outDir: string): IM25SingleCaseSummary[] | null {
    const file = findFirstFileNamed(outDir, 'summary.json');
    if (!file) {
        return null;
    }
    const parsed = v.parse(singleSummaryJsonSchema, JSON.parse(readFileSync(file, 'utf8')));
    return parsed.summary.map((entry) => ({
        caseId: entry.caseId,
        runs: entry.runs,
        failureCount: entry.failures.length,
        pageMatchFailureCount: entry.pageMatchFailures.length,
        nativeGraphics: entry.nativeGraphics ?? [],
        metrics: Object.fromEntries(entry.metrics.map((metric) => [metric.key, metric.median])),
    }));
}

function parsePairedSummary(outDir: string): IM25PairedCaseSummary[] | null {
    const file = findFirstFileNamed(outDir, 'paired.json');
    if (!file) {
        return null;
    }
    const parsed = v.parse(pairedJsonSchema, JSON.parse(readFileSync(file, 'utf8')));
    return parsed.cases.map((entry) => ({
        caseId: entry.caseId,
        failureCount: entry.failures.length,
        nativeGraphics: entry.nativeGraphics ?? [],
        metrics: entry.metrics,
    }));
}

function parseG09Summary(g09Dir: string): IM25G09Summary | null {
    const cyclesFile = findFirstFileNamed(join(g09Dir), 'cycles.json');
    const teardownFiles: { empty: string | null; reader: string | null } = { empty: null, reader: null };
    if (existsSync(g09Dir)) {
        const walk = (dir: string) => {
            for (const entry of readdirSync(dir, { withFileTypes: true })) {
                const full = join(dir, entry.name);
                if (entry.isDirectory()) {
                    walk(full);
                } else if (entry.isFile() && entry.name === 'teardown.json') {
                    if (basename(dirname(full)) === 'reader-teardown') {
                        teardownFiles.reader = full;
                    } else {
                        teardownFiles.empty = full;
                    }
                }
            }
        };
        walk(g09Dir);
    }
    if (!cyclesFile && !teardownFiles.empty && !teardownFiles.reader) {
        return null;
    }
    const cycles = cyclesFile ? v.parse(cyclesJsonSchema, JSON.parse(readFileSync(cyclesFile, 'utf8'))) : null;
    const empty = teardownFiles.empty ? v.parse(teardownJsonSchema, JSON.parse(readFileSync(teardownFiles.empty, 'utf8'))) : null;
    const reader = teardownFiles.reader ? v.parse(teardownJsonSchema, JSON.parse(readFileSync(teardownFiles.reader, 'utf8'))) : null;
    return {
        cyclesInvestigate: cycles?.investigate ?? null,
        cyclesGrowthPercent: cycles?.growthPercent ?? null,
        cyclesRetainedCount: cycles?.retainedCycles.length ?? null,
        teardownInvestigate: empty?.investigate ?? null,
        teardownGrowthPercent: empty?.growthPercent ?? null,
        readerTeardownInvestigate: reader?.investigate ?? null,
        readerTeardownGrowthPercent: reader?.growthPercent ?? null,
        readerTeardownRetainedCount: reader?.retainedPoolCycles?.length ?? null,
    };
}

async function executeStep(options: {
    step: IM25PlannedStep;
    binaryPath: string;
    outDir: string;
    scratchDir: string;
    env: NodeJS.ProcessEnv;
    dryRun: boolean;
    onPressure: (scenarios: IM25PressureScenarioSummary[]) => void;
}): Promise<IM25StepExecution> {
    const { step } = options;
    if (!step.runnableNow) {
        return {
            id: step.id,
            kind: step.kind,
            title: step.title,
            status: 'skipped',
            durationMs: 0,
            outputPath: step.outputPath,
            summary: step.skipReason ?? 'Skipped',
            error: null,
        };
    }
    const started = performance.now();
    const logFile = join(options.outDir, 'logs', `${step.id}.log`);
    try {
        switch (step.kind) {
            case 'native-version-check': {
                const ver = runCommandToLog({
                    command: options.binaryPath,
                    args: ['--version'],
                    env: options.env,
                    logFile: join(options.outDir, 'logs', `${step.id}-version.log`),
                });
                const info = runCommandToLog({
                    command: options.binaryPath,
                    args: ['--build-info'],
                    env: options.env,
                    logFile,
                });
                if (!ver.ok || !info.ok) {
                    throw new Error(`version=${ver.status}, build-info=${info.status}`);
                }
                mkdirSync(dirname(step.outputPath), { recursive: true });
                writeFileSync(
                    step.outputPath,
                    `${JSON.stringify({ version: ver.output.trim(), buildInfo: info.output.trim() }, null, 2)}\n`,
                );
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: `version=${ver.output.trim()}`,
                    error: null,
                };
            }
            case 'm01-paired': {
                const res = runCommandToLog({
                    command: PNPM_CMD,
                    args: [
                        'diag:desktop-baseline',
                        '--app',
                        'evb-viewer-next',
                        '--binary',
                        options.binaryPath,
                        '--paired',
                        '--cases',
                        'P01,P02,P04,P05',
                        '--out',
                        step.outputPath,
                    ],
                    env: options.env,
                    logFile,
                    timeoutMs: 90 * 60 * 1000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: '5x paired P01,P02,P04,P05 passed',
                    error: null,
                };
            }
            case 'm01-native': {
                const renderer = step.id === 'm01-lavapipe' ? 'lavapipe' : step.id === 'm01-llvmpipe' ? 'llvmpipe' : null;
                const cases = renderer ? 'P02,P05' : 'P01,P02,P04,P05';
                const args = [
                    'diag:desktop-baseline',
                    '--app',
                    'evb-viewer-next',
                    '--binary',
                    options.binaryPath,
                    ...(renderer ? ['--renderer', renderer] : []),
                    '--cases',
                    cases,
                    '--runs',
                    '1',
                    '--warmup',
                    '0',
                    '--out',
                    step.outputPath,
                ];
                const res = runCommandToLog({ command: PNPM_CMD, args, env: options.env, logFile, timeoutMs: 30 * 60 * 1000 });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: `${cases} (${renderer ?? 'default'}) passed`,
                    error: null,
                };
            }
            case 'm01-cycles':
            case 'm01-teardown':
            case 'm01-reader-teardown': {
                const flag = step.kind === 'm01-cycles' ? '--cycles' : step.kind === 'm01-teardown' ? '--teardown' : '--reader-teardown';
                const res = runCommandToLog({
                    command: PNPM_CMD,
                    args: [
                        'diag:desktop-baseline',
                        '--app',
                        'evb-viewer-next',
                        '--binary',
                        options.binaryPath,
                        flag,
                        '--out',
                        step.outputPath,
                    ],
                    env: options.env,
                    logFile,
                    timeoutMs: 20 * 60 * 1000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: `${flag} passed`,
                    error: null,
                };
            }
            case 'm01-installers': {
                const outDir = dirname(step.outputPath);
                const res = runCommandToLog({
                    command: PNPM_CMD,
                    args: ['diag:desktop-baseline', '--installers', '--out', outDir],
                    env: options.env,
                    logFile,
                    timeoutMs: 60_000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: 'Stable baseline fetched',
                    error: null,
                };
            }
            case 'native-view-check': {
                const fixture = stageFixtureCopy(M25_PINNED_FIXTURES.P02, options.scratchDir, 'view-check-p02');
                mkdirSync(dirname(step.outputPath), { recursive: true });
                const res = runCommandToLog({
                    command: options.binaryPath,
                    args: ['--view-check', fixture, step.outputPath],
                    env: options.env,
                    logFile,
                    timeoutMs: 180_000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: '5/5 kill-recovery + generation checks passed',
                    error: null,
                };
            }
            case 'native-djvu-check': {
                mkdirSync(dirname(step.outputPath), { recursive: true });
                const res = runCommandToLog({
                    command: options.binaryPath,
                    args: ['--djvu-check', join(projectRoot, 'tests', 'fixtures'), step.outputPath],
                    env: options.env,
                    logFile,
                    timeoutMs: 180_000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: 'P05 + P06 DjVu oracle checks passed',
                    error: null,
                };
            }
            case 'native-job-check': {
                const fixture = stageFixtureCopy(M25_PINNED_FIXTURES.P02, options.scratchDir, 'job-check-p02');
                mkdirSync(dirname(step.outputPath), { recursive: true });
                const res = runCommandToLog({
                    command: options.binaryPath,
                    args: ['--job-check', fixture, step.outputPath],
                    env: options.env,
                    logFile,
                    timeoutMs: 180_000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: 'M19 job cancel/resume/shutdown checks passed',
                    error: null,
                };
            }
            case 'native-p03-zoom': {
                const fixture = stageFixtureCopy(M25_PINNED_FIXTURES.P03, options.scratchDir, 'p03-zoom');
                const detail = await runP03HighZoomCheck(options.binaryPath, fixture, step.outputPath, options.env);
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: detail,
                    error: null,
                };
            }
            case 'linux-cgroup-pressure': {
                const scenarios = await runLinuxCgroupPressureSuite({
                    binaryPath: options.binaryPath,
                    scratchDir: options.scratchDir,
                    outPath: step.outputPath,
                    env: options.env,
                    dryRun: options.dryRun,
                });
                options.onPressure(scenarios);
                const applied = scenarios.filter((item) => item.memoryHigh !== null);
                if (applied.length === 0) {
                    return {
                        id: step.id,
                        kind: step.kind,
                        title: step.title,
                        status: 'skipped',
                        durationMs: Math.round(performance.now() - started),
                        outputPath: step.outputPath,
                        summary: 'not run: systemd-run --user --scope unavailable (no cgroup memory limit applied)',
                        error: null,
                    };
                }
                const bad = scenarios.filter((item) => item.stallsOrFailures > 0 || item.cgroupOomEvents > 0);
                if (bad.length > 0) {
                    throw new Error(`stalls/OOM in ${bad.map((item) => item.scenario).join(', ')}`);
                }
                const summary = scenarios
                    .map((item) => `${item.scenario}: rest=${item.zeroMissingRestMs ?? 'n/a'}ms, high=${item.cgroupHighEvents}`)
                    .join('; ');
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary,
                    error: null,
                };
            }
            case 'cargo-p07e-boundary': {
                const res = runCommandToLog({
                    command: 'cargo',
                    args: [
                        'test',
                        '--locked',
                        '--manifest-path',
                        join(projectRoot, 'native', 'Cargo.toml'),
                        '-p',
                        'evb-engine',
                        '--test',
                        'view',
                        'the_prepared_page_key_boundary_and_interned_appearances',
                    ],
                    env: options.env,
                    logFile: step.outputPath,
                    timeoutMs: 10 * 60 * 1000,
                });
                if (!res.ok) {
                    throw new Error(`exit ${res.status}`);
                }
                return {
                    id: step.id,
                    kind: step.kind,
                    title: step.title,
                    status: 'pass',
                    durationMs: Math.round(performance.now() - started),
                    outputPath: step.outputPath,
                    summary: '65,535/65,536/65,537 boundary & interned edit passed',
                    error: null,
                };
            }
            default:
                return assertNever(step.kind);
        }
    } catch (error) {
        return {
            id: step.id,
            kind: step.kind,
            title: step.title,
            status: 'fail',
            durationMs: Math.round(performance.now() - started),
            outputPath: step.outputPath,
            summary: 'Failed',
            error: getErrorMessage(error),
        };
    }
}

async function main() {
    const { values } = parseArgs({
        options: {
            out: { type: 'string' },
            binary: { type: 'string' },
            mode: { type: 'string', default: 'dry-run' },
            lane: { type: 'string' },
            'with-g09': { type: 'boolean', default: false },
            'skip-paired': { type: 'boolean', default: false },
            'skip-cargo': { type: 'boolean', default: false },
            'installer-dir': { type: 'string' },
            'manifest-only': { type: 'boolean', default: false },
        },
    });
    if (!values.out) {
        throw new Error('Pass --out DIR for the M25 sweep plan, logs and summary');
    }
    const mode = v.parse(v.picklist(M25_SWEEP_MODES), values.mode);
    const lane = values.lane ? v.parse(v.picklist(M25_SWEEP_LANES), values.lane) : detectSweepLane();
    const outDir = resolve(values.out);
    const binaryPath = values.binary ? resolve(values.binary) : '<PATH_TO_EVB_VIEWER_NEXT>';
    const gitSha = resolveGitSha();
    const installerDir = values['installer-dir'] ? resolve(values['installer-dir']) : null;

    const plan = buildM25SweepPlan({
        lane,
        mode,
        binaryPath,
        outDir,
        gitSha,
        skipPaired: values['skip-paired'],
        skipCargo: values['skip-cargo'],
        includeG09InDryRun: values['with-g09'],
        installerDir,
    });
    mkdirSync(outDir, { recursive: true });
    writeFileSync(join(outDir, 'm25-sweep-plan.json'), `${JSON.stringify(plan, null, 2)}\n`);

    if (values['manifest-only']) {
        console.log(JSON.stringify(plan, null, 2));
        return;
    }
    if (!values.binary || !existsSync(binaryPath)) {
        throw new Error(`Pass an existing --binary PATH (got '${binaryPath}')`);
    }
    if (lane === 'macos-arm64' && process.platform === 'darwin' && process.env.GITHUB_ACTIONS !== 'true') {
        const windowedRunnable = plan.steps.filter((step) => step.windowed && step.runnableNow);
        if (windowedRunnable.length > 0) {
            throw new Error('Refusing to run windowed native steps on local macOS (section 18 item 11)');
        }
    }

    const enginePath = resolvePinnedEngine(binaryPath);
    const binarySha256 = sha256File(binaryPath);
    const engineSha256 = sha256File(enginePath);
    const scratchDir = join(outDir, 'scratch');
    mkdirSync(scratchDir, { recursive: true });

    const ghRepo = resolveGithubRepoSlug();
    const env: NodeJS.ProcessEnv = {
        ...process.env,
        ...(ghRepo ? { GH_REPO: ghRepo } : {}),
        EVB_ENGINE_PATH: enginePath,
        TSX_TSCONFIG_PATH: join(projectRoot, 'tsconfig.scripts.json'),
    };

    const executions: IM25StepExecution[] = [];
    let pressureScenarios: IM25PressureScenarioSummary[] | null = null;
    for (const step of plan.steps) {
        console.log(`[m25-sweep] ${step.runnableNow ? 'RUN' : 'SKIP'} ${step.id}: ${step.title}`);
        const execution = await executeStep({
            step,
            binaryPath,
            outDir,
            scratchDir,
            env,
            dryRun: mode === 'dry-run',
            onPressure: (scenarios) => {
                pressureScenarios = scenarios;
            },
        });
        executions.push(execution);
        console.log(
            `[m25-sweep] ${execution.status.toUpperCase()} ${execution.id} (${(execution.durationMs / 1000).toFixed(1)}s): ${execution.summary}` +
                (execution.error ? ` — ${execution.error}` : ''),
        );
    }

    const pairedCases = parsePairedSummary(join(outDir, 'm01-paired'));
    const singleCases = parseSingleSummary(join(outDir, 'm01-native-smoke'));
    const softwareCases = [
        ...(parseSingleSummary(join(outDir, 'm01-lavapipe')) ?? []),
        ...(parseSingleSummary(join(outDir, 'm01-llvmpipe')) ?? []),
    ];
    const g09 = parseG09Summary(join(outDir, 'g09'));
    const installersFile = join(outDir, 'installers', 'installers.json');
    const stableInstallers = existsSync(installersFile)
        ? v.parse(installersJsonSchema, JSON.parse(readFileSync(installersFile, 'utf8')))
        : null;
    const localInstallers = scanLocalInstallers(installerDir);
    const installers: IM25InstallerSummary | null =
        stableInstallers || installerDir
            ? {
                  stableRelease: stableInstallers?.release ?? null,
                  stableWindowsX64Bytes: stableInstallers?.installers['windows-x64']?.size ?? null,
                  ...localInstallers,
              }
            : null;

    const evalInput = {
        lane,
        mode,
        steps: executions,
        pairedCases,
        singleCases,
        softwareCases: softwareCases.length > 0 ? softwareCases : null,
        g09,
        installers,
        pressureScenarios,
    };
    const targets = evaluateM25Targets(evalInput);
    const workloads = evaluateM25Workloads(evalInput);
    const passed = executions.every((step) => step.status !== 'fail') && targets.every((target) => target.status !== 'fail');

    const report: IM25SweepReport = {
        generatedAt: new Date().toISOString(),
        lane,
        mode,
        gitSha,
        binaryPath,
        binarySha256,
        enginePath,
        engineSha256,
        steps: executions,
        workloads,
        targets,
        section18: M25_SECTION_18_ITEMS,
        crossLaneCommands: plan.crossLaneCommands,
        passed,
    };
    const markdown = formatM25SweepMarkdown(report);
    writeFileSync(join(outDir, 'm25-sweep-report.json'), `${JSON.stringify(report, null, 2)}\n`);
    writeFileSync(join(outDir, 'm25-sweep-report.md'), markdown);
    console.log(`\n${markdown}`);
    if (!passed) {
        process.exitCode = 1;
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    await main().catch((error: unknown) => {
        console.error(getErrorMessage(error));
        process.exitCode = 1;
    });
}
