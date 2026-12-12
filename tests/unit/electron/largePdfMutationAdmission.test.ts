import { describe, expect, it, vi } from 'vitest';
import {
    LARGE_PDF_MUTATION_THRESHOLD_BYTES,
    LARGE_PDF_MUTATION_QUEUE_LIMIT,
    withLargePdfMutationAdmission,
} from '@electron/features/documents/main/withLargePdfMutationAdmission';

function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>((settle) => {
        resolve = settle;
    });
    return {
        promise,
        resolve,
    };
}

describe('withLargePdfMutationAdmission', () => {
    it('serializes native parsing above the renderer-safe threshold', async () => {
        const firstStarted = deferred();
        const releaseFirst = deferred();
        const secondOperation = vi.fn(async () => undefined);
        const signal = new AbortController().signal;

        const first = withLargePdfMutationAdmission(LARGE_PDF_MUTATION_THRESHOLD_BYTES + 1, signal, async () => {
            firstStarted.resolve();
            await releaseFirst.promise;
        });
        await firstStarted.promise;
        const second = withLargePdfMutationAdmission(LARGE_PDF_MUTATION_THRESHOLD_BYTES + 1, signal, secondOperation);
        await Promise.resolve();

        try {
            expect(secondOperation).not.toHaveBeenCalled();
        } finally {
            releaseFirst.resolve();
        }
        await Promise.all([first, second]);
        expect(secondOperation).toHaveBeenCalledOnce();
    });

    it('waits for an active aborted mutation to finish cleanup before settling', async () => {
        const operationStarted = deferred();
        const operationSawAbort = deferred();
        const releaseCleanup = deferred();
        const controller = new AbortController();
        controller.signal.addEventListener('abort', operationSawAbort.resolve, { once: true });

        const active = withLargePdfMutationAdmission(LARGE_PDF_MUTATION_THRESHOLD_BYTES + 1, controller.signal, async (signal) => {
            operationStarted.resolve();
            signal.addEventListener('abort', operationSawAbort.resolve, { once: true });
            await releaseCleanup.promise;
            throw signal.reason;
        });
        let settled = false;
        void active.then(
            () => {
                settled = true;
            },
            () => {
                settled = true;
            },
        );
        await operationStarted.promise;

        try {
            controller.abort(new Error('Document closed during native parsing'));
            await operationSawAbort.promise;
            await Promise.resolve();

            expect(settled).toBe(false);
        } finally {
            releaseCleanup.resolve();
        }
        await expect(active).rejects.toThrow('Document closed during native parsing');
        expect(settled).toBe(true);
    });

    it('rejects admissions beyond the bounded queue', async () => {
        const firstStarted = deferred();
        const releaseFirst = deferred();
        const first = withLargePdfMutationAdmission(LARGE_PDF_MUTATION_THRESHOLD_BYTES + 1, new AbortController().signal, async () => {
            firstStarted.resolve();
            await releaseFirst.promise;
        });
        await firstStarted.promise;
        const queued = withLargePdfMutationAdmission(
            LARGE_PDF_MUTATION_THRESHOLD_BYTES + 1,
            new AbortController().signal,
            async () => undefined,
        );
        const rejected = withLargePdfMutationAdmission(
            LARGE_PDF_MUTATION_THRESHOLD_BYTES + 1,
            new AbortController().signal,
            async () => undefined,
        );

        try {
            await expect(rejected).rejects.toThrow(`maximum ${String(LARGE_PDF_MUTATION_QUEUE_LIMIT)} queued operation`);
        } finally {
            releaseFirst.resolve();
        }
        await Promise.all([first, queued]);
    });
});
