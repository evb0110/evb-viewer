import { arch, release } from 'node:os';
import type { IRunRecord } from '@scripts/diagnostics/desktopBaseline';
import type { IProcessTreeMemorySample } from '@scripts/diagnostics/processTreeMemory';

export const WARM_RUNS = 5;
export const P05_JUMPS = [17, 80, 1] as const;

export function median(values: readonly number[]) {
    const sorted = [...values].sort((a, b) => a - b);
    const middle = Math.floor(sorted.length / 2);
    return sorted.length === 0 ? null : sorted.length % 2 === 1 ? sorted[middle]! : (sorted[middle - 1]! + sorted[middle]!) / 2;
}

export const METRICS = {
    firstSignalMs: { label: 'Process start to app signal (ms)', read: (run: IRunRecord) => run.firstSignal?.msFromProcessStart ?? null },
    firstContentMiB: { label: 'Memory at first content (MiB)', read: (run: IRunRecord) => mib(run.memory.firstContent) },
    busyPeakMiB: { label: 'Memory busy peak (MiB)', read: (run: IRunRecord) => mib(run.memory.busyPeak) },
    settled45sMiB: { label: 'Memory 45 s after last input (MiB)', read: (run: IRunRecord) => mib(run.memory.settled45s) },
    longestBlankOrStaleMs: {
        label: 'Longest blank or stale interval (ms)',
        read: (run: IRunRecord) => run.blankOrStale?.longestMs ?? null,
    },
    longestBlankOnlyMs: {
        label: 'Longest blank interval, stale excluded (ms)',
        read: (run: IRunRecord) => run.blankOrStale?.longestBlankOnlyMs ?? null,
    },
    slowestJumpMs: {
        label: 'Slowest jump to correct page (ms)',
        read: (run: IRunRecord) => (run.jumps.length > 0 ? Math.max(...run.jumps.map((jump) => jump.ms)) : null),
    },
} as const satisfies Readonly<Record<string, { label: string; read: (run: IRunRecord) => number | null }>>;

export function mib(sample: IProcessTreeMemorySample | null) {
    return sample ? Math.round((sample.bytes / 1024 / 1024) * 10) / 10 : null;
}

/** Renderer is the requested native route. Electron always uses its ordinary M01 routing. */
export type TPilotLane =
    | { readonly platform: 'linux'; readonly display: 'x11' | 'wayland'; readonly renderer: 'default' | 'lavapipe' | 'llvmpipe' }
    | { readonly platform: 'darwin' }
    | { readonly platform: 'win32'; readonly finalBatch: true };

/** The display server GPUI picks on Linux: Wayland whenever its socket is named. */
export function pilotDisplay() {
    return process.env.WAYLAND_DISPLAY ? 'wayland' : process.env.DISPLAY ? 'x11' : null;
}

type TRenderer = Extract<TPilotLane, { platform: 'linux' }>['renderer'];

/** The lane this host is. Software renderers are Mesa routes and exist only on Linux. */
export function currentPilotLane(renderer: TRenderer): TPilotLane {
    switch (process.platform) {
        case 'linux': {
            const display = pilotDisplay();
            if (!display) {
                throw new Error('No display server for the native pilot');
            }
            return { platform: 'linux', display, renderer };
        }
        case 'win32':
        case 'darwin':
            if (renderer !== 'default') {
                throw new Error('Software renderer routes are Linux lanes');
            }
            return process.platform === 'win32' ? { platform: 'win32', finalBatch: true } : { platform: 'darwin' };
        default:
            throw new Error(`No M07 lane for ${process.platform}`);
    }
}

/** The display server the native child must report on this lane. */
function expectedDisplay(target: TPilotLane) {
    return target.platform === 'linux' ? target.display : target.platform === 'win32' ? 'windows' : 'macos';
}

