import {EventEmitter} from 'node:events';
import type {BrowserWindow} from 'electron';
import {describe, expect, it, vi} from 'vitest';
import {onWindowClosed} from '@electron/window/onWindowClosed';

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

            expect(calls).toEqual(Array.from({length: 15}, (_, index) => index));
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

    it('gives duplicate registrations of the same callback independent lifetimes', () => {
        const fakeWindow = new FakeWindow();
        const shared = vi.fn();

        const disposeFirst = onWindowClosed(fakeWindow as unknown as BrowserWindow, shared);
        onWindowClosed(fakeWindow as unknown as BrowserWindow, shared);
        disposeFirst();

        expect(fakeWindow.listenerCount('closed')).toBe(1);
        fakeWindow.emitClosed();
        expect(shared).toHaveBeenCalledTimes(1);
    });

    it('returns a no-op without attaching or invoking when the window is already destroyed or closing', () => {
        const destroyedWindow = new FakeWindow();
        destroyedWindow.destroyed = true;
        const destroyedListener = vi.fn();

        const dispose = onWindowClosed(destroyedWindow as unknown as BrowserWindow, destroyedListener);
        expect(destroyedWindow.listenerCount('closed')).toBe(0);
        expect(destroyedListener).not.toHaveBeenCalled();
        dispose();

        // Re-entrant registration inside a closed listener does not attach once
        // Electron marks the window destroyed before emitting closed.
        const closingWindow = new FakeWindow();
        const reentrantListener = vi.fn();
        onWindowClosed(closingWindow as unknown as BrowserWindow, () => {
            onWindowClosed(closingWindow as unknown as BrowserWindow, reentrantListener);
        });
        closingWindow.emitClosed();
        expect(closingWindow.listenerCount('closed')).toBe(0);
        expect(reentrantListener).not.toHaveBeenCalled();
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
