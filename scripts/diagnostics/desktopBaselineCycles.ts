/**
 * Quiet-mark sampling for M07. The native child writes one JSON line per mark
 * and then does nothing for a few seconds; the harness samples process-tree
 * memory inside that hold. G09 uses the M05 viewport's `--cycles` mode, and
 * the Windows teardown fact of section 4.2 uses `--teardown-check`.
 */
import { spawn } from 'node:child_process';
import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { once } from 'node:events';
import { delay } from 'es-toolkit/promise';
import * as v from 'valibot';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { killSpawnedProcessTree } from '@scripts/electron-run/electronRunProcessTree';
import { memoryMethodForPlatform, sampleProcessTreeMemory, type IProcessTreeMemorySample } from '@scripts/diagnostics/processTreeMemory';

const CYCLES = 10;

/**
 * Maximum allowed one-time warmup delta between `idle` and the post-warmup
 * closed baseline (`median(closed(2..4))`). Sized at ~2x the largest legitimate
 * warmup measured across platforms:
 * - Linux x64 X11: 8.2 MiB (M07), 8.09 MiB (N5 baseline), 8.07 MiB (N5 rerun)
 *   on empty-window teardown (one-time Mesa RADV LLVM `PassRegistry` + glibc
 *   `M_MMAP_THRESHOLD` warmup); 1.08–1.37 MiB (N5 / M10) to -3.33 MiB (M25)
 *   on reader teardown.
 * - Linux x64 Wayland: 3.9 MiB (M07).
 * - Windows 11 x64 (D3D11 on WARP): <= 0 (ended below idle in M07 and M10).
 * - Hosted macOS arm64 (Apple Paravirtual virtual GPU): grows +25%–+32%
 *   (~2.58 MiB/close in unmapped wired regions, already flagged by `grew`);
 *   physical macOS teardown is deferred to before M29.
 * Keeping this cap ensures a regression that retains a full window after the
 * first close (e.g. 40 MiB) and then stays flat is still flagged.
 */
export const TEARDOWN_WARMUP_MAX_BYTES = 16 * 1024 * 1024;
const eventSchema = v.object({ event: v.string() });
const ledgerSchema = v.object({ empty: v.boolean(), cpu: v.number(), gpu: v.number(), leases: v.number() });
const cycleSchema = v.object({ cycle: v.number(), t: v.number(), ledger: ledgerSchema });
const readerSchema = v.object({
    frames: v.pipe(v.number(), v.integer(), v.minValue(1)),
    ledger: v.object({
        ...ledgerSchema.entries,
        windows: v.number(),
        share: v.number(),
        pool: v.tuple([v.number(), v.number()]),
    }),
});
const teardownSchema = v.object({
    phase: v.picklist(['idle', 'open', 'closed']),
    cycle: v.pipe(v.number(), v.integer(), v.minValue(0)),
    t: v.number(),
    windows: v.optional(v.number()),
    readers: v.optional(v.array(readerSchema)),
});

interface IMarked<TMark> {
    readonly mark: TMark;
    readonly memory: IProcessTreeMemorySample;
}

function medianOfThree(values: readonly number[]) {
    return [...values].sort((a, b) => a - b)[1]!;
}

/**
 * G09 growth from the median of cycles 2–4 to the median of cycles 8–10, more
 * than 10% to investigate. Single samples let one cycle's working-set dip trip
 * the rule: on Windows cycle 3 fell 4 MiB below its neighbours in every series (M07).
 */
function cycleGrowth(bytesByCycle: readonly number[]) {
    const early = medianOfThree(bytesByCycle.slice(1, 4));
    const late = medianOfThree(bytesByCycle.slice(7, 10));
    return { early, late, growthPercent: ((late - early) * 100) / early, grew: late * 10 > early * 11 };
}

export function evaluateCycles(samples: readonly IMarked<v.InferOutput<typeof cycleSchema>>[]) {
    if (samples.length !== CYCLES || samples.some(({ mark, memory }, i) => mark.cycle !== i + 1 || !(memory.bytes > 0))) {
        throw new Error('Expected ten ordered quiescent process-tree samples');
    }
    const retained = samples.filter(({ mark: { ledger } }) => !ledger.empty || ledger.cpu || ledger.gpu || ledger.leases);
    const { growthPercent, grew } = cycleGrowth(samples.map(({ memory }) => memory.bytes));
    return {
        growthPercent,
        retainedCycles: retained.map(({ mark }) => mark.cycle),
        investigate: grew || retained.length > 0,
    };
}

