import { afterEach, describe, expect, it, vi } from 'vitest';
import { createIpcProgressPump } from '@electron/utils/createIpcProgressPump';

interface ITestProgress {
    requestId: string;
    phase: 'active' | 'complete';
    value: number;
}

describe('createIpcProgressPump replay', () => {
    afterEach(() => {
        vi.useRealTimers();
    });

    it('replays latest active progress state to a late subscriber', () => {
        const primarySend = vi.fn();
        const lateSend = vi.fn();
        const pump = createIpcProgressPump<ITestProgress>({
            channel: 'test:progress',
            getTarget: () => ({ send: primarySend }),
            getKey: (progress) => progress.requestId,
            isTerminal: (progress) => progress.phase === 'complete',
            intervalMs: 100,
        });

        pump.enqueue({
            requestId: 'operation-a',
            phase: 'active',
            value: 1,
        });
        pump.enqueue({
            requestId: 'operation-a',
            phase: 'active',
            value: 2,
        });
        pump.enqueue({
            requestId: 'operation-b',
            phase: 'active',
            value: 7,
        });

        pump.replay({ send: lateSend });

        expect(lateSend).toHaveBeenCalledTimes(2);
        expect(lateSend).toHaveBeenCalledWith('test:progress', {
            requestId: 'operation-a',
            phase: 'active',
            value: 2,
        });
        expect(lateSend).toHaveBeenCalledWith('test:progress', {
            requestId: 'operation-b',
            phase: 'active',
            value: 7,
        });

        pump.enqueue({
            requestId: 'operation-a',
            phase: 'complete',
            value: 100,
        });
        lateSend.mockClear();

        pump.replay({ send: lateSend });

        expect(lateSend).toHaveBeenCalledTimes(2);
        expect(lateSend).toHaveBeenCalledWith('test:progress', {
            requestId: 'operation-a',
            phase: 'complete',
            value: 100,
        });
        expect(lateSend).toHaveBeenCalledWith('test:progress', {
            requestId: 'operation-b',
            phase: 'active',
            value: 7,
        });
        pump.clear();
    });

    it('sends live progress only to the target it was published for', () => {
        const ownerSend = vi.fn();
        const otherSend = vi.fn();
        const pump = createIpcProgressPump<ITestProgress>({
            channel: 'test:progress',
            getTarget: () => null,
            getKey: (progress) => progress.requestId,
            isTerminal: (progress) => progress.phase === 'complete',
        });

        pump.replay({ key: 'sender:2', send: otherSend });
        pump.enqueue({ requestId: 'operation-a', phase: 'active', value: 1 }, { key: 'sender:1', send: ownerSend });
        pump.enqueue({ requestId: 'operation-a', phase: 'complete', value: 100 }, { key: 'sender:1', send: ownerSend });

        expect(ownerSend.mock.calls).toEqual([
            ['test:progress', { requestId: 'operation-a', phase: 'active', value: 1 }],
            ['test:progress', { requestId: 'operation-a', phase: 'complete', value: 100 }],
        ]);
        expect(otherSend).not.toHaveBeenCalled();
    });
});
