import {
    sanitizeWasmJobTelemetry,
    sanitizeWasmJobWorkerSummary,
    WASM_JOB_PHASES,
    WASM_JOB_TELEMETRY_VERSION,
    type IWasmJobIoCounts,
    type IWasmJobPhases,
    type IWasmJobTelemetry,
    type IWasmJobTrap,
    type IWasmJobWorkerSummary,
    type TWasmJobPhase,
    type TWasmJobTelemetryEngine,
    type TWasmJobTelemetryHost,
    type TWasmJobTelemetryOutcome,
} from '@contracts/diagnostics/wasmJobTelemetry';

export const WASM_JOB_TELEMETRY_RING_CAPACITY = 128;
const TRAP_FRAME_SCAN_CHARS = 2_048;
const MAX_UINT32 = 0xffff_ffff;
const WASM_LOCATION = String.raw`wasm://wasm/[0-9a-fA-F]{1,64}:wasm-function\[(\d{1,10})\]:0x([0-9a-f]{1,8})`;
const BARE_WASM_FRAME = new RegExp(`^at ${WASM_LOCATION}$`);
const NAMED_WASM_FRAME = new RegExp(String.raw`^at [A-Za-z0-9_.$]{1,256} \(${WASM_LOCATION}\)$`);

const EMPTY_PHASES: IWasmJobPhases = {
    queueMs: null,
    downloadMs: null,
    compileReadyMs: null,
    instantiateMs: null,
    executeMs: null,
    releaseMs: null,
};

export interface IWasmJobTelemetryRing {
    /** Validates and stores one record, overwriting the oldest once full. */
    record(value: unknown): void;
    /** Fresh copies, oldest first. */
    snapshot(): IWasmJobTelemetry[];
    clear(): void;
}

export function createWasmJobTelemetryRing(capacity = WASM_JOB_TELEMETRY_RING_CAPACITY): IWasmJobTelemetryRing {
    const slots: Array<IWasmJobTelemetry | null> = Array.from({ length: capacity }, () => null);
    let cursor = 0;
    let size = 0;
    return {
        record(value) {
            const record = sanitizeWasmJobTelemetry(value);
            if (record === null) {
                return;
            }
            slots[cursor] = record;
            cursor = (cursor + 1) % capacity;
            size = Math.min(size + 1, capacity);
        },
        snapshot() {
            const records: IWasmJobTelemetry[] = [];
            for (let offset = 0; offset < size; offset += 1) {
                const record = slots[(cursor - size + offset + capacity) % capacity];
                const copy = sanitizeWasmJobTelemetry(record);
                if (copy !== null) {
                    records.push(copy);
                }
            }
            return records;
        },
        clear() {
            slots.fill(null);
            cursor = 0;
            size = 0;
        },
    };
}

/** This host's ring: Desktop main or the Browser window. Workers keep only per-request collectors. */
export const wasmJobTelemetryRing = createWasmJobTelemetryRing();

function readStackText(error: WebAssembly.RuntimeError): string | null {
    const own = Object.getOwnPropertyDescriptor(error, 'stack');
    const reference = Object.getOwnPropertyDescriptor(new Error(), 'stack');
    if (own === undefined || reference === undefined) {
        return null;
    }
    if (reference.get !== undefined) {
        // V8 installs one shared native accessor; a replaced getter is not the engine's stack.
        const stack: unknown = own.get === reference.get ? Reflect.apply(own.get, error, []) : null;
        return typeof stack === 'string' ? stack : null;
    }
    return 'value' in reference && typeof own.value === 'string' ? own.value : null;
}

function readOwnMessage(error: WebAssembly.RuntimeError): string | null {
    const own = Object.getOwnPropertyDescriptor(error, 'message');
    if (own === undefined) {
        return '';
    }
    return typeof own.value === 'string' ? own.value : null;
}

/**
 * The trapping function index and module offset from a real V8 WebAssembly
 * trap's first stack frame, or null for any other shape. Only call this at a
 * catch around an engine call; no stack text leaves this function.
 */
