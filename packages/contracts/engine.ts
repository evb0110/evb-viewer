import type { Event, Job, JobResult } from './engine.generated';

export interface IEngineOptions {
    signal?: AbortSignal | undefined;
    onProgress?: ((completed: number, total: number) => void) | undefined;
    scratch?: string | undefined;
}

export interface IEngineResult<K extends Job['kind'], T> {
    output: T | null;
    report: Extract<JobResult, { kind: K }>['report'];
}

export function engineError(event: Extract<Event, { type: 'error' }>) {
    return Object.assign(new Error(event.message), { code: event.code });
}

/** The matching Rust executable and WASM module serialize this generated union. */
export function readEngineEvent(json: string): Event {
    return JSON.parse(json);
}
