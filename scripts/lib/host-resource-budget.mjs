import { readFileSync } from 'node:fs';
import { availableParallelism, totalmem } from 'node:os';
import path from 'node:path';
import process from 'node:process';

const BYTES_PER_MIB = 1024 * 1024;
const MIN_MEMORY_BUDGET_MB = 512;

// Memory thresholds (MiB) calibrated against measured peaks in this repository:
// - ts7 (`tests/tsconfig.json`) peaks at 4.8 GiB default, 3.3 GiB with `--checkers 1` + `GOGC=50`
// - `vue-tsc` peaks at 1.2 GiB (root) + 0.7 GiB (landing)
// - `depcruise` peaks at 1.6 GiB
// - Vitest `test:unit` peaks at 4.7-6.5 GiB unconstrained, ~2.3-3.1 GiB at 2-4 workers
// - `agent-env --mem 6G` sets Linux cgroup `MemoryMax=9 GiB` (9216 MiB)
const TINY_MEMORY_MB = 4_096;
const SMALL_MEMORY_MB = 7_168;
const MEDIUM_MEMORY_MB = 10_240;
const SERIALIZE_HEAVY_THRESHOLD_MB = 12_288;
const MODERATE_MEMORY_MB = 14_336;
const LARGE_CHECKER_MEMORY_MB = 16_384;

/**
 * @typedef {{
 *   cargoBuildJobs: number | null,
 *   cpuCount: number,
 *   isCgroupConstrained: boolean,
 *   memoryLimitMb: number,
 *   nativeIntegrationMaxWorkers: number,
 *   rustTestThreads: number | null,
 *   strictBuildNodeHeapMb: number,
 *   strictBuildParallelPhase2: boolean,
 *   ts7Checkers: number | null,
 *   ts7GoGc: string | null,
 *   ts7Workers: number,
 *   typecheckNodeHeapMb: number,
 *   typecheckParallelPhases: boolean,
 *   verifySerializeHeavyChecks: boolean,
 *   vitestMaxWorkers: number,
 * }} IHostResourceBudget
 */

/**
 * @typedef {{
 *   availableParallelism?: number,
 *   cgroupMemoryLimitBytes?: number | null,
 *   constrainedMemoryBytes?: number,
 *   env?: NodeJS.ProcessEnv,
 *   memoryBudgetMb?: number,
 *   platform?: NodeJS.Platform,
 *   totalMemoryBytes?: number,
 * }} IHostResourceBudgetOptions
 */

/** @param {string | undefined} raw @returns {number | null} */
export function parsePositiveInteger(raw) {
    if (typeof raw !== 'string') {
        return null;
    }
    const trimmed = raw.trim();
    if (!/^\d+$/u.test(trimmed)) {
        return null;
    }
    const parsed = Number.parseInt(trimmed, 10);
    return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
}

/**
 * Parses `--maxWorkers` / `--max-workers` from Vitest CLI arguments, requiring
 * a strict positive integer (rejecting trailing garbage such as `1foo`).
 *
 * @param {readonly string[]} cliArgs
 * @returns {number | null}
 */
export function parseVitestMaxWorkersArg(cliArgs) {
    for (let index = 0; index < cliArgs.length; index += 1) {
        const arg = cliArgs[index] ?? '';
        const equalsMatch = arg.match(/^--max-?[Ww]orkers=(.+)$/u);
        const rawValue = equalsMatch ? equalsMatch[1] : arg === '--maxWorkers' || arg === '--max-workers' ? cliArgs[index + 1] : undefined;
        if (rawValue === undefined) {
            continue;
        }
        const parsed = parsePositiveInteger(rawValue);
        if (parsed !== null) {
            return parsed;
        }
    }
    return null;
}

/**
 * agent-env exports the same booking to each nested tool. Outside a booking
 * each variable keeps its usual per-process meaning.
 * @param {NodeJS.ProcessEnv} env
 * @param {'CARGO_BUILD_JOBS' | 'GOMAXPROCS'} key
 */
export function bookedWorkers(env, key) {
    return env.AGENT_ENV_BOOKED === '1' ? parsePositiveInteger(env[key]) : null;
}

/** @param {string} raw @param {number} totalMemoryBytes @returns {number | null} */
function parseCgroupLimitBytes(raw, totalMemoryBytes) {
    const trimmed = raw.trim();
    if (!trimmed || trimmed === 'max') {
        return null;
    }
    if (!/^\d+$/u.test(trimmed)) {
        return null;
    }
    const value = Number(trimmed);
    if (!Number.isFinite(value) || value <= 0) {
        return null;
    }
    // Linux cgroup v1 represents unlimited as ~2^63; ignore any limit at or above host RAM.
    if (totalMemoryBytes > 0 && value >= totalMemoryBytes) {
        return null;
    }
    return value;
}

