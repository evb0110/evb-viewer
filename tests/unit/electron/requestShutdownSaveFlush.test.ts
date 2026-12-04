import {beforeEach, describe, expect, it, vi} from 'vitest';

import {
    requestShutdownSaveFlush,
    shutdownSaveFlushRequiresRecoveryPreservation,
    shutdownSaveFlushRequiresRetryableQuit,
} from '@electron/bootstrap/requestShutdownSaveFlush';
import {createRawIpcRegistrationAudit} from '@electron/platform-ipc/rawIpcRegistration';

const state = vi.hoisted(() => ({
    listener: null as
        | null
        | ((
              event: {
                  sender: {id: number};
                  senderFrame: unknown;
              },
              payload: unknown,
          ) => void),
    senderFrame: null as unknown,
    workingCopyMap: new Map<
        string,
        {
            doc: {state: () => {current: object | null}};
            ownerWebContentsId?: number;
        }
    >(),
}));

vi.mock('electron', () => ({
    ipcMain: {
        on: vi.fn((_channel: string, listener: typeof state.listener) => {
            state.listener = listener;
        }),
        removeListener: vi.fn((_channel: string, listener: typeof state.listener) => {
            if (state.listener === listener) {
                state.listener = null;
            }
        }),
    },
}));

vi.mock('@electron/file-access/documentStore', () => ({openDocuments: state.workingCopyMap}));

// A document with bytes of its own, and one that still reads its original.
const withOwnBytes = {state: () => ({current: {}})};
const withoutOwnBytes = {state: () => ({current: null})};

function createWindow(response: (requestId: string) => Record<string, unknown>) {
    return {
        id: 1,
        isDestroyed: () => false,
        webContents: {
            id: 7,
            isDestroyed: () => false,
            send: vi.fn((_channel: string, payload: {requestId: string}) => {
                state.listener?.(
                    {
                        sender: {id: 7},
                        senderFrame: state.senderFrame,
                    },
                    {
                        callbackCount: 1,
                        requestId: payload.requestId,
                        ...response(payload.requestId),
                    },
                );
            }),
        },
    };
}