export function parseWasmTrapLocation(error: unknown): IWasmJobTrap | null {
    if (
        typeof WebAssembly === 'undefined' ||
        !(error instanceof WebAssembly.RuntimeError) ||
        Object.getPrototypeOf(error) !== WebAssembly.RuntimeError.prototype ||
        Object.getOwnPropertyDescriptor(error, 'name') !== undefined
    ) {
        return null;
    }
    const message = readOwnMessage(error);
    const stack = readStackText(error);
    if (message === null || stack === null) {
        return null;
    }
    const heading = `${message === '' ? 'RuntimeError' : `RuntimeError: ${message}`}\n`;
    if (!stack.startsWith(heading)) {
        return null;
    }
    const suffix = stack.slice(heading.length, heading.length + TRAP_FRAME_SCAN_CHARS);
    const lineEnd = suffix.indexOf('\n');
    const frame = (lineEnd === -1 ? suffix : suffix.slice(0, lineEnd)).trimStart();
    const match = BARE_WASM_FRAME.exec(frame) ?? NAMED_WASM_FRAME.exec(frame);
    if (match === null) {
        return null;
    }
    const functionIndex = Number(match[1]);
    const moduleOffset = Number.parseInt(match[2]!, 16);
    if (!Number.isSafeInteger(functionIndex) || functionIndex > MAX_UINT32 || !Number.isSafeInteger(moduleOffset)) {
        return null;
    }
    return { functionIndex, moduleOffset };
}

/**
 * Bounded scratch telemetry for one request: monotonic phase stopwatches,
 * dense I/O counters and a trap location. Lives only while the request runs.
 */
export class WasmJobCollector {
    hostReadCalls = 0;
    hostReadBytes = 0;
    hostWriteCalls = 0;
    hostWriteBytes = 0;
    physicalReadCalls = 0;
    physicalReadBytes = 0;
    physicalWriteCalls = 0;
    physicalWriteBytes = 0;
    readAheadBytes = 0;
    overlapReadBytes = 0;
    protected ioObserved = false;
    protected trapped = false;
    protected trapLocation: IWasmJobTrap | null = null;
    protected readonly durations = { ...EMPTY_PHASES };
    private readonly starts = { ...EMPTY_PHASES };
    private previousReadSource = Number.NaN;
    private previousReadStart = 0;
    private previousReadEnd = 0;

    begin(phase: TWasmJobPhase): void {
        this.starts[phase] = performance.now();
    }

    /** Closes a started phase; repeated spans of one phase (such as re-instantiation) add up. */
    end(phase: TWasmJobPhase): void {
        const start = this.starts[phase];
        if (start === null) {
            return;
        }
        this.starts[phase] = null;
        this.durations[phase] = (this.durations[phase] ?? 0) + Math.max(0, performance.now() - start);
    }

    isOpen(phase: TWasmJobPhase): boolean {
        return this.starts[phase] !== null;
    }

    has(phase: TWasmJobPhase): boolean {
        return this.durations[phase] !== null;
    }

    /** Sets a phase measured elsewhere, unless this collector already measured it. */
    setIfUnset(phase: TWasmJobPhase, durationMs: number | null): void {
        if (durationMs !== null && this.durations[phase] === null && this.starts[phase] === null) {
            this.durations[phase] = durationMs;
        }
    }

    /** Marks I/O as observable, so a request with no file access reports zero counts instead of null. */
    observeIo(): void {
        this.ioObserved = true;
    }

    /** One admitted guest read import and the bytes it delivered. */
    hostRead(bytes: number): void {
        this.hostReadCalls += 1;
        this.hostReadBytes += bytes;
    }

    /**
     * One successful guest read of `[offset, offset + bytes)` on `source`;
     * counts its overlap with the previous successful read of the same source.
     */
    hostReadRange(source: number, offset: number, bytes: number): void {
        this.hostReadCalls += 1;
        this.hostReadBytes += bytes;
        if (bytes <= 0) {
            return;
        }
        const end = offset + bytes;
        if (source === this.previousReadSource) {
            const overlap = Math.min(end, this.previousReadEnd) - Math.max(offset, this.previousReadStart);
            if (overlap > 0) {
                this.overlapReadBytes += overlap;
            }
        }
        this.previousReadSource = source;
        this.previousReadStart = offset;
        this.previousReadEnd = end;
    }

    hostWrite(bytes: number): void {
        this.hostWriteCalls += 1;
        this.hostWriteBytes += bytes;
    }

    /** One syscall attempt, including partial, zero and failed ones; `bytes` is what it returned. */
    physicalRead(bytes: number): void {
        this.physicalReadCalls += 1;
        if (bytes > 0) {
            this.physicalReadBytes += bytes;
        }
    }

    physicalWrite(bytes: number): void {
        this.physicalWriteCalls += 1;
        if (bytes > 0) {
            this.physicalWriteBytes += bytes;
        }
    }

    /** Bytes a block fill brought in beyond what the demand read asked for. */
    readAhead(bytes: number): void {
        if (bytes > 0) {
            this.readAheadBytes += bytes;
        }
    }

    /** Call only from the catch around an engine call that threw a real `WebAssembly.RuntimeError`. */
    recordTrap(error: WebAssembly.RuntimeError): void {
        this.trapped = true;
        this.trapLocation ??= parseWasmTrapLocation(error);
    }