export function pilotLane(target: TPilotLane) {
    if (process.platform !== target.platform || arch() !== (target.platform === 'darwin' ? 'arm64' : 'x64')) {
        throw new Error('M07 requires the matching desktop measurement host');
    }
    if (target.platform === 'linux') {
        return `linux-x64-${target.display}-${target.renderer}`;
    }
    if (target.platform === 'win32') {
        if (!target.finalBatch || !(Number(release().split('.')[2]) >= 22000)) {
            throw new Error('D25 limits M07 to the final Windows 11 batch');
        }
        return 'windows-11-x64';
    }
    return 'macos-arm64';
}

interface IPair {
    readonly baseline: IRunRecord;
    readonly candidate: IRunRecord;
}

export interface INativeGraphicsObservation {
    readonly backend: string | null;
    readonly adapter: string | null;
    readonly software: boolean | null;
}

export function collectNativeGraphics(runs: readonly IRunRecord[]): INativeGraphicsObservation[] {
    const seen = new Set<string>();
    const observations: INativeGraphicsObservation[] = [];
    for (const run of runs) {
        if (run.app !== 'evb-viewer-next') {
            continue;
        }
        const backend = typeof run.environment.backend === 'string' ? run.environment.backend : null;
        const adapter = typeof run.environment.adapter === 'string' ? run.environment.adapter : null;
        const software = typeof run.environment.software === 'boolean' ? run.environment.software : null;
        if (backend === null && adapter === null && software === null) {
            continue;
        }
        const key = JSON.stringify([backend, adapter, software]);
        if (!seen.has(key)) {
            seen.add(key);
            observations.push({ backend, adapter, software });
        }
    }
    return observations;
}

export function invalidObservation(run: IRunRecord, target: TPilotLane) {
    if (run.failure) {
        return run.failure;
    }
    if (run.app === 'evb-viewer-next') {
        const elapsed = run.firstSignal?.msFromProcessStart;
        if (elapsed == null || !Number.isFinite(elapsed) || elapsed < 0) {
            return 'Missing or invalid native startup signal';
        }
        const { displayServer, backend, adapter, software } = run.environment;
        if (displayServer !== expectedDisplay(target) || !backend || !adapter) {
            return 'Unconfirmed display or graphics adapter';
        }
        if (
            target.platform === 'linux' &&
            target.renderer !== 'default' &&
            (software !== true ||
                typeof adapter !== 'string' ||
                !/l(?:lvm|ava)pipe/iu.test(adapter) ||
                backend !== (target.renderer === 'lavapipe' ? 'vulkan' : 'gl'))
        ) {
            return 'Unconfirmed software renderer';
        }
    }
    if (!run.memory.firstContent?.bytes || !run.memory.settled45s?.bytes || (run.caseId !== 'P01' && !run.memory.busyPeak?.bytes)) {
        return 'Missing process-tree memory';
    }
    if (run.caseId === 'P01') {
        return null;
    }
    if (!run.firstPageMatch?.pass || run.firstPageMatch.page !== 1) {
        return 'First page not confirmed';
    }
    if (
        run.caseId === 'P05' &&
        (run.environment.pageCount !== 80 ||
            run.jumps.length !== P05_JUMPS.length ||
            run.jumps.some(({ page, match, ms }, index) => page !== P05_JUMPS[index] || !match.pass || match.page !== page || ms < 0))
    ) {
        return 'Incomplete or incorrect DjVu jumps';
    }
    if (!run.measurementOverlap || Object.values(run.measurementOverlap).some(Boolean)) {
        return 'Capture isolation not confirmed';
    }
    const trace = run.blankOrStale;
    if (!trace?.sampleCount || trace.unrecovered || !run.memory.busySampleCount) {
        return 'Missing sampling or unrecovered frame';
    }
    if ((run.caseId === 'P02' && !trace.scrollRange.top) || (run.caseId === 'P04' && !trace.scrollRange.left)) {
        return 'No scroll or pan travel';
    }
    return null;
}