describe('requestShutdownSaveFlush', () => {
    beforeEach(() => {
        state.listener = null;
        state.senderFrame = null;
        state.workingCopyMap.clear();
    });

    function trustedSender() {
        return true;
    }

    it('preserves all owned working copies when the renderer flush reports a failure', async () => {
        const workingCopyPath = '/tmp/pdf-work-failed/working.pdf';
        state.workingCopyMap.set(workingCopyPath, {
            doc: withOwnBytes,
            ownerWebContentsId: 7,
        });
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };

        await expect(
            requestShutdownSaveFlush({
                getWindows: () => [createWindow(() => ({error: 'save failed'}))],
                logger,
                timeoutMs: 1_000,
                isTrustedSender: trustedSender,
            }),
        ).resolves.toEqual({
            dirtyWorkingCopyPaths: [workingCopyPath],
            failedWindowIds: [1],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: [],
        });
    });

    it('records and cleans up the real shutdown response listener', async () => {
        const audit = createRawIpcRegistrationAudit();
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };

        await requestShutdownSaveFlush({
            getWindows: () => [createWindow(() => ({}))],
            logger,
            timeoutMs: 1_000,
            isTrustedSender: trustedSender,
            rawIpcRegistrationAudit: audit,
        });

        expect(audit.getRegisteredNames()).toEqual([]);
        expect(state.listener).toBeNull();
    });

    it('rejects a dirty lazy working copy reported as flushed', async () => {
        const workingCopyPath = '/tmp/pdf-work-lazy/working.pdf';
        state.workingCopyMap.set(workingCopyPath, {
            doc: withoutOwnBytes,
            ownerWebContentsId: 7,
        });
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };

        await expect(
            requestShutdownSaveFlush({
                getWindows: () => [createWindow(() => ({flushedWorkingCopyPaths: [workingCopyPath]}))],
                logger,
                timeoutMs: 1_000,
                isTrustedSender: trustedSender,
            }),
        ).resolves.toEqual({
            dirtyWorkingCopyPaths: [workingCopyPath],
            failedWindowIds: [],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: [],
        });
        expect(logger.error).toHaveBeenCalledWith(
            'WORKING_COPY_SHUTDOWN_FLUSH_UNMATERIALIZED: renderer reported an unmaterialized working copy as flushed',
            {code: 'MAIN_SHUTDOWN_SAVE_FLUSH_FAILED'},
            {path: workingCopyPath},
        );
    });

    it('preserves exact dirty paths when renderer reports conflict with a flush', async () => {
        const workingCopyPath = ' /tmp/pdf-work-conflict/working.pdf ';
        state.workingCopyMap.set(workingCopyPath, {
            doc: withOwnBytes,
            ownerWebContentsId: 7,
        });
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };

        await expect(
            requestShutdownSaveFlush({
                getWindows: () => [
                    createWindow(() => ({
                        dirtyWorkingCopyPaths: [workingCopyPath],
                        flushedWorkingCopyPaths: [workingCopyPath],
                    })),
                ],
                logger,
                timeoutMs: 1_000,
                isTrustedSender: trustedSender,
            }),
        ).resolves.toEqual({
            dirtyWorkingCopyPaths: [workingCopyPath],
            failedWindowIds: [],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: [],
        });
        expect(logger.error).toHaveBeenCalledWith(
            'Renderer shutdown save flush reported a working copy as both dirty and flushed; preserving it',
            {code: 'MAIN_SHUTDOWN_SAVE_FLUSH_FAILED'},
            {path: workingCopyPath},
        );
    });

    it.each([
        [
            'a malformed response',
            () => ({callbackCount: 'one'}),
            {
                failedWindowIds: [1],
                unhandledWindowIds: [],
                logged: 'error',
            },
        ],
        [
            'a renderer with no registered handler',
            () => ({callbackCount: 0}),
            {
                failedWindowIds: [],
                unhandledWindowIds: [1],
                logged: 'warn',
            },
        ],
    ])('preserves owned working copies for %s', async (_label, response, expected) => {
        const workingCopyPath = '/tmp/pdf-work-untrusted/working.pdf';
        state.workingCopyMap.set(workingCopyPath, {
            doc: withOwnBytes,
            ownerWebContentsId: 7,
        });
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };

        await expect(
            requestShutdownSaveFlush({
                getWindows: () => [createWindow(response)],
                logger,
                timeoutMs: 1_000,
                isTrustedSender: trustedSender,
            }),
        ).resolves.toEqual({
            dirtyWorkingCopyPaths: [workingCopyPath],
            failedWindowIds: expected.failedWindowIds,
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: expected.unhandledWindowIds,
        });
        expect(expected.logged === 'warn' ? logger.warn : logger.error).toHaveBeenCalledOnce();
    });

    it('ignores a matching response from an untrusted sender frame', async () => {
        vi.useFakeTimers();
        state.senderFrame = {id: 'subframe'};
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };
        const isTrustedSender = vi.fn((_sender: unknown, senderFrame: unknown) => senderFrame === null);
        const flush = requestShutdownSaveFlush({
            getWindows: () => [createWindow(() => ({flushedWorkingCopyPaths: ['/tmp/forged.pdf']}))],
            logger,
            timeoutMs: 10,
            isTrustedSender,
        });

        await vi.advanceTimersByTimeAsync(10);
        await expect(flush).resolves.toMatchObject({
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [1],
            unhandledWindowIds: [],
        });
        expect(isTrustedSender).toHaveBeenCalledWith(expect.anything(), state.senderFrame);
    });

    it('keeps the shutdown safety timeout referenced until it resolves', async () => {
        vi.useFakeTimers();
        const originalSetTimeout = globalThis.setTimeout;
        const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
        const timers: Array<{unref: ReturnType<typeof vi.fn>}> = [];
        setTimeoutSpy.mockImplementation((handler, timeout) => {
            const timer = originalSetTimeout(handler, timeout) as {unref: () => void};
            const unref = vi.fn(timer.unref.bind(timer));
            timer.unref = unref;
            timers.push({unref});
            return timer as ReturnType<typeof setTimeout>;
        });
        const probeTimer = setTimeout(() => undefined, 1_000);
        clearTimeout(probeTimer);
        state.senderFrame = {id: 'subframe'};
        const logger = {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        };
        const flush = requestShutdownSaveFlush({
            getWindows: () => [createWindow(() => ({flushedWorkingCopyPaths: ['/tmp/ignored.pdf']}))],
            logger,
            timeoutMs: 10,
            isTrustedSender: () => false,
        });

        await vi.advanceTimersByTimeAsync(10);
        await expect(flush).resolves.toMatchObject({timedOutWindowIds: [1]});
        expect(timers.at(-1)?.unref).not.toHaveBeenCalled();
        setTimeoutSpy.mockRestore();
        vi.useRealTimers();
    });

    it.each([
        {
            dirtyWorkingCopyPaths: ['/tmp/dirty.pdf'],
            failedWindowIds: [],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: [],
        },
        {
            dirtyWorkingCopyPaths: [],
            failedWindowIds: [7],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: [],
        },
        {
            dirtyWorkingCopyPaths: [],
            failedWindowIds: [],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [7],
            unhandledWindowIds: [],
        },
        {
            dirtyWorkingCopyPaths: [],
            failedWindowIds: [],
            flushedWorkingCopyPaths: [],
            timedOutWindowIds: [],
            unhandledWindowIds: [7],
        },
    ])('requires recovery preservation for incomplete renderer flush outcome %#', (summary) => {
        expect(shutdownSaveFlushRequiresRecoveryPreservation(summary)).toBe(true);
    });

    it('allows recovery cleanup only after a fully successful renderer flush', () => {
        expect(
            shutdownSaveFlushRequiresRecoveryPreservation({
                dirtyWorkingCopyPaths: [],
                failedWindowIds: [],
                flushedWorkingCopyPaths: ['/tmp/flushed.pdf'],
                timedOutWindowIds: [],
                unhandledWindowIds: [],
            }),
        ).toBe(false);
    });

    it('does not hold the quit for a renderer that has no flush handler', () => {
        expect(
            shutdownSaveFlushRequiresRetryableQuit({
                dirtyWorkingCopyPaths: [],
                failedWindowIds: [],
                flushedWorkingCopyPaths: [],
                timedOutWindowIds: [],
                unhandledWindowIds: [1],
            }),
        ).toBe(false);
    });

    it('classifies renderer persistence failures as retryable graceful-quit failures', () => {
        expect(
            shutdownSaveFlushRequiresRetryableQuit({
                dirtyWorkingCopyPaths: [],
                failedWindowIds: [1],
                flushedWorkingCopyPaths: [],
                timedOutWindowIds: [],
                unhandledWindowIds: [],
            }),
        ).toBe(true);
        expect(
            shutdownSaveFlushRequiresRetryableQuit({
                dirtyWorkingCopyPaths: ['/tmp/dirty.pdf'],
                failedWindowIds: [],
                flushedWorkingCopyPaths: [],
                timedOutWindowIds: [],
                unhandledWindowIds: [],
            }),
        ).toBe(false);
    });
});
