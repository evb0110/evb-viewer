import type { TOcrModelCode } from '@contracts/ocrLanguages';
import type { IEngineHold, IEngineOptions, TEngineRelease } from '@contracts/engine';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import { BrowserLogger } from '@app/utils/browserLogger';
import { safeGetLocalStorageItem, safeRemoveLocalStorageItem, safeSetLocalStorageItem } from '@app/utils/localStorage';
import { reportDocumentNotice } from '@app/utils/managedDocuments';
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
    /** Leaves the output with the foreground service until the caller releases the returned `hold`. */
    hold?: boolean | undefined;
}

const PDF_OUTPUT_KINDS: ReadonlySet<string> = new Set(['images-to-pdf', 'optimize', 'scan-convert', 'djvu-to-pdf', 'ocr']);

interface IEngineResult {
    output: Blob | null;
    report: unknown;
    hold?: IEngineHold;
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
/** Imports a finished PDF whose caller is gone. May run again for the same job, and must not import it twice. */
type TRecover = (output: Blob, jobId: string, stored?: string) => Promise<void>;
let recover: TRecover | undefined;
/** The finished job whose caller is still storing the output. */
let held: string | undefined;
/** The recovery now importing an output. It never rejects. */
let delivering: Promise<void> | undefined;
/** The job whose failed recovery was reported, so that each return to the foreground does not report it again. */
let reported: string | undefined;

// A previous client wrote only the job ID. That cannot distinguish adoption from discard.
const OUTCOME_KEY = 'evb-viewer:android:engine-outcome';
const OUTCOME_SCHEMA = v.pipe(
    v.string(),
    v.parseJson(),
    v.object({ id: v.string(), outcome: v.union([v.literal('discard'), v.object({ stored: v.string() })]) }),
);

function previousOutcome(id: string) {
    const parsed = v.safeParse(OUTCOME_SCHEMA, safeGetLocalStorageItem(OUTCOME_KEY));
    return parsed.success && parsed.output.id === id ? parsed.output.outcome : undefined;
}

async function settle(id: string, outcome?: TEngineRelease) {
    // A stored ref is a hint for the next read. Only an explicit discard authorizes deletion on its own.
    if (outcome) {
        safeSetLocalStorageItem(OUTCOME_KEY, JSON.stringify({ id, outcome }));
    }
    try {
        await evbShell.acknowledgeEngine(id);
        // The hint may contain a private filename. Keep it only while this acknowledgement is outstanding.
        if (previousOutcome(id)) {
            safeRemoveLocalStorageItem(OUTCOME_KEY);
        }
    } catch (error) {
        BrowserLogger.warn('documents', 'Cannot acknowledge finished Android document processing', { error });
    }
}

function holdOutput(id: string, signal?: AbortSignal): IEngineHold {
    held = id;
    const end = () => {
        held = undefined;
        wake();
    };
    let released: Promise<void> | undefined;
    const release = async (outcome?: TEngineRelease) => {
        if (held === id) {
            released ??= settle(id, outcome).then(end);
            await released;
        }
    };
    // A cancelled caller may never see its result, and must not leave the service occupied.
    if (signal?.aborted) {
        void release('discard');
    } else {
        signal?.addEventListener('abort', () => void release('discard'), { once: true });
    }
    return {
        release,
        keep() {
            if (held === id) {
                end();
            }
        },
    };
}

async function deliver(job: TJob, open: TRecover, stored?: string) {
    const { id } = job;
    try {
        const output = await readOutput(job);
        if (output) {
            await open(output, id, stored);
        }
        await settle(id);
    } catch (error) {
        BrowserLogger.warn('documents', 'Cannot store recovered Android document processing', { error });
        if (reported !== id) {
            reported = id;
            reportDocumentNotice({
                kind: 'result-unsaved',
                retry: () => {
                    reported = undefined;
                    wake();
                },
                discard: () => settle(id, 'discard'),
            });
        }
    }
}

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
    if (!caller && id === held) {
        return;
    }
    const outcome = !caller ? previousOutcome(id) : undefined;
    if (outcome === 'discard') {
        await settle(id);
        return;
    }
    if (caller?.options.signal?.aborted) {
        if (phase === 'complete' || phase === 'failed') {
            await settle(id, 'discard');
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
                // document; scan-detect produces internal page records, not a PDF.
                if (PDF_OUTPUT_KINDS.has(job.kind) && job.size && recover) {
                    delivering = deliver(job, recover, outcome?.stored);
                    await delivering;
                    return;
                }
                if ((await evbShell.promptEngine(job.kind === 'scan-detect' ? 'review' : 'complete')).action === 'later') {
                    return;
                }
                await evbShell.acknowledgeEngine(id);
                return;
            }
            const output = await readOutput(job, caller.options.signal).catch(async (error: unknown) => {
                if (caller.options.signal?.aborted) {
                    await settle(id, 'discard');
                }
                throw error;
            });
            if (output && caller.options.accept) {
                try {
                    await caller.options.accept(output);
                } catch (error) {
                    if (caller.options.signal?.aborted) {
                        await settle(id, 'discard');
                    }
                    throw error;
                }
            }
            if (output && caller.options.hold) {
                caller.resolve({ output, report, hold: holdOutput(id, caller.options.signal) });
                return;
            }
            await settle(id);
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

export function observeAndroidEngine(open: TRecover) {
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
    if (submitting || active || held) {
        throw new Error('Document processing is busy');
    }
    submitting = true;
    const snapshots: string[] = [];
    const { signal } = options;
    try {
        await listen();
        // The service has one slot; a result being recovered is about to free it.
        await delivering;
        signal?.throwIfAborted();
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
            // Whatever this run left in the service, such as an output it could not store, now belongs to recovery.
            wake();
        }
    } finally {
        submitting = false;
        detachIfIdle();
        await Promise.allSettled(snapshots.map((id) => evbShell.finishDocument({ id, abort: true })));
    }
}