/** Keep the original run slots. In particular a failed launch never shifts its partner to the next block. */
export function comparePilotPairs(pairs: readonly IPair[], target: TPilotLane) {
    const counted = pairs.filter(({ baseline }) => !baseline.warmup);
    const failures = pairs.flatMap(({ baseline, candidate }) =>
        [baseline, candidate].flatMap((record) => {
            const reason = invalidObservation(record, target);
            return reason ? [{ app: record.app, run: record.run, warmup: record.warmup, reason }] : [];
        }),
    );
    const caseId = counted[0]!.baseline.caseId;
    const metrics = Object.entries(METRICS).flatMap(([key, metric]) => {
        if (
            (key === 'slowestJumpMs' && caseId !== 'P05') ||
            (caseId === 'P01' && (key === 'busyPeakMiB' || key === 'longestBlankOrStaleMs' || key === 'longestBlankOnlyMs'))
        ) {
            return [];
        }
        const read = (record: IRunRecord) => {
            const failed = failures.some((failure) => !failure.warmup && failure.run === record.run && failure.app === record.app);
            const value = metric.read(record);
            return !failed && value !== null && Number.isFinite(value) && value >= 0 ? value : null;
        };
        const raw = counted.map(({ baseline, candidate }) => {
            const a = read(baseline);
            const e = read(candidate);
            const valid = a !== null && e !== null;
            return { run: baseline.run, a, e, valid, ratio: valid && a > 0 ? e / a : null };
        });
        // Keep one-sided data (e.g. native DjVu startup) but never use it for a comparison.
        const aMedian = median(raw.flatMap(({ a }) => (a === null ? [] : [a])));
        const eMedian = median(raw.flatMap(({ e }) => (e === null ? [] : [e])));
        const matched = raw.filter((pair) => pair.valid).length;
        const ratios = raw.flatMap(({ ratio }) => (ratio === null ? [] : [ratio]));
        const pairedRatio = ratios.length === WARM_RUNS ? median(ratios) : null;
        // A zero baseline has no finite ratio. A new positive blank interval still needs investigation.
        const regression =
            aMedian !== null && eMedian !== null && (eMedian * 10 > aMedian * 11 || (pairedRatio !== null && pairedRatio > 1.1));
        return [
            {
                key,
                label: metric.label,
                raw,
                aMedian,
                eMedian,
                matched,
                pairedRatio,
                status: matched !== WARM_RUNS ? 'incomplete' : regression ? 'investigate' : 'within-screen',
            },
        ];
    });
    const nativeGraphics = collectNativeGraphics(counted.map(({ candidate }) => candidate));
    return { caseId, attempts: counted.length, failures, nativeGraphics, metrics };
}

export function formatPilotTable(lane: string, cases: readonly ReturnType<typeof comparePilotPairs>[]) {
    const lines = [
        `# M07 warm screen · ${lane}`,
        '',
        'Medians followed by raw values in run order. A dash means missing or invalid. Ratios require five nonzero baselines.',
        '',
        '| Case | Metric | Electron | Native | Pairs | Median E/A | Review |',
        '|---|---|---|---|---|---|---|',
    ];
    for (const { caseId, metrics, failures, attempts } of cases) {
        for (const metric of metrics) {
            const values = (side: 'a' | 'e') => metric.raw.map((sample) => sample[side] ?? '-').join(', ');
            const a = `${metric.aMedian ?? '-'} (${values('a')})`;
            const e = `${metric.eMedian ?? '-'} (${values('e')})`;
            lines.push(
                `| ${caseId} | ${metric.label} | ${a} | ${e} | ${metric.matched}/${attempts} | ${metric.pairedRatio?.toFixed(3) ?? '-'} | ${metric.status} |`,
            );
        }
        for (const failure of failures) {
            lines.push(
                `| ${caseId} | ${failure.app} ${failure.warmup ? 'warm-up' : 'run ' + failure.run} failed | | | | | See paired.json |`,
            );
        }
    }
    return `${lines.join('\n')}\n`;
}
