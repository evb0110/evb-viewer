/**
 * Local-only WASM job telemetry. Records hold durations, byte/call counters
 * and a trap location, nothing that names a document, path, query or error.
 * They stay in an in-process ring and never reach logs, Sentry or IPC results.
 */

export const WASM_JOB_TELEMETRY_VERSION = 1;
export const WASM_JOB_TELEMETRY_MAX_PHASE_MS = 24 * 60 * 60 * 1_000;

export const WASM_JOB_TELEMETRY_ENGINES = ['page-ops', 'qpdf', 'search'] as const;
export const WASM_JOB_TELEMETRY_HOSTS = ['desktop', 'browser'] as const;
export const WASM_JOB_TELEMETRY_OUTCOMES = ['ok', 'native-error', 'trap', 'canceled', 'timeout', 'startup-error', 'worker-exit'] as const;
export const WASM_JOB_PHASES = ['queueMs', 'downloadMs', 'compileReadyMs', 'instantiateMs', 'executeMs', 'releaseMs'] as const;
export const WASM_JOB_IO_COUNTERS = [
    'hostReadCalls',
    'hostReadBytes',
    'hostWriteCalls',
    'hostWriteBytes',
    'physicalReadCalls',
    'physicalReadBytes',
    'physicalWriteCalls',
    'physicalWriteBytes',
    'readAheadBytes',
    'overlapReadBytes',
] as const;

export type TWasmJobTelemetryEngine = (typeof WASM_JOB_TELEMETRY_ENGINES)[number];
export type TWasmJobTelemetryHost = (typeof WASM_JOB_TELEMETRY_HOSTS)[number];
export type TWasmJobTelemetryOutcome = (typeof WASM_JOB_TELEMETRY_OUTCOMES)[number];
export type TWasmJobPhase = (typeof WASM_JOB_PHASES)[number];
export type TWasmJobIoCounter = (typeof WASM_JOB_IO_COUNTERS)[number];

export interface IWasmJobIoCounts {
    hostReadCalls: number;
    hostReadBytes: number;
    hostWriteCalls: number;
    hostWriteBytes: number;
    physicalReadCalls: number;
    physicalReadBytes: number;
    physicalWriteCalls: number;
    physicalWriteBytes: number;
    readAheadBytes: number;
    overlapReadBytes: number;
}

export interface IWasmJobPhases {
    queueMs: number | null;
    downloadMs: number | null;
    compileReadyMs: number | null;
    instantiateMs: number | null;
    executeMs: number | null;
    releaseMs: number | null;
}

export interface IWasmJobTrap {
    functionIndex: number;
    moduleOffset: number;
}

export interface IWasmJobTelemetry {
    version: typeof WASM_JOB_TELEMETRY_VERSION;
    engine: TWasmJobTelemetryEngine;
    host: TWasmJobTelemetryHost;
    outcome: TWasmJobTelemetryOutcome;
    phases: IWasmJobPhases;
    io: IWasmJobIoCounts | null;
    trap: IWasmJobTrap | null;
}

/** What a worker measured for one request, carried in its terminal reply. */
export interface IWasmJobWorkerSummary {
    phases: IWasmJobPhases;
    io: IWasmJobIoCounts | null;
    /** Whether the engine call ended in a real WebAssembly trap, even when its location was not parseable. */
    trapped: boolean;
    trap: IWasmJobTrap | null;
}

/** Local-only I/O amplification ratios; null when the denominator is zero or no I/O was observed. */
export interface IWasmJobIoRatios {
    physicalPerHostRead: number | null;
    physicalPerHostWrite: number | null;
    readAheadPerPhysicalRead: number | null;
    overlapPerHostRead: number | null;
}

const MAX_UINT32 = 0xffff_ffff;

function readOwn(source: object, key: string): unknown {
    const descriptor = Object.getOwnPropertyDescriptor(source, key);
    return descriptor !== undefined && 'value' in descriptor ? descriptor.value : undefined;
}

function isPlainRecord(value: unknown): value is object {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        return false;
    }
    const prototype = Object.getPrototypeOf(value) as unknown;
    return prototype === Object.prototype || prototype === null;
}

function readEnum<T extends string>(allowed: readonly T[], value: unknown): T | null {
    for (const candidate of allowed) {
        if (value === candidate) {
            return candidate;
        }
    }
    return null;
}

/** Rounds to microseconds and caps at 24 h; anything else becomes null. */
export function sanitizeWasmJobDurationMs(value: unknown): number | null {
    if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
        return null;
    }
    return Math.round(Math.min(value, WASM_JOB_TELEMETRY_MAX_PHASE_MS) * 1_000) / 1_000;
}

