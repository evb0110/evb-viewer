import { afterEach, describe, expect, it, vi } from 'vitest';
import { createWasmJobTelemetryRing, parseWasmTrapLocation, WasmJob, WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';

const phases = {
    queueMs: null,
    downloadMs: null,
    compileReadyMs: null,
    instantiateMs: null,
    executeMs: null,
    releaseMs: null,
};
const counts = {
    hostReadCalls: 0,
    hostReadBytes: 0,
    hostWriteCalls: 0,
    hostWriteBytes: 0,
    physicalReadCalls: 0,
    physicalReadBytes: 0,
    physicalWriteCalls: 0,
    physicalWriteBytes: 0,
    readAheadBytes: 0,
    overlapReadBytes: 0,
};
const record = {
    version: 1,
    engine: 'search',
    host: 'desktop',
    outcome: 'trap',
    phases,
    io: counts,
    trap: { functionIndex: 0, moduleOffset: 32 },
};

function trap(name = ''): WebAssembly.RuntimeError {
    // (module (func (export "run") unreachable)), optionally with a function name section.
    const body = [0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 7, 7, 1, 3, 114, 117, 110, 0, 0, 10, 5, 1, 3, 0, 0, 11];
    const size = (value: number) => (value < 128 ? [value] : [(value & 127) | 128, value >>> 7]);
    const nameBytes = new TextEncoder().encode(name);
    const names = [1, 0, ...size(nameBytes.length), ...nameBytes];
    const custom = [4, 110, 97, 109, 101, 1, ...size(names.length), ...names];
    const section = name ? [0, ...size(custom.length), ...custom] : [];
    const { run } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([...body, ...section]))).exports;
    try {
        if (typeof run === 'function') {
            run();
        }
    } catch (error) {
        if (error instanceof WebAssembly.RuntimeError) {
            return error;
        }
        throw error;
    }
    throw new Error('WASM unreachable did not trap');
}

afterEach(() => vi.restoreAllMocks());

describe('local WASM telemetry ring', () => {
    it('keeps 128 oldest-first records across two wraps and isolates snapshots from mutations', () => {
        const ring = createWasmJobTelemetryRing();
        const insert = (start: number, count: number) => {
            for (let sequence = start; sequence < start + count; sequence += 1) {
                ring.record({ ...record, phases: { ...phases, queueMs: sequence } });
            }
        };
        insert(0, 129);
        const snapshot = ring.snapshot();
        expect(snapshot.map(({ phases: value }) => value.queueMs)).toEqual(Array.from({ length: 128 }, (_, index) => index + 1));
        snapshot[0]!.phases.queueMs = 888;
        snapshot[0]!.io!.hostReadCalls = 888;
        snapshot[0]!.trap!.moduleOffset = 888;
        snapshot.pop();
        expect(ring.snapshot()[0]).toEqual({ ...record, phases: { ...phases, queueMs: 1 } });
        expect(ring.snapshot()).toHaveLength(128);

        insert(129, 128);
        expect(ring.snapshot().map(({ phases: value }) => value.queueMs)).toEqual(Array.from({ length: 128 }, (_, index) => index + 129));
        ring.clear();
        expect(ring.snapshot()).toEqual([]);
        insert(257, 1);
        expect(ring.snapshot()).toEqual([{ ...record, phases: { ...phases, queueMs: 257 } }]);
    });

    it('keeps only allowlisted values at insertion and discards hostile objects', () => {
        const ring = createWasmJobTelemetryRing();
        const error = new Error('PW02b-stack-' + 'x'.repeat(2100));
        const unknownFields = {
            windows: '\\\\PW02b-UNC\\private\\witness.pdf',
            posix: '/Users/Юлия/PW02b-POSIX\r\n/witness.pdf',
            filename: 'PW02b-filename.pdf',
            selector: '[data-secret="PW02b-selector"]',
            header: '%PDF-1.7 PW02b-header',
            query: 'PW02b-ocr-query',
            password: 'PW02b-password\0tail',
            reason: 'PW02b-cancel-reason',
            error,
        };
        const getter = vi.fn(() => error.stack);
        const input = {
            ...record,
            ...unknownFields,
            phases: { ...phases, queueMs: 86_400_001, password: unknownFields.password },
            io: { ...counts, hostReadCalls: NaN, path: unknownFields.posix },
            trap: { ...record.trap, selector: unknownFields.selector },
        };
        ring.record(Object.defineProperty(input, 'stack', { get: getter }));
        ring.record(Object.assign(Object.create({ infected: unknownFields }), record));
        ring.record({ ...record, outcome: unknownFields.reason });
        input.trap.moduleOffset = 99;

        expect(ring.snapshot()).toEqual([{ ...record, phases: { ...phases, queueMs: 86_400_000 }, io: null }]);
        expect(JSON.stringify(ring.snapshot())).not.toContain('PW02b');
        expect(getter).not.toHaveBeenCalled();
    });
});

