import { beforeSendSentryEvent } from '@contracts/diagnostics/scrubSentryEvent';
import { readWasmJobIoRatios, sanitizeWasmJobTelemetry, sanitizeWasmJobWorkerSummary } from '@contracts/diagnostics/wasmJobTelemetry';
import { describe, expect, it, vi } from 'vitest';

const counts = {
    hostReadCalls: 2,
    hostReadBytes: 40,
    hostWriteCalls: 1,
    hostWriteBytes: 10,
    physicalReadCalls: 1,
    physicalReadBytes: 80,
    physicalWriteCalls: 2,
    physicalWriteBytes: 20,
    readAheadBytes: 60,
    overlapReadBytes: 10,
};

const record = {
    version: 1,
    engine: 'page-ops',
    host: 'desktop',
    outcome: 'trap',
    phases: { queueMs: 1, downloadMs: null, compileReadyMs: 0, instantiateMs: 2, executeMs: 3, releaseMs: null },
    io: counts,
    trap: { functionIndex: 4, moduleOffset: 32 },
};

describe('WASM telemetry value contract', () => {
    it.each([{ version: '1' }, { engine: 'ocr' }, { host: 'renderer' }, { outcome: 'panic' }, { phases: [] }])(
        'rejects malformed identity or phase envelopes (%j)',
        (override) => {
            expect(sanitizeWasmJobTelemetry({ ...record, ...override })).toBeNull();
        },
    );

    it('reads only own data properties and never invokes a supplied getter', () => {
        const getter = vi.fn(() => 42);
        const polluted = Object.create({ queueMs: 42 });
        expect(sanitizeWasmJobTelemetry({ ...record, phases: polluted })).toBeNull();
        expect(sanitizeWasmJobTelemetry(Object.assign(Object.create({ version: 1 }), record))).toBeNull();

        const phases = Object.defineProperty({ ...record.phases }, 'queueMs', { get: getter });
        expect(sanitizeWasmJobTelemetry({ ...record, phases })?.phases.queueMs).toBeNull();
        expect(getter).not.toHaveBeenCalled();
    });

    it('rounds timings, strips invalid timing values and caps valid overflow', () => {
        expect(
            sanitizeWasmJobTelemetry({
                ...record,
                phases: {
                    queueMs: 1.23456,
                    downloadMs: Infinity,
                    compileReadyMs: -1,
                    instantiateMs: NaN,
                    executeMs: 86_400_001,
                    releaseMs: '42',
                },
            })?.phases,
        ).toEqual({
            queueMs: 1.235,
            downloadMs: null,
            compileReadyMs: null,
            instantiateMs: null,
            executeMs: 86_400_000,
            releaseMs: null,
        });
    });

    it.each([-1, NaN, Infinity, 0.5, '1'])('drops I/O with invalid counter %j', (hostReadCalls) => {
        expect(sanitizeWasmJobTelemetry({ ...record, io: { ...counts, hostReadCalls } })?.io).toBeNull();
    });

    it('saturates overflow counters and strips overrange trap coordinates', () => {
        expect(
            sanitizeWasmJobTelemetry({
                ...record,
                io: { ...counts, physicalReadBytes: 2 ** 60 },
                trap: { functionIndex: 0, moduleOffset: 2 ** 32 },
            }),
        ).toEqual({ ...record, io: { ...counts, physicalReadBytes: Number.MAX_SAFE_INTEGER }, trap: null });
    });

    it('rebuilds the terminal worker envelope and rejects malformed phases', () => {
        const { phases, io, trap } = record;
        expect(
            sanitizeWasmJobWorkerSummary({
                phases,
                io,
                trap,
                trapped: true,
                requestId: 2,
                payload: 'secret',
            }),
        ).toEqual({ phases, io, trap, trapped: true });
        expect(sanitizeWasmJobWorkerSummary({ phases: false, io, trap })).toBeNull();
    });

    it('computes each ratio from its own denominator and preserves missing I/O', () => {
        expect(readWasmJobIoRatios({ io: counts })).toEqual({
            physicalPerHostRead: 2,
            physicalPerHostWrite: 2,
            readAheadPerPhysicalRead: 0.75,
            overlapPerHostRead: 0.25,
        });
        expect(readWasmJobIoRatios({ io: { ...counts, hostReadBytes: 0, hostWriteBytes: 0, physicalReadBytes: 0 } })).toEqual({
            physicalPerHostRead: null,
            physicalPerHostWrite: null,
            readAheadPerPhysicalRead: null,
            overlapPerHostRead: null,
        });
        expect(readWasmJobIoRatios({ io: null })).toBeNull();
    });

    it('keeps local telemetry and its source text out of a Sentry event', () => {
        const canary = 'PW02b-remote-canary';
        const original = { event_id: '0123456789abcdef0123456789abcdef', level: 'error' };
        const baseline = beforeSendSentryEvent(original, {});
        const event = beforeSendSentryEvent(
            {
                ...original,
                extra: { telemetry: record, path: `/Users/${canary}/contract.pdf` },
                breadcrumbs: [{ message: canary }],
                request: { url: `https://example.test/${canary}` },
            },
            {},
        );
        expect(event).toEqual(baseline);
        expect(JSON.stringify(event)).not.toContain(canary);
        expect(JSON.stringify(event)).not.toContain('moduleOffset');
    });
});
