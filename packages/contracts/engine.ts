import type { Event, Job, JobResult } from './engine.generated';

export interface IEngineOptions {
    signal?: AbortSignal | undefined;
    onProgress?: ((completed: number, total: number) => void) | undefined;
    scratch?: string | undefined;
}

export type TEngineRelease = 'discard' | { stored: string };

/** A finished result its host still keeps, until the caller has stored it. */
export interface IEngineHold {
    /** Name a stored document for recovery, explicitly discard, or release after an external write. */
    release(outcome?: TEngineRelease): Promise<void>;
    /** The result could not be stored: the host keeps it and delivers it again. */
    keep(): void;
}

export interface IEngineResult<K extends Job['kind'], T> {
    output: T | null;
    report: Extract<JobResult, { kind: K }>['report'];
    /** Set when the caller asked to hold an output and the host can keep one. */
    hold?: IEngineHold | undefined;
}

/**
 * Runs `write`, which takes over a held result: everything between the engine's end and the stored document belongs in
 * it. The caller releases the hold once the result is taken over. Otherwise it ends here: a cancelled result is
 * discarded, and a failed one stays with its host, which delivers it again as a document of its own.
 */
export async function storeEngineResult<T>(hold: IEngineHold | undefined, signal: AbortSignal | undefined, write: () => Promise<T>) {
    try {
        return await write();
    } catch (error) {
        if (signal?.aborted) {
            await hold?.release('discard');
        } else {
            hold?.keep();
        }
        throw error;
    }
}

export function engineError(event: Extract<Event, { type: 'error' }>) {
    return Object.assign(new Error(event.message), { code: event.code });
}

/** The matching Rust executable and WASM module serialize this generated union. */
export function readEngineEvent(json: string): Event {
    return JSON.parse(json);
}
