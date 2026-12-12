import { isCommandCancelGroupCanceled } from '@electron/native-tools/commandCancellationScope';
import type * as TViMockOriginalModule2 from '@electron/file-access/workingCopyMutationCommitSignal';

import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    debug: vi.fn(),
    warn: vi.fn(),
    complete: vi.fn(),
    nextOperationId: 0,
    registrations: [] as Array<Record<string, unknown>>,
    controllers: [] as AbortController[],
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: (...args: unknown[]) => mocks.debug(...args),
        info: vi.fn(),
        warn: (...args: unknown[]) => mocks.warn(...args),
        error: vi.fn(),
    }),
}));
vi.mock('@electron/file-access/normalizePathForLookup', () => ({ normalizePathForLookup: (path: string) => path.trim().toLowerCase() }));
vi.mock('@electron/operation-lifecycle/mainOperationLifecycle', () => ({
    registerMainOperation: (registration: Record<string, unknown>) => {
        mocks.registrations.push(registration);
        mocks.nextOperationId += 1;
        const controller = new AbortController();
        mocks.controllers.push(controller);
        return {
            id: `operation-${mocks.nextOperationId}`,
            signal: controller.signal,
            markCommitStarted: vi.fn(),
            complete: (...args: unknown[]) => mocks.complete(...args),
        };
    },
    cancelMainOperationsForOwner: (ownerWebContentsId: number, reason: string) => {
        mocks.registrations.forEach((registration, index) => {
            if (registration.ownerWebContentsId === ownerWebContentsId) {
                mocks.controllers[index]?.abort(new Error(reason));
            }
        });
    },
}));
vi.mock('@electron/file-access/workingCopyMutationCommitSignal', async (importOriginal_1) => ({
    ...(await importOriginal_1<typeof TViMockOriginalModule2>()),
    runWithWorkingCopyMutationCommitSignal: (_operation: unknown, callback: () => Promise<unknown>) => callback(),
}));
vi.mock('@electron/features/search/public', () => ({ getCompactSearchIndexPath: (path: string) => `${path}.compact-index` }));

function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((resolvePromise) => {
        resolve = resolvePromise;
    });
    return {
        promise,
        resolve,
    };
}

describe('workingCopyMutationQueue telemetry', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.nextOperationId = 0;
        mocks.registrations.length = 0;
        mocks.controllers.length = 0;
    });

    it('keeps its critical write out of working-copy close cancellation', async () => {
        const { enqueueWorkingCopyMutation } = await import('@electron/file-access/workingCopyMutationQueue');

        await enqueueWorkingCopyMutation('/tmp/Book.pdf', async () => undefined, { kind: 'ordinary-write' });

        // The hook exists for shutdown. Closing the document has to drain this
        // write, not abort it, so the registration never opts into the
        // working-copy close predicate.
        expect(mocks.registrations).toEqual([
            expect.objectContaining({
                kind: 'critical-write',
                workingCopyPath: '/tmp/Book.pdf',
                cancel: expect.any(Function),
            }),
        ]);
        expect(mocks.registrations[0]).not.toHaveProperty('cancelOnWorkingCopyClose');
    });

    it('fails a queued stage closed when its renderer owner ends', async () => {
        const { cancelMainOperationsForOwner } = await import('@electron/operation-lifecycle/mainOperationLifecycle');
        const { enqueueWorkingCopyMutation } = await import('@electron/file-access/workingCopyMutationQueue');
        const blocker = deferred<undefined>();
        const secondStage = vi.fn(async () => undefined);
        const first = enqueueWorkingCopyMutation('/tmp/Book.pdf', () => blocker.promise, {
            ownerWebContentsId: 42,
            kind: 'first-stage',
        });
        await Promise.resolve();
        const second = enqueueWorkingCopyMutation('/tmp/Book.pdf', secondStage, {
            ownerWebContentsId: 42,
            kind: 'queued-stage',
        });

        cancelMainOperationsForOwner(42, 'renderer lifecycle ended');
        blocker.resolve(undefined);

        await expect(first).resolves.toBeUndefined();
        await expect(second).rejects.toThrow('renderer lifecycle ended');
        expect(secondStage).not.toHaveBeenCalled();
        expect(mocks.complete).toHaveBeenCalledTimes(2);
    });

    it('cancels the mutation scope and aborts a child joining before the mutation settles', async () => {
        const { enqueueWorkingCopyMutation } = await import('@electron/file-access/workingCopyMutationQueue');
        const pending = Promise.withResolvers<void>();
        const started = Promise.withResolvers<string>();
        const mutation = enqueueWorkingCopyMutation('/tmp/Book.pdf', async (context) => {
            started.resolve(context.cancelGroup);
            await pending.promise;
        });
        const group = await started.promise;
        try {
            const cancel = mocks.registrations[0]?.cancel as (() => void) | undefined;
            expect(cancel).toBeTypeOf('function');
            cancel?.();
            expect(isCommandCancelGroupCanceled(group)).toBe(true);
        } finally {
            pending.resolve();
        }
        await mutation.catch(() => undefined);
        expect(isCommandCancelGroupCanceled(group)).toBe(false);
    });

    it('does not extend a path drain with mutations admitted after it starts', async () => {
        const { drainWorkingCopyMutations, enqueueWorkingCopyMutation } = await import('@electron/file-access/workingCopyMutationQueue');
        const firstBlocker = deferred<undefined>();
        const secondBlocker = deferred<undefined>();
        const first = enqueueWorkingCopyMutation('/tmp/Book.pdf', () => firstBlocker.promise);
        const drain = drainWorkingCopyMutations('/tmp/Book.pdf');
        await Promise.resolve();

        const second = enqueueWorkingCopyMutation('/tmp/Book.pdf', () => secondBlocker.promise);
        firstBlocker.resolve(undefined);
        await first;

        try {
            await drain;
        } finally {
            secondBlocker.resolve(undefined);
            await second;
            await drainWorkingCopyMutations('/tmp/Book.pdf');
        }
    });
});
