import { afterEach, describe, expect, it, vi } from 'vitest';

const BUILTINS = [
    [Promise, 'withResolvers'],
    [AbortSignal, 'any'],
    [Map, 'groupBy'],
] as const;
const native = BUILTINS.map(([target, name]) => [target, name, Object.getOwnPropertyDescriptor(target, name)] as const);

// Firefox 115 ESR lacks these built-ins; remove them, then install the fallbacks.
async function installFallbacks() {
    for (const [target, name] of BUILTINS) {
        Reflect.deleteProperty(target, name);
    }
    vi.resetModules();
    await import('@app/platform/legacyBrowserBuiltins');
}

afterEach(() => {
    for (const [target, name, descriptor] of native) {
        if (descriptor) {
            Object.defineProperty(target, name, descriptor);
        }
    }
});

describe('legacy browser built-in fallbacks', () => {
    it('keep the native built-ins where the browser has them', async () => {
        vi.resetModules();
        await import('@app/platform/legacyBrowserBuiltins');
        for (const [target, name, descriptor] of native) {
            expect(Object.getOwnPropertyDescriptor(target, name)).toEqual(descriptor);
        }
    });

    it('settle a Promise.withResolvers promise from outside', async () => {
        await installFallbacks();
        const resolved = Promise.withResolvers<number>();
        resolved.resolve(7);
        await expect(resolved.promise).resolves.toBe(7);
        const rejected = Promise.withResolvers<number>();
        rejected.reject(new Error('stop'));
        await expect(rejected.promise).rejects.toThrow('stop');
    });

    it('group items with Map.groupBy in order, passing each index', async () => {
        await installFallbacks();
        const indexes: number[] = [];
        const groups = Map.groupBy(['a1', 'b1', 'a2'], (item, index) => {
            indexes.push(index);
            return item[0];
        });
        expect([...groups]).toEqual([
            ['a', ['a1', 'a2']],
            ['b', ['b1']],
        ]);
        expect(indexes).toEqual([0, 1, 2]);
    });

    it('abort an AbortSignal.any signal with the first source reason', async () => {
        await installFallbacks();
        const first = new AbortController();
        const second = new AbortController();
        const combined = AbortSignal.any([first.signal, second.signal]);
        expect(combined.aborted).toBe(false);
        second.abort('second');
        first.abort('first');
        expect(combined.aborted).toBe(true);
        expect(combined.reason).toBe('second');
    });

    it('return an aborted AbortSignal.any signal for an already aborted source', async () => {
        await installFallbacks();
        const live = new AbortController();
        const done = new AbortController();
        done.abort('done');
        const combined = AbortSignal.any([live.signal, done.signal]);
        expect(combined.aborted).toBe(true);
        expect(combined.reason).toBe('done');
    });
});