/**
 * Memory returns when closing the second window gives back what opening it
 * took, cycle after cycle: the one-time warmup (`warmupBaseline - idle`) stays
 * within `TEARDOWN_WARMUP_MAX_BYTES`, the after-close samples follow the G09
 * rule of `cycleGrowth` (cycles 2–4 vs 8–10, past one-time swapchain/LLVM/glibc
 * arena warmup), and the late closes (median of cycles 8–10) keep at most half
 * of what the late opens (median of cycles 8–10) added above that same
 * post-warmup closed baseline (`early`, median of cycles 2–4). Using the
 * cycles 8–10 median also prevents a single-cycle shared-page PSS step (for
 * example another process exiting on a shared Linux host) from tripping the
 * rule without sustained retention.
 */
export function evaluateTeardown(samples: readonly IMarked<v.InferOutput<typeof teardownSchema>>[], reader = false) {
    const expected = [
        ['idle', 0],
        ...Array.from({ length: CYCLES }, (_, i) => [
            ['open', i + 1],
            ['closed', i + 1],
        ]).flat(),
    ] as const;
    if (
        samples.length !== expected.length ||
        samples.some(({ mark, memory }, i) => mark.phase !== expected[i]![0] || mark.cycle !== expected[i]![1] || !(memory.bytes > 0)) ||
        samples.some(({ mark }) => mark.phase === 'closed' && mark.windows !== 1)
    ) {
        throw new Error('Expected an idle sample and ten ordered open and close samples with one window left');
    }
    const bytes = (phase: 'open' | 'closed', cycle: number) => samples[phase === 'open' ? 2 * cycle - 1 : 2 * cycle]!.memory.bytes;
    const idle = samples[0]!.memory.bytes;
    const closedByCycle = Array.from({ length: CYCLES }, (_, i) => bytes('closed', i + 1));
    const openByCycle = Array.from({ length: CYCLES }, (_, i) => bytes('open', i + 1));
    const { early: warmupBaseline, late: lateClosed, growthPercent, grew } = cycleGrowth(closedByCycle);
    const warmupDeltaBytes = warmupBaseline - idle;
    const warmupExceeded = warmupDeltaBytes > TEARDOWN_WARMUP_MAX_BYTES;
    const lateOpen = medianOfThree(openByCycle.slice(7, 10));
    const keptFraction = (lateClosed - warmupBaseline) / Math.max(1, lateOpen - warmupBaseline);
    const retained = reader ? checkReaders(samples) : [];
    return {
        idleBytes: idle,
        warmupBaselineBytes: warmupBaseline,
        warmupDeltaBytes,
        maxWarmupDeltaBytes: TEARDOWN_WARMUP_MAX_BYTES,
        perCycle: Array.from({ length: CYCLES }, (_, i) => ({
            cycle: i + 1,
            openedBytes: bytes('open', i + 1) - idle,
            keptBytes: bytes('closed', i + 1) - idle,
        })),
        growthPercent,
        keptFraction,
        ...(reader && { retainedPoolCycles: retained }),
        investigate: grew || keptFraction > 0.5 || warmupExceeded || retained.length > 0,
    };
}

/** Keep the process measurement independent of the tile accounts. A missing
 * paint invalidates the sample. A retained account is an investigation. */
function checkReaders(samples: readonly IMarked<v.InferOutput<typeof teardownSchema>>[]) {
    const retained: number[] = [];
    const idle = samples[0]?.mark.readers?.[0]?.ledger;
    let previousFrames = 0;
    for (const { mark } of samples) {
        const { readers, phase, cycle } = mark;
        const expected = phase === 'open' ? 2 : 1;
        const first = readers?.[0];
        if (
            !idle ||
            !first ||
            !readers ||
            readers.length !== expected ||
            mark.windows !== expected ||
            readers.some(({ ledger }) => ledger.empty || ledger.cpu <= 0 || ledger.gpu <= 0 || ledger.leases <= 0) ||
            (phase === 'closed' && first.frames <= previousFrames)
        ) {
            throw new Error(`Missing painted reader at ${phase} ${cycle}`);
        }
        previousFrames = first.frames;
        const cpu = readers.reduce((total, { ledger }) => total + ledger.cpu, 0);
        const gpu = readers.reduce((total, { ledger }) => total + ledger.gpu, 0);
        if (
            readers.some(({ ledger }) => ledger.windows !== expected || ledger.pool[0] !== cpu || ledger.pool[1] !== gpu) ||
            (phase === 'closed' &&
                (first.ledger.share !== idle.share || cpu > idle.cpu || gpu > idle.gpu || first.ledger.leases > idle.leases))
        ) {
            retained.push(cycle);
        }
    }
    return retained;
}

