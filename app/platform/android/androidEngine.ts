import type { TOcrModelCode } from '@contracts/ocrLanguages';
import type { IEngineOptions } from '@contracts/engine';
import { assertNever } from '@contracts/assertNever';
import { BrowserLogger } from '@app/utils/browserLogger';
import { evbShell } from './bridge';
import { blobChunks, sendDocument } from './androidDocumentTransport';

declare global {
    interface WindowEventMap {
        'evb-open-updates': Event;
    }
}

export interface IAndroidEngineOptions extends IEngineOptions {
    /** Consumes the native output before the foreground service releases it. */
    accept?: (output: Blob) => Promise<void>;
}

const PDF_OUTPUT_KINDS: ReadonlySet<string> = new Set(['images-to-pdf', 'optimize', 'scan-convert', 'djvu-to-pdf', 'ocr']);

interface IEngineResult {
    output: Blob | null;
    report: unknown;
}

type TStatus = Awaited<ReturnType<typeof evbShell.engineStatus>>;
type TJob = NonNullable<TStatus['job']>;

let submitting = false;
let active:
    | {
          id: string;
          options: IAndroidEngineOptions;
          resolve: (result: IEngineResult) => void;
          reject: (error: unknown) => void;
      }
    | undefined;
let recover: ((output: Blob) => Promise<void>) | undefined;

function cancelled() {
    return new DOMException('Document processing cancelled', 'AbortError');
}

async function readOutput(job: TJob, signal?: AbortSignal) {
    if (!job.size) {
        return null;
    }
    const response = await fetch('/_evb/engine/out/' + job.id + '/output', {
        cache: 'no-store',
        redirect: 'error',
        signal: signal ?? null,
    });
    if (response.status !== 200) {
        throw new Error('Cannot read the processed document');
    }
    const output = await response.blob();
    if (output.size !== job.size) {
        throw new Error('Incomplete document output');
    }
    return output.slice(0, output.size, PDF_OUTPUT_KINDS.has(job.kind) ? 'application/pdf' : 'application/octet-stream');
}

async function refresh() {
    if (submitting || (!active && !recover)) {
        return;
    }
    const caller = active;
    const { visible, job, report } = await evbShell.engineStatus();
    if (!visible || submitting || caller !== active) {
        return;
    }
    if (caller && job?.id !== caller.id) {
        caller.reject(cancelled());
        return;
    }
    if (!job) {
        return;
    }
    const { id, phase } = job;
    if (caller?.options.signal?.aborted) {
        if (phase === 'complete' || phase === 'failed') {
            await evbShell.acknowledgeEngine(id);
        } else {
            await evbShell.cancelEngine(id);
        }
        caller.reject(cancelled());
        return;
    }
    if ((phase === 'running' || phase === 'complete') && job.completed !== undefined && job.total !== undefined) {
        caller?.options.onProgress?.(job.completed, job.total);
    }
    switch (phase) {
        case 'queued':
        case 'running':
            return;
        case 'paused': {
            const { action } = await evbShell.promptEngine(job.reason ?? 'interrupted');
            if (action === 'discard' || caller?.options.signal?.aborted) {
                await evbShell.cancelEngine(id);
                caller?.reject(cancelled());
            } else if (action === 'resume') {
                await evbShell.resumeEngine(id);
                wake();
            }
            return;
        }
        case 'failed':
            if (!caller && (await evbShell.promptEngine('failed')).action === 'later') {
                return;
            }
            await evbShell.acknowledgeEngine(id);
            caller?.reject(Object.assign(new Error(job.message ?? 'Document processing failed'), { code: job.code }));
            return;
        case 'complete': {
            if (!caller) {
                // A replacement renderer has no authority to edit the current
                // tab. Only PDF-producing jobs can be imported as a new
                // document; scan-detect produces internal page records, not a PDF,
                // and its review lived in the replaced renderer.
                if (PDF_OUTPUT_KINDS.has(job.kind) && job.size && recover) {
                    const output = await readOutput(job);
                    if (output) {
                        await recover(output);
                    }
                } else if (
                    (await evbShell.promptEngine(job.kind === 'scan-detect' ? 'review-unavailable' : 'complete')).action === 'later'
                ) {
                    return;
                }
                await evbShell.acknowledgeEngine(id);
                return;
            }
            const output = await readOutput(job, caller.options.signal).catch(async (error: unknown) => {
                if (caller.options.signal?.aborted) {
                    await evbShell.acknowledgeEngine(id);
                }
                throw error;
            });
            if (output && caller.options.accept) {
                try {
                    await caller.options.accept(output);
                } catch (error) {
                    if (caller.options.signal?.aborted) {
                        await evbShell.acknowledgeEngine(id);
                    }
                    throw error;
                }
            }
            await evbShell.acknowledgeEngine(id);
            caller.resolve({ output: output && caller.options.accept ? null : output, report });
            return;
        }
        default:
            return assertNever(phase);
    }
}

// Events are invalidations. Re-read after attach and on every return to the
// foreground, even when a renderer missed all progress and terminal events.
let dirty = false;
let reading = false;
function wake() {
    dirty = true;
    if (reading) {
        return;
    }
    reading = true;
    void (async () => {
        try {
            while (dirty) {
                dirty = false;
                await refresh();
            }
        } catch (error) {
            if (active) {
                active.reject(error);
            } else {
                BrowserLogger.warn('documents', 'Cannot recover Android document processing', { error });
            }
        } finally {
            reading = false;
        }
    })();
}

let listener: ReturnType<typeof evbShell.onEngineJob> | undefined;

function listen() {
    listener ??= evbShell.onEngineJob(({ route }) => {
        if (route === 'updates') {
            window.dispatchEvent(new Event('evb-open-updates'));
        } else {
            wake();
        }
    });
    return listener;
}

function detachIfIdle() {
    if (!recover && !active && !submitting && listener) {
        void listener.then((handle) => handle.remove());
        listener = undefined;
    }
}

export function observeAndroidEngine(open: (output: Blob) => Promise<void>) {
    recover = open;
    void listen().then(wake);
    return () => {
        if (recover === open) {
            recover = undefined;
        }
        detachIfIdle();
    };
}

export async function installOcrModel(code: TOcrModelCode, bytes: Uint8Array<ArrayBuffer>, signal: AbortSignal) {
    await sendDocument('ocr-model', code, 'application/octet-stream', bytes.byteLength, blobChunks(new Blob([bytes])), signal);
}

export async function runAndroidEngine(
    job: { kind: string; options: unknown },
    inputs: readonly Blob[],
    options: IAndroidEngineOptions = {},
): Promise<IEngineResult> {
    if (submitting || active) {
        throw new Error('Document processing is busy');
    }
    submitting = true;
    const snapshots: string[] = [];
    const { signal } = options;
    try {
        await listen();
        for (const input of inputs) {
            snapshots.push(await sendDocument('engine', 'input', 'application/octet-stream', input.size, blobChunks(input), signal));
        }
        signal?.throwIfAborted();
        const { id } = await evbShell.submitEngine({ ...job, inputs: [...snapshots] });
        snapshots.length = 0;
        submitting = false;
        signal?.addEventListener('abort', wake);
        try {
            return await new Promise<IEngineResult>((resolve, reject) => {
                active = { id, options, resolve, reject };
                wake();
            });
        } finally {
            signal?.removeEventListener('abort', wake);
            active = undefined;
        }
    } finally {
        submitting = false;
        detachIfIdle();
        await Promise.allSettled(snapshots.map((id) => evbShell.finishDocument({ id, abort: true })));
    }
}
