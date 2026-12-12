import { EventEmitter } from 'node:events';
import type { BrowserWindow } from 'electron';
import { describe, expect, it, vi } from 'vitest';
import { onWindowClosed } from '@electron/window/onWindowClosed';

class FakeWindow extends EventEmitter {
    destroyed = false;

    isDestroyed() {
        return this.destroyed;
    }

    emitClosed() {
        this.destroyed = true;
        this.emit('closed');
    }
}

describe('onWindowClosed', () => {
    it('multiplexes many listeners through a single underlying once("closed") listener in registration order', () => {
        const fakeWindow = new FakeWindow();
        const warningSpy = vi.fn();
        process.on('warning', warningSpy);
        try {
            const calls: number[] = [];
            for (let index = 0; index < 15; index += 1) {
                onWindowClosed(fakeWindow as unknown as BrowserWindow, () => {
                    calls.push(index);
                });
            }

            expect(fakeWindow.listenerCount('closed')).toBe(1);

            fakeWindow.emitClosed();

            expect(calls).toEqual(Array.from({ length: 15 }, (_, index) => index));
            expect(fakeWindow.listenerCount('closed')).toBe(0);
            expect(warningSpy).not.toHaveBeenCalled();
        } finally {
            process.removeListener('warning', warningSpy);
        }
    });

    it('detaches the underlying closed listener when the last registered callback is disposed', () => {
        const fakeWindow = new FakeWindow();
        const first = vi.fn();
        const second = vi.fn();

        const disposeFirst = onWindowClosed(fakeWindow as unknown as BrowserWindow, first);
        const disposeSecond = onWindowClosed(fakeWindow as unknown as BrowserWindow, second);
        expect(fakeWindow.listenerCount('closed')).toBe(1);

        disposeFirst();
        expect(fakeWindow.listenerCount('closed')).toBe(1);

        // Disposing twice is a no-op.
        disposeFirst();
        expect(fakeWindow.listenerCount('closed')).toBe(1);

        disposeSecond();
        expect(fakeWindow.listenerCount('closed')).toBe(0);

        fakeWindow.emitClosed();
        expect(first).not.toHaveBeenCalled();
        expect(second).not.toHaveBeenCalled();
    });

    it('runs every remaining listener before rethrowing a single error or AggregateError for multiple errors', () => {
        const singleErrorWindow = new FakeWindow();
        const calls: string[] = [];
        onWindowClosed(singleErrorWindow as unknown as BrowserWindow, () => {
            calls.push('first');
            throw new Error('boom-1');
        });
        onWindowClosed(singleErrorWindow as unknown as BrowserWindow, () => {
            calls.push('second');
        });

        expect(() => singleErrorWindow.emitClosed()).toThrow('boom-1');
        expect(calls).toEqual(['first', 'second']);

        const multiErrorWindow = new FakeWindow();
        const multiCalls: string[] = [];
        onWindowClosed(multiErrorWindow as unknown as BrowserWindow, () => {
            multiCalls.push('a');
            throw new Error('err-a');
        });
        onWindowClosed(multiErrorWindow as unknown as BrowserWindow, () => {
            multiCalls.push('b');
        });
        onWindowClosed(multiErrorWindow as unknown as BrowserWindow, () => {
            multiCalls.push('c');
            throw new Error('err-c');
        });

        let caught: unknown;
        try {
            multiErrorWindow.emitClosed();
        } catch (error) {
            caught = error;
        }
        expect(multiCalls).toEqual(['a', 'b', 'c']);
        expect(caught).toBeInstanceOf(AggregateError);
        expect((caught as AggregateError).errors.map((error) => (error as Error).message)).toEqual(['err-a', 'err-c']);
    });
});
