import { randomUUID } from 'node:crypto';
import { createAbortError } from '@electron/utils/abort';

/**
 * The one registry of cancellable command work, for native subprocesses and
 * both WASM worker pools alike. A command joins a group by name (its
 * `cancelGroup`), registers the cancel handler of whatever stage it is in
 * (broker admission, queue, worker startup, running), and records the proof
 * that its child or worker exited. Canceling a group runs every active
 * handler; waiting on it also waits for proofs of work that is already
 * stopping.
 *
 * An explicit scope (`openCommandCancellationScope`) owns a group for a whole
 * job: once canceled it stays canceled until its owner closes it, so a stage
 * that registers later is canceled before it starts a child.
 */

/** Stops one command stage and resolves whether its child or worker is proven gone. */
export type TCommandCancelHandler = (reason: unknown) => Promise<boolean>;

interface ICommandCancelBatchHook {
    begin(): void;
    end(): void;
}

interface IScopeState {
    controller: AbortController;
    closed: boolean;
    unprovenExit: boolean;
}

interface ICommandCancelGroup {
    handlers: Set<TCommandCancelHandler>;
    proofs: Set<Promise<boolean>>;
    scope: IScopeState | null;
}

const groups = new Map<string, ICommandCancelGroup>();
const batchHooks = new Set<ICommandCancelBatchHook>();

function getGroup(name: string): ICommandCancelGroup {
    let group = groups.get(name);
    if (group === undefined) {
        group = { handlers: new Set(), proofs: new Set(), scope: null };
        groups.set(name, group);
    }
    return group;
}

function pruneGroup(name: string, group: ICommandCancelGroup) {
    if (group.handlers.size === 0 && group.proofs.size === 0 && group.scope === null && groups.get(name) === group) {
        groups.delete(name);
    }
}

function isScopeCanceled(group: ICommandCancelGroup | undefined) {
    return group?.scope?.controller.signal.aborted === true && !group.scope.closed;
}

function cancelReason(group: ICommandCancelGroup) {
    const reason: unknown = group.scope?.controller.signal.reason;
    return reason instanceof Error ? reason : createAbortError('Operation canceled');
}

/**
 * Lets a pool hold its own dispatch while one cancellation runs every handler,
 * so nothing queued behind a canceled task starts in between.
 */
export function registerCommandCancelBatchHook(hook: ICommandCancelBatchHook): () => void {
    batchHooks.add(hook);
    return () => {
        batchHooks.delete(hook);
    };
}

function runBatched<T>(run: () => T): T {
    const hooks = [...batchHooks];
    for (const hook of hooks) {
        hook.begin();
    }
    try {
        return run();
    } finally {
        for (const hook of hooks) {
            hook.end();
        }
    }
}

/**
 * Keeps `proof` until it settles so a later cancel-and-wait on the group waits
 * for it too. The same proof is held once.
 */
export function trackCommandExitProof(groupName: string | undefined, proof: Promise<boolean>): void {
    if (!groupName) {
        return;
    }
    const group = getGroup(groupName);
    if (group.proofs.has(proof)) {
        return;
    }
    group.proofs.add(proof);
    const release = (proven: boolean) => {
        if (!proven && group.scope !== null) {
            group.scope.unprovenExit = true;
        }
        group.proofs.delete(proof);
        pruneGroup(groupName, group);
    };
    void proof.then(release, () => release(false));
}

function invokeHandler(groupName: string, handler: TCommandCancelHandler, reason: unknown): Promise<boolean> {
    let proof: Promise<boolean>;
    try {
        proof = handler(reason);
    } catch {
        proof = Promise.resolve(false);
    }
    trackCommandExitProof(groupName, proof);
    return proof;
}

/**
 * Registers the cancel handler of a command's current stage. Returns its
 * unregistration. A handler registered against a canceled live scope runs on
 * the next microtask, so a late stage stops before it starts a child.
 */
