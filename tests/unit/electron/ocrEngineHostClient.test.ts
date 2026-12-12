import { EventEmitter } from 'node:events';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TOcrEngineHostEvent, TOcrEngineHostRequest } from '@electron/features/ocr/main/ocrEngineHostProtocol';

const GIB = 1024 ** 3;

class FakeOcrUtilityChild extends EventEmitter {
    static nextPid = 5000;
    readonly pid = FakeOcrUtilityChild.nextPid++;
    readonly requests: TOcrEngineHostRequest[] = [];
    exitOnShutdown = false;
    exited = false;
    killed = false;

    spawn() {
        if (!this.exited) {
            this.emit('spawn');
        }
    }

    postMessage(request: TOcrEngineHostRequest) {
        if (this.exited) {
            return;
        }
        this.requests.push(request);
        if (request.type === 'end') {
            this.emit('message', { type: 'exit', lane: request.lane, code: 0 } satisfies TOcrEngineHostEvent);
        } else if (request.type === 'shutdown' && this.exitOnShutdown) {
            this.exit(0);
        }
    }

    exit(code = 0) {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.emit('exit', code);
    }

    kill() {
        this.killed = true;
        return true;
    }
}

const mocks = vi.hoisted(() => ({
    children: [] as FakeOcrUtilityChild[],
    fork: vi.fn(),
    totalRamBytes: 4 * 1024 ** 3,
}));

vi.mock('electron', () => ({
    utilityProcess: {
        fork: mocks.fork,
    },
}));

vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({
        logicalCpus: 2,
        totalRamBytes: mocks.totalRamBytes,
        safeMode: false,
        detectedTier: 'low',
        performanceMode: 'auto',
        tier: 'low',
    }),
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

describe('ocrEngineHostClient predecessor exit gating', () => {
    beforeEach(() => {
        vi.resetModules();
        mocks.children.length = 0;
        FakeOcrUtilityChild.nextPid = 5000;
        mocks.fork.mockImplementation(() => {
            const child = new FakeOcrUtilityChild();
            mocks.children.push(child);
            return child;
        });
    });

    afterEach(() => {
        vi.clearAllMocks();
    });

    it('gates successor OCR host launch on predecessor exit proof on constrained (<=4 GiB) hosts', async () => {
        mocks.totalRamBytes = 4 * GIB;
        const { createOcrEngineHost } = await import('@electron/features/ocr/main/ocrEngineHostClient');
        const host = createOcrEngineHost({
            hostPath: '/app/ocr-engine-host.js',
            workerPath: '/app/ocr-engine.js',
            workerData: { engineDir: '/app/wasm', tessdataDir: '/app/tessdata' },
        });

        const lane1 = host.startLane();
        expect(mocks.children).toHaveLength(1);
        const child1 = mocks.children[0]!;
        child1.spawn();
        expect(child1.requests.map((r) => r.type)).toEqual(['start']);

        // Ending lane1 triggers shutdown of child1, but child1 has not exited yet.
        await lane1.terminate();
        expect(child1.requests.map((r) => r.type)).toEqual(['start', 'end', 'shutdown']);
        expect(child1.exited).toBe(false);

        // Starting lane2 while child1 is still alive MUST NOT fork a second OCR utility process.
        const lane2 = host.startLane();
        lane2.postMessage({ id: 1, request: {} as never }, []);
        expect(mocks.children).toHaveLength(1);

        // Canceling a third queued lane before child1 exits cleans up without spawning.
        const lane3 = host.startLane();
        await lane3.terminate();
        expect(mocks.children).toHaveLength(1);

        // Once child1 proves exit, successor child2 forks and flushes lane2's start + run in FIFO order.
        child1.exit(0);
        expect(mocks.children).toHaveLength(2);
        const child2 = mocks.children[1]!;
        child2.spawn();
        expect(child2.requests.map((r) => r.type)).toEqual(['start', 'run']);
        expect(child2.requests[0]).toMatchObject({ type: 'start', lane: 1 });
        expect(child2.requests[1]).toMatchObject({ type: 'run', lane: 1, message: { id: 1 } });

        host.shutdown();
        child2.exit(0);
    });

    it('keeps immediate successor launch unchanged on >4 GiB hosts', async () => {
        mocks.totalRamBytes = 8 * GIB;
        const { createOcrEngineHost } = await import('@electron/features/ocr/main/ocrEngineHostClient');
        const host = createOcrEngineHost({
            hostPath: '/app/ocr-engine-host.js',
            workerPath: '/app/ocr-engine.js',
            workerData: { engineDir: '/app/wasm', tessdataDir: '/app/tessdata' },
        });

        const lane1 = host.startLane();
        const child1 = mocks.children[0]!;
        child1.spawn();
        await lane1.terminate();
        expect(child1.exited).toBe(false);

        host.startLane();
        expect(mocks.children).toHaveLength(2);

        host.shutdown();
        for (const child of mocks.children) {
            child.exit(0);
        }
    });
});