function sanitizeCounter(value: unknown): number | null {
    if (typeof value !== 'number' || !Number.isInteger(value) || value < 0) {
        return null;
    }
    return Math.min(value, Number.MAX_SAFE_INTEGER);
}

function sanitizePhases(value: unknown): IWasmJobPhases | null {
    if (!isPlainRecord(value)) {
        return null;
    }
    return {
        queueMs: sanitizeWasmJobDurationMs(readOwn(value, 'queueMs')),
        downloadMs: sanitizeWasmJobDurationMs(readOwn(value, 'downloadMs')),
        compileReadyMs: sanitizeWasmJobDurationMs(readOwn(value, 'compileReadyMs')),
        instantiateMs: sanitizeWasmJobDurationMs(readOwn(value, 'instantiateMs')),
        executeMs: sanitizeWasmJobDurationMs(readOwn(value, 'executeMs')),
        releaseMs: sanitizeWasmJobDurationMs(readOwn(value, 'releaseMs')),
    };
}

/** A sample with any non-counter field is unreliable as a whole and becomes null. */
function sanitizeIo(value: unknown): IWasmJobIoCounts | null {
    if (!isPlainRecord(value)) {
        return null;
    }
    const counts = {} as IWasmJobIoCounts;
    for (const key of WASM_JOB_IO_COUNTERS) {
        const counter = sanitizeCounter(readOwn(value, key));
        if (counter === null) {
            return null;
        }
        counts[key] = counter;
    }
    return counts;
}

function sanitizeTrap(value: unknown): IWasmJobTrap | null {
    if (!isPlainRecord(value)) {
        return null;
    }
    const functionIndex = readOwn(value, 'functionIndex');
    const moduleOffset = readOwn(value, 'moduleOffset');
    if (
        typeof functionIndex !== 'number' ||
        typeof moduleOffset !== 'number' ||
        !Number.isInteger(functionIndex) ||
        !Number.isInteger(moduleOffset) ||
        functionIndex < 0 ||
        moduleOffset < 0 ||
        functionIndex > MAX_UINT32 ||
        moduleOffset > MAX_UINT32
    ) {
        return null;
    }
    return { functionIndex, moduleOffset };
}

/** Rebuilds a worker's terminal summary from allowlisted fields, or null when the envelope is malformed. */
export function sanitizeWasmJobWorkerSummary(value: unknown): IWasmJobWorkerSummary | null {
    if (!isPlainRecord(value)) {
        return null;
    }
    const phases = sanitizePhases(readOwn(value, 'phases'));
    if (phases === null) {
        return null;
    }
    const trap = sanitizeTrap(readOwn(value, 'trap'));
    return {
        phases,
        io: sanitizeIo(readOwn(value, 'io')),
        trapped: readOwn(value, 'trapped') === true || trap !== null,
        trap,
    };
}

/** Rebuilds a record from allowlisted fields, or null when its identity, outcome or envelope is malformed. */
export function sanitizeWasmJobTelemetry(value: unknown): IWasmJobTelemetry | null {
    if (!isPlainRecord(value) || readOwn(value, 'version') !== WASM_JOB_TELEMETRY_VERSION) {
        return null;
    }
    const engine = readEnum(WASM_JOB_TELEMETRY_ENGINES, readOwn(value, 'engine'));
    const host = readEnum(WASM_JOB_TELEMETRY_HOSTS, readOwn(value, 'host'));
    const outcome = readEnum(WASM_JOB_TELEMETRY_OUTCOMES, readOwn(value, 'outcome'));
    const phases = sanitizePhases(readOwn(value, 'phases'));
    if (engine === null || host === null || outcome === null || phases === null) {
        return null;
    }
    return {
        version: WASM_JOB_TELEMETRY_VERSION,
        engine,
        host,
        outcome,
        phases,
        io: sanitizeIo(readOwn(value, 'io')),
        trap: sanitizeTrap(readOwn(value, 'trap')),
    };
}

function ratio(numerator: number, denominator: number): number | null {
    return denominator === 0 ? null : numerator / denominator;
}

export function readWasmJobIoRatios(record: Pick<IWasmJobTelemetry, 'io'>): IWasmJobIoRatios | null {
    const { io } = record;
    if (io === null) {
        return null;
    }
    return {
        physicalPerHostRead: ratio(io.physicalReadBytes, io.hostReadBytes),
        physicalPerHostWrite: ratio(io.physicalWriteBytes, io.hostWriteBytes),
        readAheadPerPhysicalRead: ratio(io.readAheadBytes, io.physicalReadBytes),
        overlapPerHostRead: ratio(io.overlapReadBytes, io.hostReadBytes),
    };
}