export function registerCommandCancelHandler(groupName: string | undefined, handler: TCommandCancelHandler): () => void {
    if (!groupName) {
        return () => undefined;
    }
    const group = getGroup(groupName);
    group.handlers.add(handler);
    if (isScopeCanceled(group)) {
        queueMicrotask(() => {
            if (group.handlers.has(handler)) {
                void invokeHandler(groupName, handler, cancelReason(group));
            }
        });
    }
    return () => {
        group.handlers.delete(handler);
        pruneGroup(groupName, group);
    };
}

/** Whether `groupName` belongs to a live explicit scope that was canceled. */
export function isCommandCancelGroupCanceled(groupName: string | undefined): boolean {
    return groupName !== undefined && isScopeCanceled(groups.get(groupName));
}

function markScopeCanceled(group: ICommandCancelGroup) {
    if (group.scope !== null && !group.scope.closed && !group.scope.controller.signal.aborted) {
        group.scope.controller.abort(createAbortError('Operation canceled'));
    }
}

/** Cancels every active command in the group. Returns whether any was running. */
export function cancelCommandGroup(groupName: string): boolean {
    const group = groups.get(groupName);
    if (group === undefined) {
        return false;
    }
    markScopeCanceled(group);
    const handlers = [...group.handlers];
    if (handlers.length === 0) {
        return false;
    }
    const reason = cancelReason(group);
    runBatched(() => {
        for (const handler of handlers) {
            void invokeHandler(groupName, handler, reason);
        }
    });
    return true;
}

/**
 * Cancels the group and waits until every child and worker it started is
 * proven gone. Resolves `null` when the group has no active or stopping work,
 * and `false` when any termination could not be proven.
 */
export async function cancelCommandGroupAndWait(groupName: string): Promise<boolean | null> {
    const group = groups.get(groupName);
    if (group === undefined) {
        return null;
    }
    markScopeCanceled(group);
    const handlers = [...group.handlers];
    if (handlers.length === 0 && group.proofs.size === 0) {
        return group.scope?.unprovenExit ? false : null;
    }
    const reason = cancelReason(group);
    const proofs = runBatched(() => [...group.proofs, ...handlers.map((handler) => invokeHandler(groupName, handler, reason))]);
    const results = await Promise.allSettled(new Set(proofs));
    return !group.scope?.unprovenExit && results.every((result) => result.status === 'fulfilled' && result.value);
}

export interface ICommandCancellationScope {
    /** The `cancelGroup` every command of this job passes. */
    readonly name: string;
    /** Aborts when the scope is canceled. */
    readonly signal: AbortSignal;
    readonly canceled: boolean;
    /** Cancels the job's active commands and every later one. Returns whether any was running. */
    cancel(): boolean;
    /** Cancels and resolves whether every child the job started is proven gone. */
    cancelAndWait(): Promise<boolean>;
    /** Ends the scope once the job's commands settled; the group name is free again. */
    close(): void;
}

/**
 * Opens the explicit cancellation scope one job owns from its start until its
 * commands settle. `name` keeps an existing group name; otherwise a unique one
 * is made from `prefix`.
 */
export function openCommandCancellationScope(options: { name?: string; prefix?: string } = {}): ICommandCancellationScope {
    const name = options.name ?? `${options.prefix ?? 'command'}:${randomUUID()}`;
    const group = getGroup(name);
    const state: IScopeState = { controller: new AbortController(), closed: false, unprovenExit: false };
    group.scope = state;
    return {
        name,
        signal: state.controller.signal,
        get canceled() {
            return state.controller.signal.aborted;
        },
        cancel: () => (state.closed ? false : cancelCommandGroup(name)),
        cancelAndWait: async () => (state.closed ? true : ((await cancelCommandGroupAndWait(name)) ?? true)),
        close: () => {
            if (state.closed) {
                return;
            }
            state.closed = true;
            if (group.scope === state) {
                group.scope = null;
            }
            pruneGroup(name, group);
        },
    };
}