describe('V8 WASM trap coordinates', () => {
    it.each(['', 'named_trap.$'])('extracts only the index and offset for a real trap named %j', (name) => {
        const error = trap(name);
        expect(error.stack?.split('\n')[1]).toMatch(name ? /at named_trap\.\$ \(wasm:\/\/wasm\//u : /at wasm:\/\/wasm\//u);
        expect(parseWasmTrapLocation(error)).toEqual({ functionIndex: 0, moduleOffset: 32 });
    });

    it.each(['hostile path', 'C:\\secret', 'unsafe(selector)', 'x'.repeat(257)])(
        'rejects a real frame with non-allowlisted name %j',
        (name) => {
            expect(parseWasmTrapLocation(trap(name))).toBeNull();
        },
    );

    it('rejects fake frames in a multiline error heading and does not run replaced stack getters', () => {
        const frame = '    at wasm://wasm/abc:wasm-function[0]:0x20';
        const fake = new WebAssembly.RuntimeError(`pretend\n${frame}`);
        expect(parseWasmTrapLocation(fake)).toBeNull();
        expect(parseWasmTrapLocation({ stack: `RuntimeError: unreachable\n${frame}` })).toBeNull();
        const error = trap();
        const getter = vi.fn(() => `RuntimeError: unreachable\n${frame}`);
        Object.defineProperty(error, 'stack', { get: getter });
        expect(parseWasmTrapLocation(error)).toBeNull();
        expect(getter).not.toHaveBeenCalled();
    });

    it.each([
        'at wasm://wasm/abc:wasm-function[4294967296]:0x1',
        'at wasm://wasm/abc:wasm-function[0]:0x100000000',
        `at wasm://wasm/${'a'.repeat(65)}:wasm-function[0]:0x20`,
        `${' '.repeat(2048)}at wasm://wasm/abc:wasm-function[0]:0x20`,
        'at user (secret.js:1:2)\n    at wasm://wasm/abc:wasm-function[0]:0x20',
    ])('rejects out-of-range, oversized or secondary frames', (frame) => {
        const error = new WebAssembly.RuntimeError('native failure');
        error.stack = `RuntimeError: native failure\n    ${frame}`;
        expect(parseWasmTrapLocation(error)).toBeNull();
    });
});

describe('WASM job timing and counters', () => {
    it('uses local monotonic times, accumulates repeated binding, and preserves worker durations', () => {
        let clock = 100;
        vi.spyOn(performance, 'now').mockImplementation(() => clock);
        const wallClock = vi.spyOn(Date, 'now').mockReturnValue(900);
        const ring = createWasmJobTelemetryRing();
        const job = new WasmJob('page-ops', 'browser', ring);
        job.begin('queueMs');
        clock = 102.125;
        wallClock.mockReturnValue(100);
        job.end('queueMs');

        const worker = new WasmJobCollector();
        clock = 5000;
        worker.begin('compileReadyMs');
        worker.begin('downloadMs');
        clock = 5003;
        worker.end('downloadMs');
        clock = 5005;
        worker.end('compileReadyMs');
        worker.begin('instantiateMs');
        clock = 5007;
        worker.end('instantiateMs');
        clock = 5010;
        worker.begin('instantiateMs');
        clock = 5013;
        worker.end('instantiateMs');
        worker.begin('executeMs');
        clock = 5014.25;
        worker.end('executeMs');

        clock = 103;
        job.merge(worker.summary());
        job.begin('releaseMs');
        clock = 104;
        job.end('releaseMs');
        job.finish('ok');
        expect(ring.snapshot()[0]?.phases).toEqual({
            queueMs: 2.125,
            downloadMs: 3,
            compileReadyMs: 5,
            instantiateMs: 5,
            executeMs: 1.25,
            releaseMs: 1,
        });
    });

    it.each([true, false])('waits for release proof before recording, preserving result %s', async (proved) => {
        let clock = 0;
        vi.spyOn(performance, 'now').mockImplementation(() => clock);
        const proof = Promise.withResolvers<boolean>();
        const ring = createWasmJobTelemetryRing();
        const job = new WasmJob('qpdf', 'desktop', ring);
        job.begin('queueMs');
        clock = 2;
        job.end('queueMs');
        clock = 3;
        job.releaseAfter(proof.promise);
        job.finish('worker-exit');
        expect(ring.snapshot()).toEqual([]);
        clock = 7;
        proof.resolve(proved);
        await proof.promise;
        job.finish('ok');
        expect(ring.snapshot()).toEqual([
            {
                version: 1,
                engine: 'qpdf',
                host: 'desktop',
                outcome: 'worker-exit',
                phases: { ...phases, queueMs: 2, releaseMs: proved ? 4 : null },
                io: null,
                trap: null,
            },
        ]);
    });

    it('charges actual bytes, counts zero results and overlaps only adjacent reads of the same source', () => {
        const worker = new WasmJobCollector();
        expect(worker.summary().io).toBeNull();
        worker.observeIo();
        expect(worker.summary().io).toEqual(counts);

        worker.physicalRead(64);
        worker.readAhead(48);
        worker.hostReadRange(1, 0, 16);
        worker.hostReadRange(1, 8, 8);
        worker.physicalRead(0);
        worker.hostReadRange(1, 99, 0);
        worker.hostReadRange(2, 8, 8);
        worker.hostReadRange(1, 8, 8);
        worker.physicalWrite(3);
        worker.physicalWrite(5);
        worker.physicalWrite(0);
        worker.hostWrite(8);

        expect(worker.summary().io).toEqual({
            hostReadCalls: 5,
            hostReadBytes: 40,
            hostWriteCalls: 1,
            hostWriteBytes: 8,
            physicalReadCalls: 2,
            physicalReadBytes: 64,
            physicalWriteCalls: 3,
            physicalWriteBytes: 8,
            readAheadBytes: 48,
            overlapReadBytes: 8,
        });
    });
});