/**
 * Reads the tightest finite Linux cgroup memory limit (`memory.max` / `memory.high`
 * along the cgroup v2 ancestor chain, or cgroup v1 `memory.limit_in_bytes`).
 *
 * @param {{
 *   cgroupProcPath?: string,
 *   cgroupRoot?: string,
 *   platform?: NodeJS.Platform,
 *   readText?: (filePath: string) => string,
 *   totalMemoryBytes?: number,
 * }} [options]
 * @returns {number | null}
 */
export function readCgroupMemoryLimitBytes({
    cgroupProcPath = '/proc/self/cgroup',
    cgroupRoot = '/sys/fs/cgroup',
    platform = process.platform,
    readText = (filePath) => readFileSync(filePath, 'utf8'),
    totalMemoryBytes = totalmem(),
} = {}) {
    if (platform !== 'linux') {
        return null;
    }

    /** @type {string} */
    let procCgroup;
    try {
        procCgroup = readText(cgroupProcPath);
    } catch {
        return null;
    }

    /** @type {number | null} */
    let minLimit = null;
    const considerFile = (/** @type {string} */ filePath) => {
        try {
            const parsed = parseCgroupLimitBytes(readText(filePath), totalMemoryBytes);
            if (parsed !== null && (minLimit === null || parsed < minLimit)) {
                minLimit = parsed;
            }
        } catch {
            // File may not exist or be unreadable at this cgroup level.
        }
    };

    const v2Match = /^0::(.*)$/mu.exec(procCgroup);
    if (v2Match) {
        const rawRelative = (v2Match[1] ?? '').trim();
        const segments = rawRelative
            .split('/')
            .map((segment) => segment.trim())
            .filter((segment) => segment.length > 0 && segment !== '.' && segment !== '..');
        for (let depth = segments.length; depth >= 0; depth -= 1) {
            const dir = depth === 0 ? cgroupRoot : path.posix.join(cgroupRoot, ...segments.slice(0, depth));
            considerFile(path.posix.join(dir, 'memory.max'));
            considerFile(path.posix.join(dir, 'memory.high'));
        }
        return minLimit;
    }

    const v1Match = /^\d+:[^:\n]*\bmemory\b[^:\n]*:(.*)$/mu.exec(procCgroup);
    if (v1Match) {
        const rawRelative = (v1Match[1] ?? '').trim();
        const segments = rawRelative
            .split('/')
            .map((segment) => segment.trim())
            .filter((segment) => segment.length > 0 && segment !== '.' && segment !== '..');
        for (let depth = segments.length; depth >= 0; depth -= 1) {
            const dir =
                depth === 0 ? path.posix.join(cgroupRoot, 'memory') : path.posix.join(cgroupRoot, 'memory', ...segments.slice(0, depth));
            considerFile(path.posix.join(dir, 'memory.limit_in_bytes'));
        }
    }

    return minLimit;
}

/** @returns {number} */
function readProcessConstrainedMemoryBytes() {
    if (typeof process.constrainedMemory !== 'function') {
        return 0;
    }
    try {
        const value = process.constrainedMemory();
        return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
    } catch {
        return 0;
    }
}

/** @param {number} memoryLimitMb @param {number} cpuCount @returns {number} */
function computeVitestMaxWorkers(memoryLimitMb, cpuCount) {
    const cpuCap = Math.max(1, cpuCount - 1);
    /** @type {number} */
    let memoryCap;
    if (memoryLimitMb <= TINY_MEMORY_MB) {
        memoryCap = 1;
    } else if (memoryLimitMb <= SMALL_MEMORY_MB) {
        memoryCap = 2;
    } else if (memoryLimitMb <= MEDIUM_MEMORY_MB) {
        memoryCap = 3;
    } else if (memoryLimitMb <= MODERATE_MEMORY_MB) {
        memoryCap = 4;
    } else {
        memoryCap = Math.min(8, Math.max(4, Math.floor(memoryLimitMb / 2_048)));
    }
    return Math.max(1, Math.min(cpuCap, memoryCap));
}

/** @param {number} memoryLimitMb @param {number} cpuCount @returns {number} */
function computeTs7Workers(memoryLimitMb, cpuCount) {
    if (memoryLimitMb <= MEDIUM_MEMORY_MB) {
        return 1;
    }
    const halfCpus = Math.max(1, Math.floor(cpuCount / 2));
    if (memoryLimitMb <= MODERATE_MEMORY_MB) {
        return Math.min(2, halfCpus);
    }
    return Math.max(2, Math.min(4, halfCpus));
}

/** @param {number} memoryLimitMb @returns {number | null} */
function computeTs7Checkers(memoryLimitMb) {
    if (memoryLimitMb <= MEDIUM_MEMORY_MB) {
        return 1;
    }
    if (memoryLimitMb <= LARGE_CHECKER_MEMORY_MB) {
        return 2;
    }
    return null;
}