    protected readIo(): IWasmJobIoCounts | null {
        if (!this.ioObserved && this.hostReadCalls + this.hostWriteCalls + this.physicalReadCalls + this.physicalWriteCalls === 0) {
            return null;
        }
        return {
            hostReadCalls: this.hostReadCalls,
            hostReadBytes: this.hostReadBytes,
            hostWriteCalls: this.hostWriteCalls,
            hostWriteBytes: this.hostWriteBytes,
            physicalReadCalls: this.physicalReadCalls,
            physicalReadBytes: this.physicalReadBytes,
            physicalWriteCalls: this.physicalWriteCalls,
            physicalWriteBytes: this.physicalWriteBytes,
            readAheadBytes: this.readAheadBytes,
            overlapReadBytes: this.overlapReadBytes,
        };
    }

    /** The structured-clone-safe summary a worker posts in its terminal reply. */
    summary(): IWasmJobWorkerSummary {
        return {
            phases: { ...this.durations },
            io: this.readIo(),
            trapped: this.trapped,
            trap: this.trapLocation === null ? null : { ...this.trapLocation },
        };
    }
}

/**
 * One job as its host owner sees it. The owner measures queue, compile and
 * release, merges the worker's validated summary, and records the job once.
 */
export class WasmJob extends WasmJobCollector {
    readonly engine: TWasmJobTelemetryEngine;
    readonly host: TWasmJobTelemetryHost;
    private readonly ring: IWasmJobTelemetryRing;
    private failure: TWasmJobTelemetryOutcome | null = null;
    private finished = false;
    private pendingRelease: Promise<unknown> | null = null;

    constructor(engine: TWasmJobTelemetryEngine, host: TWasmJobTelemetryHost, ring: IWasmJobTelemetryRing = wasmJobTelemetryRing) {
        super();
        this.engine = engine;
        this.host = host;
        this.ring = ring;
    }

    get didTrap(): boolean {
        return this.trapped;
    }

    /** Merges a worker's terminal summary; a malformed one is dropped whole. */
    merge(value: unknown): void {
        const summary = sanitizeWasmJobWorkerSummary(value);
        if (summary === null) {
            return;
        }
        for (const phase of WASM_JOB_PHASES) {
            this.setIfUnset(phase, summary.phases[phase]);
        }
        if (summary.io !== null) {
            this.ioObserved = true;
            this.hostReadCalls += summary.io.hostReadCalls;
            this.hostReadBytes += summary.io.hostReadBytes;
            this.hostWriteCalls += summary.io.hostWriteCalls;
            this.hostWriteBytes += summary.io.hostWriteBytes;
            this.physicalReadCalls += summary.io.physicalReadCalls;
            this.physicalReadBytes += summary.io.physicalReadBytes;
            this.physicalWriteCalls += summary.io.physicalWriteCalls;
            this.physicalWriteBytes += summary.io.physicalWriteBytes;
            this.readAheadBytes += summary.io.readAheadBytes;
            this.overlapReadBytes += summary.io.overlapReadBytes;
        }
        this.trapped ||= summary.trapped;
        this.trapLocation ??= summary.trap;
    }

    /** The first owner-observed failure kind wins over later classification. */
    markFailure(outcome: Exclude<TWasmJobTelemetryOutcome, 'ok'>): void {
        this.failure ??= outcome;
    }

    /** Outcome for a rejected job: an owner mark, else trap, else `fallback`. */
    failureOutcome(fallback: Exclude<TWasmJobTelemetryOutcome, 'ok'>): TWasmJobTelemetryOutcome {
        return this.failure ?? (this.trapped ? 'trap' : fallback);
    }

    /** Starts release now and ends it when `proof` settles to anything but `false`; `finish` waits for it. */
    releaseAfter(proof: Promise<unknown>): void {
        this.begin('releaseMs');
        this.pendingRelease = proof;
    }

    /**
     * Records the job once. Phases still open close at this point, except
     * release: an unproved release stays null.
     */
    finish(outcome: TWasmJobTelemetryOutcome): void {
        if (this.finished) {
            return;
        }
        this.finished = true;
        for (const phase of WASM_JOB_PHASES) {
            if (phase !== 'releaseMs') {
                this.end(phase);
            }
        }
        const pending = this.pendingRelease;
        this.pendingRelease = null;
        if (pending === null) {
            this.record(outcome);
            return;
        }
        void pending.then(
            (proved) => {
                if (proved !== false) {
                    this.end('releaseMs');
                }
                this.record(outcome);
            },
            () => this.record(outcome),
        );
    }

    private record(outcome: TWasmJobTelemetryOutcome): void {
        this.ring.record({
            version: WASM_JOB_TELEMETRY_VERSION,
            engine: this.engine,
            host: this.host,
            outcome,
            phases: this.durations,
            io: this.readIo(),
            trap: this.trapLocation,
        });
    }
}
