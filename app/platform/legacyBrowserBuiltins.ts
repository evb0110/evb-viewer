// Firefox 115 ESR is the last Firefox for Windows 7, 8 and 8.1. The app and
// evb-pdf-rs call these built-ins, which it lacks. Each fallback installs only
// where the browser lacks the built-in. The client plugin and every worker
// entry import this module first.

function installStatic(target: object, name: string, value: (...args: never[]) => unknown) {
    if (!(name in target)) {
        Object.defineProperty(target, name, { configurable: true, writable: true, value });
    }
}

installStatic(Promise, 'withResolvers', function withResolvers<T>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<T>((settle, fail) => {
        resolve = settle;
        reject = fail;
    });
    return { promise, resolve, reject };
});

installStatic(Map, 'groupBy', function groupBy<K, T>(items: Iterable<T>, keyOf: (item: T, index: number) => K) {
    const groups = new Map<K, T[]>();
    let index = 0;
    for (const item of items) {
        const key = keyOf(item, index++);
        const group = groups.get(key);
        if (group) {
            group.push(item);
        } else {
            groups.set(key, [item]);
        }
    }
    return groups;
});

// Sources hold only a weak reference to the combined signal, as the native
// AbortSignal.any does, so a long-lived source does not keep every combined
// signal alive. The registry drops their listeners once it is collected.
interface ICombinedSignalSources {
    readonly sources: readonly AbortSignal[];
    readonly onAbort: () => void;
}

const combinedSignalControllers = new WeakMap<AbortSignal, AbortController>();
const combinedSignalCleanup = new FinalizationRegistry<ICombinedSignalSources>(({ sources, onAbort }) => {
    for (const source of sources) {
        source.removeEventListener('abort', onAbort);
    }
});

installStatic(AbortSignal, 'any', function any(signals: Iterable<AbortSignal>) {
    const sources = [...signals];
    const controller = new AbortController();
    const aborted = sources.find((source) => source.aborted);
    if (aborted) {
        controller.abort(aborted.reason);
        return controller.signal;
    }
    const combined = new WeakRef(controller.signal);
    combinedSignalControllers.set(controller.signal, controller);
    const onAbort = () => {
        for (const source of sources) {
            source.removeEventListener('abort', onAbort);
        }
        const signal = combined.deref();
        const reason = sources.find((source) => source.aborted)?.reason;
        if (signal) {
            combinedSignalControllers.get(signal)?.abort(reason);
        }
    };
    for (const source of sources) {
        source.addEventListener('abort', onAbort);
    }
    combinedSignalCleanup.register(controller.signal, { sources, onAbort });
    return controller.signal;
});