/** @param {number} memoryLimitMb @returns {number} */
function computeTypecheckNodeHeapMb(memoryLimitMb) {
    if (memoryLimitMb <= TINY_MEMORY_MB) {
        return 2_560;
    }
    if (memoryLimitMb <= SMALL_MEMORY_MB) {
        return 3_584;
    }
    return 4_096;
}

/** @param {number} memoryLimitMb @returns {number} */
function computeStrictBuildNodeHeapMb(memoryLimitMb) {
    if (memoryLimitMb <= SMALL_MEMORY_MB) {
        return 4_096;
    }
    if (memoryLimitMb <= MEDIUM_MEMORY_MB) {
        return 4_608;
    }
    return 6_144;
}

/** @param {number} memoryLimitMb @param {number} cpuCount @returns {number | null} */
function computeCargoParallelism(memoryLimitMb, cpuCount) {
    if (memoryLimitMb <= TINY_MEMORY_MB) {
        return 1;
    }
    if (memoryLimitMb <= SMALL_MEMORY_MB) {
        return Math.min(cpuCount, 2);
    }
    if (memoryLimitMb <= MEDIUM_MEMORY_MB) {
        return Math.min(cpuCount, 3);
    }
    if (memoryLimitMb <= MODERATE_MEMORY_MB) {
        return Math.min(cpuCount, 4);
    }
    return null;
}

/**
 * Resolves the effective memory and parallelism budget for test, typecheck,
 * lint, Rust, and build scripts on the current machine or container.
 *
 * @param {IHostResourceBudgetOptions} [options]
 * @returns {IHostResourceBudget}
 */
export function resolveHostResourceBudget(options = {}) {
    const env = options.env ?? process.env;
    const platform = options.platform ?? process.platform;
    const cpuCount = Math.max(1, Math.trunc(options.availableParallelism ?? availableParallelism()) || 1);
    const totalMemoryBytes = options.totalMemoryBytes ?? totalmem();
    const constrainedMemoryBytes = options.constrainedMemoryBytes ?? readProcessConstrainedMemoryBytes();
    const cgroupMemoryLimitBytes =
        options.cgroupMemoryLimitBytes !== undefined
            ? options.cgroupMemoryLimitBytes
            : readCgroupMemoryLimitBytes({ platform, totalMemoryBytes });

    const explicitBudgetMb =
        typeof options.memoryBudgetMb === 'number' && Number.isFinite(options.memoryBudgetMb) && options.memoryBudgetMb > 0
            ? Math.trunc(options.memoryBudgetMb)
            : parsePositiveInteger(env.EVB_MEMORY_BUDGET_MB);

    /** @type {number} */
    let memoryLimitMb;
    let isCgroupConstrained = false;
    if (explicitBudgetMb !== null) {
        memoryLimitMb = Math.max(MIN_MEMORY_BUDGET_MB, explicitBudgetMb);
    } else {
        let effectiveBytes = totalMemoryBytes;
        for (const candidate of [constrainedMemoryBytes, cgroupMemoryLimitBytes]) {
            if (typeof candidate === 'number' && Number.isFinite(candidate) && candidate > 0 && candidate < effectiveBytes) {
                effectiveBytes = candidate;
                isCgroupConstrained = true;
            }
        }
        memoryLimitMb = Math.max(MIN_MEMORY_BUDGET_MB, Math.floor(effectiveBytes / BYTES_PER_MIB));
    }

    const vitestMaxWorkers = computeVitestMaxWorkers(memoryLimitMb, cpuCount);
    const cargoParallelism = computeCargoParallelism(memoryLimitMb, cpuCount);

    return {
        cargoBuildJobs: cargoParallelism,
        cpuCount,
        isCgroupConstrained,
        memoryLimitMb,
        nativeIntegrationMaxWorkers: Math.min(3, vitestMaxWorkers),
        rustTestThreads: cargoParallelism,
        strictBuildNodeHeapMb: computeStrictBuildNodeHeapMb(memoryLimitMb),
        strictBuildParallelPhase2: memoryLimitMb > MEDIUM_MEMORY_MB,
        ts7Checkers: computeTs7Checkers(memoryLimitMb),
        ts7GoGc: memoryLimitMb <= MEDIUM_MEMORY_MB ? '50' : null,
        ts7Workers: computeTs7Workers(memoryLimitMb, cpuCount),
        typecheckNodeHeapMb: computeTypecheckNodeHeapMb(memoryLimitMb),
        typecheckParallelPhases: memoryLimitMb > SERIALIZE_HEAVY_THRESHOLD_MB,
        // Vitest, Cargo and the compilers each inherit the whole reservation.
        verifySerializeHeavyChecks: memoryLimitMb <= SERIALIZE_HEAVY_THRESHOLD_MB || env.AGENT_ENV_BOOKED === '1',
        vitestMaxWorkers,
    };
}
