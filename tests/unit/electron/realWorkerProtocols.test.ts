import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it, onTestFinished } from 'vitest';
import { JobBroker } from '@electron/resources/jobBroker';
import { runResultWorkerTask } from '@electron/utils/workerTask';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

const LEASE = {
    cpuTokens: 1,
    estimatedResidentBytes: 1,
    nativeProcesses: 1,
    ioWeight: 1,
};

async function writeWorker(source: string, fileName: string) {
    const dir = await mkdtemp(join(tmpdir(), 'worker-task-real-'));
    onTestFinished(() =>
        rm(dir, {
            recursive: true,
            force: true,
        }),
    );
    const workerPath = join(dir, fileName);
    await writeFile(workerPath, source);
    return workerPath;
}

const EXITING_WORKER_SOURCE = `
import {parentPort} from 'node:worker_threads';
parentPort.postMessage({type: 'ready'});
setTimeout(() => process.exit(1), 25);
`;

describe('result worker task on a real worker thread', () => {
    it('wraps a frozen exit error in asCrashOutcome so a crashing real worker settles and keeps its lease', async () => {
        const workerPath = await writeWorker(EXITING_WORKER_SOURCE, 'exiting-worker.mjs');
        const broker = new JobBroker(LEASE);
        const ready = Promise.withResolvers<void>();
        let capturedExitError: Error | undefined;

        const outcome = broker
            .run(
                {
                    ownerId: 'real-worker-frozen-exit',
                    kind: 'conformance',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: LEASE,
                },
                ({ onTerminationProof }) =>
                    runResultWorkerTask({
                        workerPath,
                        workerData: null,
                        invalidPayloadMessage: 'invalid payload',
                        createWorkerExitError: (code) => {
                            capturedExitError = Object.freeze(new Error(`exit: ${code}`));
                            return capturedExitError;
                        },
                        onProgressMessage: (payload) => {
                            if ((payload as { type?: unknown } | null)?.type !== 'ready') {
                                return false;
                            }
                            ready.resolve();
                            return true;
                        },
                        onTerminationProof,
                    }),
            )
            .catch((cause: unknown) => cause);

        await ready.promise;
        const error = await outcome;
        expect(error).toBeInstanceOf(Error);
        expect(capturedExitError).toBeDefined();
        expect(error).toMatchObject({
            message: 'exit: 1',
            cause: capturedExitError,
        });
        expect(getUnprovenNativeTerminationDetail(error)).toContain('stopped without settling');
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            used: { nativeProcesses: 1 },
        });
    });
});