/** Never backfill a missed sample: a mark followed by more output fails the run. */
async function sampleQuietMarks<TMark>(options: {
    binary: string;
    args: readonly string[];
    log: string;
    directory: string;
    readMark: (event: string, line: unknown) => TMark | null;
    failures: readonly string[];
    done: string;
    timeoutMs: number;
}) {
    const samples: IMarked<TMark>[] = [];
    const child = spawn(options.binary, options.args, { stdio: 'ignore' });
    const report = join(options.directory, 'samples.json');
    const save = (outcome: object) => {
        // The producer can read the previous sample while this one is being written.
        const pending = report + '.tmp';
        writeFileSync(pending, `${JSON.stringify({ method: memoryMethodForPlatform(), samples, ...outcome }, null, 2)}\n`);
        renameSync(pending, report);
    };
    try {
        await once(child, 'spawn');
        const deadline = performance.now() + options.timeoutMs;
        let offset = 0;
        let done = false;
        while (performance.now() < deadline) {
            const text = existsSync(options.log) ? readFileSync(options.log, 'utf8') : '';
            // A line may still be in progress. Consume complete lines only.
            const last = text.lastIndexOf('\n') + 1;
            while (offset < last) {
                const end = text.indexOf('\n', offset);
                const line: unknown = JSON.parse(text.slice(offset, end));
                offset = end + 1;
                const { event } = v.parse(eventSchema, line);
                if (options.failures.includes(event)) {
                    throw new Error(`Native child reported ${event}: ${JSON.stringify(line)}`);
                }
                const mark = options.readMark(event, line);
                if (mark !== null) {
                    const memory = await sampleProcessTreeMemory(child.pid!);
                    if (child.exitCode !== null || child.signalCode !== null || readFileSync(options.log, 'utf8').length !== offset) {
                        throw new Error(`Missed the quiet interval after mark ${samples.length + 1}`);
                    }
                    samples.push({ mark, memory });
                    save({ complete: false });
                }
                if (event === options.done) {
                    done = true;
                }
            }
            if (child.exitCode !== null || child.signalCode !== null) {
                if (child.exitCode !== 0 || !done) {
                    throw new Error('Native child exited without a clean completion');
                }
                return samples;
            }
            await delay(50);
        }
        throw new Error(`Native child did not finish within ${options.timeoutMs / 1000} s`);
    } catch (error) {
        save({ complete: false, failure: getErrorMessage(error) });
        throw error;
    } finally {
        if (child.pid && child.exitCode === null && child.signalCode === null) {
            await killSpawnedProcessTree(child, 1500);
        }
    }
}

/** M05 logs a mark 1.5 s after draining, then stays quiet for 4 s. */
export async function measureDesktopCycles(binary: string, documentPath: string, directory: string) {
    const log = join(directory, 'viewport.jsonl');
    const samples = await sampleQuietMarks({
        binary,
        args: ['--log', log, '--cycles', String(CYCLES), documentPath],
        log,
        directory,
        readMark: (event, line) => (event === 'cycle' ? v.parse(cycleSchema, line) : null),
        failures: ['open-failed', 'engine-error', 'restart'],
        done: 'script-done',
        timeoutMs: 300_000,
    });
    const result = evaluateCycles(samples);
    writeFileSync(
        join(directory, 'cycles.json'),
        `${JSON.stringify({ method: memoryMethodForPlatform(), samples, complete: true, ...result }, null, 2)}\n`,
    );
    return result;
}

/** Section 4.2: close a second window while the first idles, ten times. */
export async function measureDesktopTeardown(binary: string, directory: string, documents?: readonly [string, string]) {
    const log = join(directory, 'teardown.jsonl');
    const samples = await sampleQuietMarks({
        binary,
        args: documents
            ? ['--reader-teardown', String(CYCLES), '--log', log, '--', ...documents]
            : ['--teardown-check', log, String(CYCLES)],
        log,
        directory,
        readMark: (event, line) => (event === 'teardown' ? v.parse(teardownSchema, line) : null),
        failures: ['failed'],
        done: 'done',
        timeoutMs: 400_000,
    });
    const result = evaluateTeardown(samples, documents !== undefined);
    writeFileSync(
        join(directory, 'teardown.json'),
        `${JSON.stringify({ method: memoryMethodForPlatform(), samples, complete: true, ...result }, null, 2)}\n`,
    );
    return result;
}
