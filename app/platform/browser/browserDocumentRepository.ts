import * as v from 'valibot';
import { contentOf } from '@document-store/contentWitness';
import { markSearchablePdf } from '@app/utils/managedDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';
import {
    createDocument,
    type DocumentDirectory,
    forkDocument,
    type IDocumentStore,
    openDocument,
    type TBaselinePreparationResult,
    type TDocumentInit,
    type TDocumentInitSource,
    type TMutation,
    type TSaveResult,
} from '@document-store/documentDirectory';
import { createRevisionTokenCodec, OpenDocument, type TOpenMutationResult } from '@document-store/openDocument';
import type { IStoreFile } from '@document-store/storePort';
import { BROWSER_DOCUMENT_CHUNK_SIZE, BROWSER_MAX_FULL_READ_BYTES } from '@app/platform/browser/browserDocumentConstants';
import {
    browserDocumentRefId,
    createBrowserDocumentRef,
    getBrowserDocumentFileName,
    managedPdfSource,
} from '@app/platform/browser/browserDocumentRefs';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { canceledWrite, pushRevisionStream, streamWriter } from '@app/platform/browser/browserRevisionStream';
import { BROWSER_DOCUMENT_FULL_READ_TOO_LARGE, BrowserDocumentReadError } from '@app/platform/browser/browserDocumentReadError';
import { emitBrowserDocumentPersistenceWarning } from '@app/platform/browser/browserDocumentPersistenceWarnings';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import {
    browserPublication,
    fileFact,
    handleDestination,
    handleKeyOf,
    isPickedFileGone,
    readPickedFile,
    readPickedFileItself,
    rememberFileHandle,
    resolveFileHandle,
    storeFileHandle,
} from '@app/platform/browser/browserPublication';
import { computeDjvuComponentGroupContentIdentity, hasBrowserDjvuComponentGroupKey } from '@app/platform/browser/browserDjvuComponentStore';
import { BrowserRecentFilesStore, normalizeProvenContentIdentity } from '@app/platform/browser/browserRecentFilesStore';
import {
    blobContentWitness,
    browserWitnessPort,
    createMemoryStorePort,
    type IBlobWitnessTask,
    isOpfsStorePort,
    notifyBrowserStorePageRead,
    openBrowserStorePort,
    storeFileBlob,
    writeWithCombineScratch,
} from '@app/platform/browser/browserStorePort';
import { holdBrowserLock, runBrowserLock } from '@app/platform/browser/runBrowserLock';
import { createMissingRevisionError, createStaleRevisionError } from '@contracts/documentMutationErrors';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IDocumentBaselineCheckWaitEvent } from '@contracts/electronApiDocuments';
import {
    requireDocumentRevisionToken,
    type IDocumentRevisionChangedEvent,
    type IDocumentRevisionInfo,
    type TDocumentRevisionChangeReason,
    type TDocumentRevisionToken,
} from '@contracts/documentRevision';
import type { IRecentReadingView } from '@contracts/recentReadingView';
import { safeJsonParse } from '@contracts/safeJsonParse';
import { createEpochMs } from '@contracts/timestamps';

const MANIFEST_WITNESS_SCHEMA = v.object({
    baseline: v.optional(v.string()),
    current: v.optional(
        v.object({
            witness: v.optional(v.string()),
        }),
    ),
});

const DOCUMENT_LOCK_WAIT_MS = 10_000;
const DEFAULT_BASELINE_VERIFICATION_TIMEOUT_MS = 60_000;
const BROWSER_REVISION_CODEC = createRevisionTokenCodec('browser');
export const browserDocumentLockName = (id: string) => `evb-document:${id}`;

type TEntryKind = 'source' | 'working' | 'output';
type TRetention = 'durable' | 'transient';
type TSaveKind = 'pdf' | 'docx' | 'generic';
type TExpectedToken = TDocumentRevisionToken | null | undefined;
interface IRevisionOptions {
    strict?: boolean;
    expectedByteRevision?: number;
    expectedInstance?: symbol;
    allowStagedBase?: boolean;
}

interface IDeferredBaselineProof {
    readonly expectedMetadata: string;
    readonly baseline: string;
}

interface IDeferredBaselineAttempt {
    readonly token: symbol;
    promise: Promise<TBaselinePreparationResult>;
    task: IBlobWitnessTask | null;
    background: boolean;
    readonly abort: () => void;
    readonly promoteDeadline: (timeoutMs: number) => void;
}

interface IDeferredBaseline {
    readonly file: File;
    readonly metadataWitness: string;
    readonly handle: FileSystemFileHandle;
    cancelled: boolean;
    proof: IDeferredBaselineProof | null;
    inFlight: IDeferredBaselineAttempt | null;
    waitingCount: number;
}

export interface IBrowserDocumentStoreOptions {
    baselineVerificationTimeoutMs?: number;
}

function createVerificationAbortError() {
    return new DOMException('Baseline verification was canceled', 'AbortError');
}

function createVerificationTimeoutError(timeoutMs: number) {
    return new DOMException(`Baseline verification timed out after ${timeoutMs}ms`, 'TimeoutError');
}

interface IRaceControl<T> {
    readonly promise: Promise<T>;
    readonly armTimeout: (timeoutMs: number) => void;
    readonly cancel: (reason?: Error) => void;
}

function raceCancellable<T>(
    work: Promise<T>,
    signal: AbortSignal,
    options?: { timeoutMs?: number; onTimeout?: (error: Error) => void },
): IRaceControl<T> {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const clearTimer = () => {
        if (timer !== null) {
            clearTimeout(timer);
            timer = null;
        }
    };
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    const cleanup = () => {
        clearTimer();
        signal.removeEventListener('abort', onAbort);
    };
    const finishResolve = (value: T) => {
        if (settled) {
            return;
        }
        settled = true;
        cleanup();
        resolve(value);
    };
    const finishReject = (error: unknown) => {
        if (settled) {
            return;
        }
        settled = true;
        cleanup();
        reject(error);
    };
    const onAbort = () => {
        finishReject(signal.reason instanceof Error ? signal.reason : createVerificationAbortError());
    };
    if (signal.aborted) {
        onAbort();
    } else {
        signal.addEventListener('abort', onAbort, { once: true });
    }
    const armTimeout = (ms: number) => {
        if (settled || !Number.isFinite(ms) || ms <= 0) {
            return;
        }
        clearTimer();
        timer = setTimeout(() => {
            if (settled) {
                return;
            }
            const timeoutError = createVerificationTimeoutError(ms);
            options?.onTimeout?.(timeoutError);
            finishReject(timeoutError);
        }, ms);
    };
    if (!settled && options?.timeoutMs !== undefined) {
        armTimeout(options.timeoutMs);
    }
    void work.then(finishResolve, finishReject);
    return {
        promise,
        armTimeout,
        cancel(reason?: Error) {
            finishReject(reason ?? createVerificationAbortError());
        },
    };
}

export interface IBrowserDocumentEntry {
    ref: TDocumentRef;
    fileName: string;
    mimeType: string;
    kind: TEntryKind;
    retention: TRetention;
    saveKind: TSaveKind;
    saveName: string;
    saveHandle: FileSystemFileHandle | null;
    sourceRef?: TDocumentRef;
    memoryOnly: boolean;
    fileSize: number;
    updatedAt: number;
    doc: DocumentDirectory | null;
    session: OpenDocument | null;
    store: IDocumentStore | null;
    file: File | null;
    release: (() => void) | null;
    instance: symbol;
    byteRevisionOffset?: number;
    retainedRevisions?: readonly TDocumentRevisionToken[];
    closed?: boolean;
    cleanupDeferred?: boolean;
    endStream?: (reason: unknown) => Promise<void>;
    deferredBaseline?: IDeferredBaseline | undefined;
}

type TEntryMeta = { [K in keyof IBrowserDocumentEntry]?: IBrowserDocumentEntry[K] | undefined };

interface IEntryOptions {
    kind?: TEntryKind;
    retention?: TRetention;
    saveKind?: TSaveKind;
    sourceRef?: string;
    saveHandle?: FileSystemFileHandle | null;
}

export interface IRegisterFileOptions extends IEntryOptions {
    ref?: TDocumentRef;
}

export interface ICreateStoredDocumentOptions extends IEntryOptions {
    ref?: TDocumentRef | undefined;
    mimeType: string;
    storageMode?: 'handle';
    /** Optional host-owned destination (e.g. Android MediaStore URI) already holding these exact bytes. */
    destination?: string | undefined;
    /**
     * Whether a full origin store may keep the document in memory instead (the default). False refuses with
     * `QuotaExceededError`, for data too large to copy into memory.
     */
    memoryFallback?: boolean;
    /** A finished result no file holds: it stays unsaved, so startup keeps and offers it, until `handOver`. */
    unsaved?: boolean;
}

interface IWriteOptions {
    expectedDocumentRevisionToken?: TExpectedToken;
    opened?: boolean;
    strictRevisionToken?: boolean;
    expectedByteRevision?: number | undefined;
    expectedInstance?: symbol;
}

export class BrowserDocumentSourceChangedError extends Error {
    public constructor(ref: string) {
        super(`The file changed since this document opened: ${getBrowserDocumentFileName(ref)}. Save a copy with Save As.`);
        this.name = 'BrowserDocumentSourceChangedError';
    }
}

const bytesBlob = (data: Uint8Array | ArrayBuffer | Blob) => (data instanceof Blob ? data : new Blob([data as BlobPart]));
const isErrorName = (error: unknown, name: string) => error instanceof Error && error.name === name;
const entryMeta = (options: IEntryOptions, extra: TEntryMeta = {}): TEntryMeta => {
    const kind = options.kind ?? 'source';
    return {
        kind,
        retention: options.retention ?? (kind === 'working' ? 'transient' : 'durable'),
        ...(options.saveKind ? { saveKind: options.saveKind } : {}),
        ...(options.sourceRef ? { sourceRef: parseDocumentRef(options.sourceRef) ?? undefined } : {}),
        ...extra,
    };
};

export class BrowserDocumentStore {
    private readonly entries = new Map<string, IBrowserDocumentEntry>();
    private readonly opening = new Set<readonly (string | undefined)[]>();
    private readonly hydrating = new Map<string, Promise<IBrowserDocumentEntry | null>>();
    private readonly fileRefs = new WeakMap<File, TDocumentRef>();
    private readonly namedSources = new Map<string, TDocumentRef>();
    private readonly revisionListeners = new Set<(event: IDocumentRevisionChangedEvent) => void>();
    private readonly removalListeners = new Set<(ref: string) => void>();
    private readonly baselineCheckWaitListeners = new Set<(event: IDocumentBaselineCheckWaitEvent) => void>();
    private readonly pendingRecentReconciles = new Set<TDocumentRef>();
    private readonly recentReconcileControllers = new Map<TDocumentRef, AbortController>();
    private storesPromise: Promise<{ durable: IDocumentStore | null; memory: IDocumentStore }> | null = null;
    private memoryStore: IDocumentStore | null = null;
    private hadDurable = false;
    private reopening: Promise<void> | null = null;
    private readonly recentFiles = new BrowserRecentFilesStore();
    public onDirectoryEdited: (id: string) => Promise<boolean | undefined> = async () => false;
    private readonly createStoreWorker: (() => Worker) | undefined;
    private readonly baselineVerificationTimeoutMs: number;

    private readonly publication: IDocumentStore['publication'] | undefined;
    public constructor(
        createStoreWorker?: () => Worker,
        publication?: IDocumentStore['publication'],
        options?: IBrowserDocumentStoreOptions,
    ) {
        this.publication = publication;
        this.createStoreWorker = createStoreWorker;
        this.baselineVerificationTimeoutMs = options?.baselineVerificationTimeoutMs ?? DEFAULT_BASELINE_VERIFICATION_TIMEOUT_MS;
    }

    private async openDurableStore(onFault: () => void) {
        const opened = await openBrowserStorePort(this.createStoreWorker, onFault);
        return {
            opened,
            durable: opened.durable
                ? ({
                      port: opened.port,
                      publication:
                          this.publication ??
                          getExternalDocuments()?.publicationForStore?.(opened.port) ??
                          getExternalDocuments()?.publication ??
                          browserPublication,
                  } satisfies IDocumentStore)
                : null,
        };
    }

    public async stores() {
        await this.reopening;
        const loading = (this.storesPromise ??= (async () => {
            let durable: IDocumentStore | null = null;
            const { opened, durable: d } = await this.openDurableStore(() => durable && void this.reopenDurableStore(durable));
            durable = d;
            this.hadDurable ||= durable !== null;
            this.memoryStore ??= {
                port: opened.durable ? createMemoryStorePort() : opened.port,
                publication: this.publication ?? getExternalDocuments()?.publication ?? browserPublication,
            };
            return { durable, memory: this.memoryStore };
        })());
        const res = await loading;
        if (!res.durable && this.hadDurable && this.storesPromise === loading) {
            this.storesPromise = null;
        }
        return res;
    }

    /**
     * Whether new documents get files in the origin private file system, which a worker can write by position.
     * Without one, documents live in memory and a worker returns what it writes as bytes.
     */
    public async keepsFiles() {
        const { durable } = await this.stores();
        return durable !== null && isOpfsStorePort(durable.port);
    }

    private durableEntries() {
        return this.openEntries().filter((e) => e.doc && !e.memoryOnly && !e.closed);
    }

    private reopenDurableStore(failed?: IDocumentStore): Promise<void> {
        if (this.reopening) {
            return this.reopening
                .catch(() => undefined)
                .then(async () => {
                    const cur = (await this.storesPromise?.catch(() => null))?.durable ?? null;
                    if (failed ? cur === failed : cur !== null && this.durableEntries().some((e) => e.store !== cur)) {
                        await this.reopenDurableStore(failed);
                    }
                });
        }
        const pending = runBrowserLock('evb-viewer:browser-store-reopen', async () => {
            const current = await this.storesPromise?.catch(() => null);
            const durable = current?.durable ?? null;
            if (failed ? durable !== failed : !durable) {
                return;
            }
            const affected = this.durableEntries().filter((entry) => Boolean(failed) || entry.store !== durable);
            for (const entry of affected) {
                void entry.endStream?.(canceledWrite()).catch(() => undefined);
                await entry.doc?.close().catch(() => undefined);
            }
            if (!failed) {
                for (const entry of affected) {
                    const opened = await this.openReboundEntry(entry, durable!);
                    if (opened) {
                        this.installReopened(entry, opened.doc, opened.session, durable!);
                    }
                }
                return;
            }
            this.storesPromise = null;
            for (let attempt = 0; attempt < 3; attempt += 1) {
                let freshFaulted = false;
                let published: IDocumentStore | null = null;
                const { durable: candidate } = await this.openDurableStore(() => {
                    freshFaulted = true;
                    void (published && this.reopenDurableStore(published));
                });
                if (freshFaulted) {
                    continue;
                }
                if (!candidate) {
                    return;
                }
                const reopened: Array<{ entry: IBrowserDocumentEntry; doc: DocumentDirectory; session: OpenDocument }> = [];
                for (const entry of affected) {
                    try {
                        const opened = await this.openReboundEntry(entry, candidate, () => freshFaulted);
                        if (opened) {
                            reopened.push({ entry, ...opened });
                        }
                    } catch {
                        if (freshFaulted) {
                            break;
                        }
                    }
                }
                if (freshFaulted) {
                    await Promise.all(reopened.map(({ doc }) => doc.close().catch(() => undefined)));
                    continue;
                }
                published = candidate;
                this.storesPromise = Promise.resolve({ durable: candidate, memory: current!.memory });
                for (const { entry, doc, session } of reopened) {
                    this.installReopened(entry, doc, session, candidate);
                }
                return;
            }
        }).finally(() => void (this.reopening === pending && (this.reopening = null)));
        return (this.reopening = pending);
    }

    private async openReboundEntry(entry: IBrowserDocumentEntry, store: IDocumentStore, isFaulted = () => false) {
        for (let retry = 0; retry < 3 && !isFaulted() && this.isActiveEntry(entry) && entry.doc; retry += 1) {
            let doc: DocumentDirectory | null = null;
            try {
                doc = await openDocument(store, entry.doc.id);
                const session = this.createSession(entry, doc);
                if (entry.retainedRevisions) {
                    await doc.retain([
                        ...entry.retainedRevisions.map((t) => session.parseRevisionId(t)),
                        ...doc.state().history.map((r) => r.id),
                    ]);
                }
                return { doc, session };
            } catch (error) {
                await doc?.close().catch(() => undefined);
                if (isFaulted() || isErrorName(error, 'NotFoundError')) {
                    return null;
                }
                if (retry === 2) {
                    throw error;
                }
                await Promise.resolve();
            }
        }
        return null;
    }

    private installReopened(entry: IBrowserDocumentEntry, doc: DocumentDirectory, session: OpenDocument, store: IDocumentStore) {
        if (!this.isActiveEntry(entry)) {
            void doc.close().catch(() => undefined);
            return;
        }
        const previous = this.tokenOf(entry);
        const prev = entry.doc!.state();
        const next = doc.state();
        const prevEpoch = this.byteRevisionOf(entry) ?? 0;
        const sameBytes =
            session.token() === previous &&
            next.current?.file === prev.current?.file &&
            next.current?.length === prev.current?.length &&
            next.baseline === prev.baseline;
        Object.assign(entry, { doc, session, store, byteRevisionOffset: sameBytes ? prevEpoch : prevEpoch + 1 });
        if (entry.deferredBaseline && !entry.deferredBaseline.cancelled) {
            if (contentOf(doc.state().baseline) !== undefined) {
                this.retireDeferredBaseline(entry, entry.deferredBaseline);
            } else {
                const deferred = entry.deferredBaseline;
                doc.setBaselinePreparer(
                    () => this.prepareDeferredBaseline(entry),
                    () => this.retireDeferredBaseline(entry, deferred),
                );
            }
        }
        this.commitEntry(entry, next.current?.length ?? 0, previous, sameBytes ? undefined : 'write');
    }

    private async syncDurableStore(entry: IBrowserDocumentEntry) {
        const durable = entry.doc && !entry.memoryOnly && !entry.closed ? (await this.stores()).durable : null;
        if (durable && entry.store !== durable) {
            await this.reopenDurableStore();
        }
    }

    private byteRevisionOf(entry: IBrowserDocumentEntry) {
        return entry.doc ? (entry.byteRevisionOffset ?? 0) + entry.doc.state().byteRevision : undefined;
    }

    private localByteRevision(entry: IBrowserDocumentEntry, epoch: number | undefined) {
        return epoch === undefined ? undefined : epoch - (entry.byteRevisionOffset ?? 0);
    }

    private withReopen<T>(task: Promise<T>): Promise<T> {
        return task.catch(async (error: unknown) => {
            await this.reopening?.catch(() => undefined);
            throw error;
        });
    }

    public getRefForFile(file: File): TDocumentRef {
        const known = this.fileRefs.get(file);
        if (known && this.entries.has(known)) {
            return known;
        }
        const ref = createBrowserDocumentRef(file.name);
        this.attach(
            this.baseEntry(
                ref,
                { fileName: file.name, mimeType: file.type || undefined, retention: 'transient' },
                { file, fileSize: file.size },
            ),
        );
        this.fileRefs.set(file, ref);
        return ref;
    }

    public async registerFile(file: File, options: IRegisterFileOptions = {}) {
        return (await this.registerFileWithOwnership(file, options)).ref;
    }

    public async registerFileWithOwnership(file: File, options: IRegisterFileOptions = {}) {
        const known = this.fileRefs.get(file);
        const knownEntry = known ? this.entries.get(known) : undefined;
        const meta = entryMeta(options);
        const needsMore =
            (options.saveHandle && !knownEntry?.saveHandle) ||
            (meta.retention === 'durable' && !knownEntry?.doc && !knownEntry?.saveHandle);
        if (known && knownEntry && !needsMore) {
            return { ref: known, created: false };
        }
        const ref = options.ref ?? known ?? createBrowserDocumentRef(file.name);
        if (options.saveHandle) {
            await this.attachHandleSource(ref, options.saveHandle, file, meta);
        } else if (meta.retention === 'transient') {
            this.attach(
                this.baseEntry(ref, { ...meta, fileName: file.name, mimeType: file.type || undefined }, { file, fileSize: file.size }),
            );
        } else {
            await this.createEntry(
                ref,
                { source: file, imported: true },
                { ...meta, fileName: file.name, mimeType: file.type || 'application/octet-stream' },
            );
        }
        this.fileRefs.set(file, ref);
        return { ref, created: true };
    }

    public async createStoredDocument(
        fileName: string,
        data: Uint8Array | ArrayBuffer | Blob | ReadableStream<Uint8Array>,
        options: ICreateStoredDocumentOptions,
    ): Promise<TDocumentRef> {
        const ref = options.ref ?? createBrowserDocumentRef(fileName);
        const meta = entryMeta(options, { mimeType: options.mimeType, fileName });
        if (options.storageMode === 'handle' && options.saveHandle) {
            await this.attachHandleSource(ref, options.saveHandle, null, meta);
            return ref;
        }
        const source = data instanceof ReadableStream ? streamWriter(data) : bytesBlob(data);
        const entry = await this.createEntry(
            ref,
            {
                source,
                imported: meta.kind !== 'working' && !options.unsaved,
                ...(meta.kind !== 'working' && options.destination ? { destination: options.destination } : {}),
            },
            meta,
            {
                memoryFallback: options.memoryFallback ?? true,
                exclusive: options.unsaved === true && options.ref !== undefined,
            },
        );
        entry.saveHandle = options.saveHandle ?? null;
        return ref;
    }

    public async withPendingOpen<T>(
        refs: readonly string[],
        task: () => Promise<T>,
        keep?: (result: T | undefined, error?: unknown) => boolean,
    ) {
        const pin = refs.flatMap((ref) => [ref, this.entries.get(ref)?.sourceRef]);
        this.opening.add(pin);
        let retain = false;
        try {
            const result = await task();
            retain = keep?.(result) ?? false;
            return result;
        } catch (error) {
            retain = keep?.(undefined, error) ?? false;
            throw error;
        } finally {
            this.opening.delete(pin);
            for (const ref of new Set(pin)) {
                const entry = ref ? this.entries.get(ref) : undefined;
                if (entry?.cleanupDeferred) {
                    if (retain) {
                        entry.cleanupDeferred = false;
                    } else {
                        await this.cleanupDetachedDocument(ref!).catch(() => undefined);
                    }
                }
            }
        }
    }

    public async cloneAsWorkingCopy(
        sourceRef: string,
        fileName?: string,
        ref?: TDocumentRef,
        data?: Uint8Array | Blob,
        options?: { unsaved?: boolean },
    ) {
        return this.withPendingOpen([sourceRef], async () => {
            const source = await this.requireEntry(sourceRef);
            const name = fileName ?? source.fileName;
            const workingRef = ref ?? createBrowserDocumentRef(name);
            const meta = {
                kind: 'working',
                retention: 'transient',
                fileName: name,
                mimeType: source.mimeType,
                saveKind: 'pdf',
                sourceRef: source.kind === 'working' && source.sourceRef ? source.sourceRef : source.ref,
            } as const;
            let entry: IBrowserDocumentEntry;
            if (source.saveHandle) {
                const key = browserDocumentRefId(source.ref);
                await storeFileHandle(key, source.saveHandle);
                const file = await readPickedFile(key, source.saveHandle);
                const metadataWitness = fileFact(file);
                entry = await this.createEntry(workingRef, { destination: handleDestination(key), baseline: metadataWitness }, meta);
                entry.file = file;
                this.attachDeferredBaseline(entry, file, metadataWitness, source.saveHandle);
            } else if (source.doc && source.store) {
                const id = browserDocumentRefId(workingRef);
                const release = await this.lock(id, 0);
                const store = source.store;
                try {
                    const forked = this.docEntry(
                        workingRef,
                        await forkDocument(
                            store,
                            source.doc.id,
                            id,
                            managedPdfSource(source.ref) ?? undefined,
                            options?.unsaved ? { unsaved: true } : undefined,
                        ),
                        store,
                        release,
                        meta,
                    );
                    forked.memoryOnly = source.memoryOnly;
                    entry = await this.hold(forked);
                } catch (error) {
                    if (!isErrorName(error, 'QuotaExceededError')) {
                        release();
                        throw error;
                    }
                    await store.port.remove(`documents/${id}`).catch(() => undefined);
                    release();
                    if (getExternalDocuments()?.requireDurableStorage) {
                        throw error;
                    }
                    // Ordinary browser sessions can still opt into a memory copy.
                    entry = await this.createEntry(
                        workingRef,
                        { source: await this.readableBlob(source.ref), imported: !options?.unsaved },
                        meta,
                    );
                }
                entry.file = source.doc.state().current ? null : source.file;
            } else {
                entry = await this.createEntry(workingRef, { source: await this.fileOf(source), imported: !options?.unsaved }, meta);
            }
            if (data) {
                await this.mutate(entry, this.tokenOf(entry), { kind: 'rewrite', source: bytesBlob(data), drafts: 'clear' }, 'write');
            }
            return workingRef;
        });
    }

    /** The working copy opened from an unsaved result is stored, so the result itself is no longer the one to recover. */
    public async handOver(ref: string) {
        await (
            await this.requireEntry(ref)
        ).doc
            ?.handOver()
            .catch((error: unknown) => BrowserLogger.warn('documents', 'An opened result stays recoverable a second time', { ref, error }));
    }

    public async ensureEntry(ref: string): Promise<IBrowserDocumentEntry | null> {
        await this.reopening;
        const known = this.entries.get(ref);
        if (known) {
            await this.syncDurableStore(known);
            return known;
        }
        const hydration = this.hydrating.get(ref) ?? this.hydrate(ref).finally(() => this.hydrating.delete(ref));
        this.hydrating.set(ref, hydration);
        return hydration;
    }

    public async requireEntry(ref: string, refresh = false): Promise<IBrowserDocumentEntry> {
        const entry = await this.ensureEntry(ref);
        if (!entry) {
            throw new DocumentOpenRefusalError('not-found', `Browser document not found: ${ref}`, {
                fileName: getBrowserDocumentFileName(ref),
            });
        }
        if (refresh) {
            await this.refreshPickedFile(entry);
        }
        return entry;
    }

    public async exists(ref: string) {
        return (await this.ensureEntry(ref).catch(() => null)) !== null;
    }

    public async read(ref: string, { maxBytes = BROWSER_MAX_FULL_READ_BYTES } = {}): Promise<Uint8Array> {
        const entry = await this.requireEntry(ref);
        const size = await this.sizeOf(entry);
        if (size > maxBytes) {
            throw new BrowserDocumentReadError(
                BROWSER_DOCUMENT_FULL_READ_TOO_LARGE,
                `Browser document is too large to load fully into memory (${entry.fileName}: ` +
                    `${Math.floor(size / (1024 * 1024))}MB > ${Math.round(maxBytes / (1024 * 1024))}MB limit)`,
                { maxBytes },
            );
        }
        const bytes = new Uint8Array(size);
        for (let offset = 0; offset < size; offset += BROWSER_DOCUMENT_CHUNK_SIZE) {
            bytes.set(await this.readEntryRange(entry, offset, Math.min(BROWSER_DOCUMENT_CHUNK_SIZE, size - offset)), offset);
        }
        return bytes;
    }

    public async readRange(ref: string, offset: number, length: number) {
        return this.readEntryRange(await this.requireEntry(ref), Math.max(0, offset), Math.max(0, length));
    }

    public async stat(ref: string) {
        const { size, modifiedAt } = await this.getContentSnapshot(ref);
        return { size, modifiedAt };
    }

    public async getContentSnapshot(ref: string): Promise<{ size: number; modifiedAt: number; contentSignature: string }> {
        const entry = await this.requireEntry(ref, true);
        return { size: await this.sizeOf(entry), modifiedAt: entry.updatedAt, contentSignature: this.tokenOf(entry) };
    }

    public async getDocumentRevision(ref: string): Promise<IDocumentRevisionInfo> {
        return this.revisionInfo(await this.requireEntry(ref, true));
    }

    private verifyEntryRevision(entry: IBrowserDocumentEntry, expected: TExpectedToken, options: IRevisionOptions = {}) {
        if (options.expectedInstance !== undefined && !this.isActiveEntry(entry, entry.doc, options.expectedInstance)) {
            this.throwStale(entry, expected);
        }
        if (entry.session) {
            this.unwrapRevisionCheck(
                entry,
                expected,
                entry.session.checkRevision(expected, {
                    requireToken: entry.kind === 'working',
                    strict: options.strict ?? false,
                    allowStagedBase: options.allowStagedBase ?? false,
                    expectedByteRevision: this.localByteRevision(entry, options.expectedByteRevision),
                }),
            );
            return;
        }
        if (!expected) {
            if (entry.kind === 'working') {
                throw createMissingRevisionError({ documentRef: entry.ref });
            }
            if (options.strict) {
                this.throwStale(entry, expected);
            }
        } else if (!this.isActiveEntry(entry, entry.doc) || expected !== this.tokenOf(entry)) {
            this.throwStale(entry, expected);
        }
    }

    public async assertDocumentRevisionCurrent(ref: string, expected: TExpectedToken, options: IRevisionOptions = {}) {
        const entry = await this.requireEntry(ref, true);
        this.verifyEntryRevision(entry, expected, {
            ...options,
            allowStagedBase: options.allowStagedBase ?? entry.session?.hasPendingAppend() ?? false,
        });
    }

    public onDocumentRevisionChanged(listener: (event: IDocumentRevisionChangedEvent) => void) {
        this.revisionListeners.add(listener);
        return () => void this.revisionListeners.delete(listener);
    }

    public onDocumentRecordRemoved(listener: (ref: string) => void) {
        this.removalListeners.add(listener);
        return () => void this.removalListeners.delete(listener);
    }

    public onDocumentBaselineCheckWaitChanged(listener: (event: IDocumentBaselineCheckWaitEvent) => void) {
        this.baselineCheckWaitListeners.add(listener);
        return () => void this.baselineCheckWaitListeners.delete(listener);
    }

    /**
     * Called once the first page of a document has painted. Starts any deferred background baseline hash
     * and any deferred Recent duplicate reconciliation so neither ever slows down document opening.
     */
    public notifyFirstPageRendered(refs: readonly string[]) {
        const seen = new Set<string>();
        const queue: string[] = [...refs];
        for (const ref of queue) {
            if (!ref || seen.has(ref)) {
                continue;
            }
            seen.add(ref);
            const entry = this.entries.get(ref);
            if (entry) {
                if (entry.sourceRef && !seen.has(entry.sourceRef)) {
                    queue.push(entry.sourceRef);
                }
                if (entry.deferredBaseline && !entry.deferredBaseline.cancelled && !entry.closed) {
                    void this.runBackgroundDeferredBaseline(entry);
                }
            }
            const parsed = parseDocumentRef(ref);
            if (parsed && this.pendingRecentReconciles.delete(parsed)) {
                this.cancelRecentReconcile(parsed, false);
                const controller = new AbortController();
                this.recentReconcileControllers.set(parsed, controller);
                void this.recentFiles
                    .reconcileSameNameSizeDuplicates(
                        parsed,
                        (candidateRef) =>
                            this.resolveRecentContentIdentityByRef(candidateRef, { background: true, signal: controller.signal }),
                        { signal: controller.signal },
                    )
                    .catch((error: unknown) => {
                        if (!controller.signal.aborted && !isErrorName(error, 'AbortError')) {
                            BrowserLogger.warn('documents', 'Deferred Recent Files duplicate reconciliation failed', {
                                ref: parsed,
                                error,
                            });
                        }
                    })
                    .finally(() => {
                        if (this.recentReconcileControllers.get(parsed) === controller) {
                            this.recentReconcileControllers.delete(parsed);
                        }
                    });
            }
        }
    }

    private cancelRecentReconcile(ref: TDocumentRef, requeue = false) {
        const controller = this.recentReconcileControllers.get(ref);
        if (controller) {
            this.recentReconcileControllers.delete(ref);
            controller.abort();
            if (requeue && this.entries.has(ref)) {
                this.pendingRecentReconciles.add(ref);
            }
        }
    }

    private deferActiveRecentReconciles() {
        if (this.recentReconcileControllers.size === 0) {
            return;
        }
        for (const [ref, controller] of [...this.recentReconcileControllers.entries()]) {
            this.recentReconcileControllers.delete(ref);
            controller.abort();
            if (this.entries.has(ref)) {
                this.pendingRecentReconciles.add(ref);
            }
        }
    }

    /** Starts or promotes deferred baseline hashing without awaiting it (e.g. before opening an OS Save As picker). */
    public primeDeferredBaseline(ref: string) {
        const entry = this.entries.get(ref);
        if (entry?.deferredBaseline && !entry.deferredBaseline.cancelled && !entry.closed) {
            void this.runBackgroundDeferredBaseline(entry, false);
        }
    }

    /** Ensures any deferred baseline content witness for `ref` has settled and been committed before Save As overwrites it. */
    public async ensureBaselineReady(ref: string): Promise<string | null> {
        const entry = await this.requireEntry(ref);
        if (!entry.doc || typeof entry.doc.run !== 'function') {
            return entry.doc?.state().baseline ?? null;
        }
        const ok = await entry.doc.run(() => entry.doc!.prepareBaselineInQueue());
        if (!ok) {
            throw new BrowserDocumentSourceChangedError(entry.ref);
        }
        return entry.doc.state().baseline;
    }

    private emitBaselineCheckWait(ref: TDocumentRef, waiting: boolean) {
        const event: IDocumentBaselineCheckWaitEvent = { documentRef: ref, waiting };
        for (const listener of this.baselineCheckWaitListeners) {
            try {
                listener(event);
            } catch (error) {
                BrowserLogger.warn('documents', 'Failed to notify a baseline-check wait listener', { error });
            }
        }
    }

    private attachDeferredBaseline(entry: IBrowserDocumentEntry, file: File, metadataWitness: string, handle: FileSystemFileHandle) {
        const deferred: IDeferredBaseline = {
            file,
            metadataWitness,
            handle,
            cancelled: false,
            proof: null,
            inFlight: null,
            waitingCount: 0,
        };
        entry.deferredBaseline = deferred;
        entry.doc?.setBaselinePreparer(
            () => this.prepareDeferredBaseline(entry),
            () => this.retireDeferredBaseline(entry, deferred),
        );
    }

    private retireDeferredBaseline(entry: IBrowserDocumentEntry, deferred: IDeferredBaseline) {
        if (entry.deferredBaseline !== deferred) {
            return;
        }
        if (deferred.waitingCount > 0) {
            deferred.waitingCount = 0;
            this.emitBaselineCheckWait(entry.ref, false);
        }
        entry.deferredBaseline = undefined;
    }

    private cancelDeferredBaseline(entry: IBrowserDocumentEntry) {
        const deferred = entry.deferredBaseline;
        if (!deferred) {
            return;
        }
        deferred.cancelled = true;
        deferred.inFlight?.abort();
        deferred.inFlight = null;
        if (deferred.waitingCount > 0) {
            deferred.waitingCount = 0;
            this.emitBaselineCheckWait(entry.ref, false);
        }
        entry.deferredBaseline = undefined;
        entry.doc?.setBaselinePreparer(undefined);
    }

    private startDeferredBaseline(entry: IBrowserDocumentEntry, options: { background: boolean }): Promise<TBaselinePreparationResult> {
        const deferred = entry.deferredBaseline;
        if (!deferred || deferred.cancelled || entry.closed) {
            return Promise.reject(createVerificationAbortError());
        }
        if (deferred.inFlight) {
            if (!options.background && deferred.inFlight.background) {
                deferred.inFlight.background = false;
                deferred.inFlight.promoteDeadline(this.baselineVerificationTimeoutMs);
            }
            return deferred.inFlight.promise;
        }
        const controller = new AbortController();
        const token = Symbol('deferred-baseline-attempt');
        let urgent = !options.background;
        let activeTask: IBlobWitnessTask | null = null;
        let activeRace: IRaceControl<unknown> | null = null;
        const onTimeout = (error: Error) => {
            activeTask?.cancel();
            if (!controller.signal.aborted) {
                controller.abort(error);
            }
        };
        const attempt: IDeferredBaselineAttempt = {
            token,
            promise: Promise.resolve({ status: 'noop' }),
            task: null,
            background: options.background,
            abort() {
                const reason = createVerificationAbortError();
                if (!controller.signal.aborted) {
                    controller.abort(reason);
                }
                activeTask?.cancel();
                activeRace?.cancel(reason);
            },
            promoteDeadline(timeoutMs: number) {
                urgent = true;
                activeTask?.promote(timeoutMs);
                activeRace?.armTimeout(timeoutMs);
            },
        };
        const promise = (async (): Promise<TBaselinePreparationResult> => {
            try {
                let proof = deferred.proof;
                if (!proof) {
                    const startOptions = urgent
                        ? { background: false, timeoutMs: this.baselineVerificationTimeoutMs }
                        : { background: true };
                    const task = browserWitnessPort.start(deferred.file, startOptions);
                    activeTask = task;
                    attempt.task = task;
                    const witnessRace = raceCancellable(task.promise, controller.signal, {
                        ...(urgent ? { timeoutMs: this.baselineVerificationTimeoutMs } : {}),
                        onTimeout,
                    });
                    activeRace = witnessRace;
                    const content = await witnessRace.promise;
                    activeTask = null;
                    attempt.task = null;
                    activeRace = null;
                    if (controller.signal.aborted || deferred.cancelled || entry.closed || entry.deferredBaseline !== deferred) {
                        throw createVerificationAbortError();
                    }
                    proof = {
                        expectedMetadata: deferred.metadataWitness,
                        baseline: `${deferred.metadataWitness} ${content}`,
                    };
                    // Keep the settled content proof of the opened snapshot until the manifest commit is acknowledged,
                    // even if a subsequent handle check or atomic manifest commit transiently fails.
                    deferred.proof = proof;
                }
                const fileRace = raceCancellable(deferred.handle.getFile(), controller.signal, {
                    ...(urgent ? { timeoutMs: this.baselineVerificationTimeoutMs } : {}),
                    onTimeout,
                });
                activeRace = fileRace;
                const currentFile = await fileRace.promise;
                activeRace = null;
                if (controller.signal.aborted || deferred.cancelled || entry.closed || entry.deferredBaseline !== deferred) {
                    throw createVerificationAbortError();
                }
                if (fileFact(currentFile) !== deferred.metadataWitness) {
                    return { status: 'conflict' };
                }
                return {
                    status: 'ready',
                    expectedMetadata: proof.expectedMetadata,
                    baseline: proof.baseline,
                };
            } finally {
                activeTask = null;
                attempt.task = null;
                activeRace = null;
                if (deferred.inFlight?.token === token) {
                    deferred.inFlight = null;
                }
            }
        })();
        attempt.promise = promise;
        deferred.inFlight = attempt;
        return promise;
    }

    private async runBackgroundDeferredBaseline(entry: IBrowserDocumentEntry, background = true) {
        const deferred = entry.deferredBaseline;
        if (!deferred || deferred.cancelled || entry.closed) {
            return;
        }
        let result: TBaselinePreparationResult;
        try {
            result = await this.startDeferredBaseline(entry, { background });
        } catch {
            // Transient background read/access errors or aborts are retried lazily when a writer needs the proof.
            return;
        }
        if (result.status !== 'ready' || deferred.cancelled || entry.closed || entry.deferredBaseline !== deferred) {
            return;
        }
        await entry.doc?.enrichBaseline(result.expectedMetadata, result.baseline).catch(() => undefined);
    }

    private async prepareDeferredBaseline(entry: IBrowserDocumentEntry): Promise<TBaselinePreparationResult> {
        const deferred = entry.deferredBaseline;
        if (!deferred) {
            return { status: 'noop' };
        }
        if (entry.doc && contentOf(entry.doc.state().baseline) !== undefined) {
            this.retireDeferredBaseline(entry, deferred);
            return { status: 'noop' };
        }
        if (deferred.cancelled || entry.closed) {
            throw createVerificationAbortError();
        }
        const emitWait = deferred.proof === null || deferred.inFlight !== null;
        if (emitWait) {
            deferred.waitingCount += 1;
            if (deferred.waitingCount === 1) {
                this.emitBaselineCheckWait(entry.ref, true);
            }
        }
        try {
            // Do not retire `entry.deferredBaseline` here: `DocumentDirectory` acknowledges and retires it
            // only after the atomic manifest commit is proven to hold the enriched `content-v2:` baseline.
            return await this.startDeferredBaseline(entry, { background: false });
        } finally {
            if (emitWait && deferred.waitingCount > 0) {
                deferred.waitingCount -= 1;
                if (deferred.waitingCount === 0) {
                    this.emitBaselineCheckWait(entry.ref, false);
                }
            }
        }
    }

    public async write(ref: string, data: Uint8Array | ArrayBuffer | Blob, options: IWriteOptions = {}) {
        const entry = await this.requireEntry(ref);
        await this.mutate(
            entry,
            options.expectedDocumentRevisionToken,
            {
                kind: 'rewrite',
                source: bytesBlob(data),
                drafts: 'clear',
                ...(options.opened
                    ? entry.doc?.state().destination
                        ? { openOnly: true }
                        : entry.doc?.state().dirty && !entry.doc?.state().baseline
                          ? {}
                          : { imported: true }
                    : {}),
            },
            options.opened ? 'open' : 'write',
            options,
        );
        return true;
    }

    public async rewrite(
        ref: string,
        token: TExpectedToken,
        write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>,
        { imported = false, combineScratch = false } = {},
    ) {
        const entry = await this.requireEntry(ref);
        const session = this.requireSession(entry);
        if (!imported) {
            await this.nameEdited(entry);
        }
        const pre = this.unwrapRevisionCheck(entry, token, session.checkRevision(token, { requireToken: entry.kind === 'working' }));
        const previous = requireDocumentRevisionToken(pre.currentToken);
        const capturedByteRevision = session.byteRevision();
        const capturedEpoch = this.byteRevisionOf(entry);
        const capturedInstance = entry.instance;
        const source = await this.readableBlob(ref);
        if (!session.isActive() || session.token() !== previous || session.byteRevision() !== capturedByteRevision) {
            this.throwStale(entry, token);
        }
        const port = entry.store!.port;
        if (!isOpfsStorePort(port)) {
            const bytes = await write(source, null);
            if (!bytes) {
                throw new Error('The rewrite returned no bytes');
            }
            return this.mutate(entry, token, { kind: 'rewrite', source: bytesBlob(bytes), drafts: 'clear', imported }, 'write', {
                expectedByteRevision: capturedEpoch,
                expectedInstance: capturedInstance,
            });
        }
        const outcome = await this.withReopen(
            session.rewritePrepared(
                token,
                previous,
                capturedByteRevision,
                async (output) => {
                    if (combineScratch) {
                        await writeWithCombineScratch(port, output, (scratch) => write(source, scratch));
                    } else {
                        await write(source, output);
                    }
                },
                { imported },
            ),
        );
        return this.settleOutcome(entry, token, outcome, 'write');
    }

    /** The document's present bytes as a range-readable Blob until it next changes. */
    public async readableBlob(ref: string): Promise<Blob> {
        notifyBrowserStorePageRead();
        const entry = await this.requireEntry(ref);
        const current = entry.doc?.state().current;
        if (!entry.doc || !current) {
            return this.fileOf(entry);
        }
        const blob = await storeFileBlob(entry.store!.port, entry.doc.path(current.file));
        if (blob.size < current.length) {
            throw new DOMException(`Stored revision ${current.file} holds ${blob.size} of ${current.length} bytes`, 'NotReadableError');
        }
        return blob.slice(0, current.length);
    }

    /** Pairs `readableBlob` with its revision token, refusing as stale if the bytes changed meanwhile. */
    public async readableRevision(ref: string, expected?: { token: TExpectedToken }) {
        const entry = await this.requireEntry(ref, true);
        const instance = entry.instance;
        if (expected) {
            this.verifyEntryRevision(entry, expected.token);
        }
        const token = this.tokenOf(entry);
        const epoch = this.byteRevisionOf(entry);
        const blob = await this.readableBlob(ref);
        if (!this.isActiveEntry(entry, entry.doc, instance) || this.tokenOf(entry) !== token || this.byteRevisionOf(entry) !== epoch) {
            this.throwStale(entry, token);
        }
        return { blob, token, byteRevision: epoch, instance };
    }

    public async writeStream(ref: string) {
        const entry = await this.requireEntry(ref);
        while (entry.endStream) {
            await entry.endStream(canceledWrite());
        }
        const stream = pushRevisionStream((source) =>
            this.mutate(entry, this.tokenOf(entry), { kind: 'rewrite', source, drafts: 'clear', imported: true }, 'write'),
        );
        entry.endStream = stream.abort;
        const ended = () => void (entry.endStream === stream.abort && delete entry.endStream);
        void stream.written.then(ended, ended);
        return stream;
    }

    public async replaceWithHandleBackedDocument(
        ref: string,
        options: { fileSize: number; saveHandle?: FileSystemFileHandle | null; saveName?: string },
    ) {
        const entry = await this.requireEntry(ref);
        const handle = options.saveHandle ?? entry.saveHandle;
        if (!handle) {
            throw new Error(`No file to back browser document ${ref}`);
        }
        const previous = this.tokenOf(entry);
        const file = await readPickedFile(browserDocumentRefId(entry.ref), handle);
        await this.closeEntry(entry, true);
        const saveName = options.saveName ?? entry.saveName;
        const next = await this.attachHandleSource(
            entry.ref,
            handle,
            file,
            entryMeta(entry, { fileName: saveName, saveName, mimeType: entry.mimeType }),
        );
        this.emitRevision(next, previous, 'replace-working-copy');
    }

    public async replaceContent(ref: string, fromRef: string, destination?: string) {
        const source = await this.readableBlob(fromRef);
        const entry = await this.requireEntry(ref);
        await this.mutate(
            entry,
            this.tokenOf(entry),
            {
                kind: 'rewrite',
                source,
                drafts: 'clear',
                imported: true,
                ...(destination ? { destination } : {}),
            },
            'write',
        );
    }

    public async setRetention(ref: string, retention: TRetention) {
        (await this.requireEntry(ref)).retention = retention;
    }

    public async getSourceRef(ref: string) {
        const entry = await this.requireEntry(ref);
        return entry.sourceRef ?? entry.ref;
    }

    public async getSaveTarget(ref: string) {
        const { saveName, saveKind, saveHandle } = await this.requireEntry(ref);
        return { saveName, saveKind, saveHandle };
    }

    public async save(ref: string, token: TExpectedToken, options: { commit?: string; saveAs?: string } = {}): Promise<TSaveResult> {
        this.deferActiveRecentReconciles();
        const entry = await this.requireEntry(ref);
        if (options.saveAs !== undefined) {
            await readPickedFileItself(entry.doc?.state());
        }
        const session = this.requireSession(entry);
        const checked = this.unwrapRevisionCheck(
            entry,
            token,
            await this.withReopen(
                session.save(token, {
                    requireToken: entry.kind === 'working',
                    ...(options.commit !== undefined ? { commitLease: options.commit } : {}),
                    ...(options.saveAs !== undefined ? { saveAs: options.saveAs } : {}),
                    onRevisionChange: (previous) => {
                        if (entry.session === session) {
                            const size = session.doc.state().current?.length ?? entry.fileSize;
                            this.commitEntry(entry, size, requireDocumentRevisionToken(previous), 'save-sync');
                        }
                    },
                }),
            ),
        );
        if (checked.result.status === 'stale-revision') {
            this.throwStale(entry, token);
        }
        return checked.result;
    }

    public async restoreRevision(ref: string, revision: TDocumentRevisionToken, token: TExpectedToken) {
        const entry = await this.requireEntry(ref);
        const outcome = this.unwrapRevisionCheck(
            entry,
            token,
            await this.withReopen(this.requireSession(entry).restore(token, revision, { requireToken: entry.kind === 'working' })),
        );
        if (outcome.status === 'conflict') {
            if (outcome.sourceBackingUnavailable) {
                throw Object.assign(
                    new Error('The document as it was opened could not be retained when it was saved, so it cannot be restored'),
                    { code: 'SOURCE_BACKING_UNAVAILABLE' },
                );
            }
            throw new BrowserDocumentSourceChangedError(entry.ref);
        }
        this.commitEntry(entry, await this.sizeOf(entry), requireDocumentRevisionToken(outcome.previousToken), 'write');
        return this.revisionInfo(entry);
    }

    public async retainRevisions(ref: string, revisions: readonly TDocumentRevisionToken[]) {
        const entry = await this.requireEntry(ref);
        entry.retainedRevisions = [...revisions];
        await this.withReopen(this.requireSession(entry).retain(revisions));
    }

    public async stageAppend(
        ref: string,
        token: TExpectedToken,
        append: (file: IStoreFile, base: number) => Promise<number | null>,
        { allowForeignBase = false }: { allowForeignBase?: boolean } = {},
    ) {
        this.deferActiveRecentReconciles();
        const entry = await this.requireEntry(ref);
        if (allowForeignBase) {
            await readPickedFileItself(entry.doc?.state());
        }
        const outcome = this.unwrapRevisionCheck(
            entry,
            token,
            await this.withReopen(
                this.requireSession(entry).stageAppend(token, append, { allowForeignBase, requireToken: entry.kind === 'working' }),
            ),
        );
        if (outcome.status === 'conflict') {
            throw new BrowserDocumentSourceChangedError(entry.ref);
        }
        return outcome.status === 'staged' ? outcome.lease : null;
    }

    public async commitAppend(ref: string, token: TExpectedToken, lease: string, options: { ocrApplied?: boolean } = {}) {
        const entry = await this.requireEntry(ref);
        return this.settleOutcome(
            entry,
            token,
            await this.withReopen(
                this.requireSession(entry).commitAppend(token, lease, { requireToken: entry.kind === 'working', ...options }),
            ),
            'write',
        );
    }

    public async discardAppend(ref: string, lease: string) {
        await this.entries.get(ref)?.session?.discardAppend(lease);
    }

    public async appendedContent(ref: string, lease: string): Promise<Blob> {
        const entry = await this.requireEntry(ref);
        return this.requireSession(entry).withPendingAppend(lease, async (path, length) =>
            (await storeFileBlob(entry.store!.port, path)).slice(0, length),
        );
    }

    public unload(ref: string) {
        const entry = this.entries.get(ref);
        if (entry?.doc && !entry.memoryOnly) {
            void this.closeEntry(entry);
        }
    }

    public async deleteManagedPdf(ref: TDocumentRef) {
        if (!managedPdfSource(ref)) {
            throw new Error('Not a managed PDF');
        }
        if (
            this.openEntries().some((other) => !other.closed && (other.sourceRef === ref || other.doc?.state().destination === ref)) ||
            [...this.opening].some((refs) => refs.includes(ref))
        ) {
            throw new DOMException('Close the document before deleting it', 'InvalidStateError');
        }
        await this.closeEntry(await this.requireEntry(ref), true);
        await this.removeRecentFile(ref).catch((error: unknown) =>
            BrowserLogger.warn('documents', 'Could not clear the deleted library entry from Recent Files', { error }),
        );
    }

    public async remove(ref: string) {
        // Recent eviction, tab close and abandoned opens never delete a library item.
        if (managedPdfSource(ref)) {
            await this.release(ref);
            return;
        }
        await this.closeEntry(this.entries.get(ref), true);
        for (const listener of this.removalListeners) {
            listener(ref);
        }
        await this.removeRecentFile(ref);
    }

    public async cleanupDetachedDocument(ref: string) {
        const entry = this.entries.get(ref);
        if (!entry) {
            return false;
        }
        const pendingOpen = [...this.opening].some((refs) => refs.includes(ref));
        if (
            entry.retention === 'durable' &&
            entry.kind !== 'working' &&
            (!entry.memoryOnly ||
                pendingOpen ||
                this.openEntries().some((other) => other !== entry && !other.closed && other.sourceRef === ref))
        ) {
            entry.cleanupDeferred = entry.memoryOnly && pendingOpen;
            this.unload(ref);
            return false;
        }
        await this.remove(ref);
        return true;
    }

    public async release(ref: string) {
        await this.closeEntry(this.entries.get(ref));
    }

    public nameSource(ref: string, sourceRef: TDocumentRef) {
        const entry = this.entries.get(ref);
        if (!entry) {
            this.namedSources.set(ref, sourceRef);
        } else if (sourceRef !== ref) {
            entry.sourceRef ??= sourceRef;
        }
    }

    public async documentOf(ref: string) {
        return (await this.ensureEntry(ref).catch(() => null))?.doc ?? null;
    }

    public openEntries() {
        return [...this.entries.values()];
    }

    private async resolveRecentContentIdentityForEntry(
        entry: IBrowserDocumentEntry,
        options?: { background?: boolean; signal?: AbortSignal },
    ): Promise<string | null> {
        if (options?.signal?.aborted) {
            return null;
        }
        const id = browserDocumentRefId(entry.ref);
        if (await hasBrowserDjvuComponentGroupKey(id).catch(() => false)) {
            return computeDjvuComponentGroupContentIdentity(id, options);
        }
        const state = entry.doc?.state();
        const stored = normalizeProvenContentIdentity(state?.baseline ?? state?.current?.witness ?? null);
        if (stored) {
            return stored;
        }
        if (entry.file) {
            return normalizeProvenContentIdentity(await blobContentWitness(entry.file, options).catch(() => null));
        }
        const current = state?.current;
        if (entry.doc && current && entry.store) {
            if (options?.background || options?.signal) {
                const blob = await storeFileBlob(entry.store.port, entry.doc.path(current.file)).catch(() => null);
                if (blob && !options.signal?.aborted) {
                    return normalizeProvenContentIdentity(
                        await blobContentWitness(blob.slice(0, current.length), options).catch(() => null),
                    );
                }
                return null;
            }
            const file = await entry.store.port.open(`documents/${entry.doc.id}/${current.file}`).catch(() => null);
            try {
                if (file) {
                    return normalizeProvenContentIdentity(await file.witness(current.length).catch(() => null));
                }
            } finally {
                await file?.close().catch(() => undefined);
            }
        }
        return null;
    }

    private async resolveRecentContentIdentityByRef(
        ref: TDocumentRef,
        options?: { background?: boolean; signal?: AbortSignal },
    ): Promise<string | null> {
        if (options?.signal?.aborted) {
            return null;
        }
        const id = browserDocumentRefId(ref);
        if (await hasBrowserDjvuComponentGroupKey(id).catch(() => false)) {
            return computeDjvuComponentGroupContentIdentity(id, options);
        }
        const openEntry = this.entries.get(ref);
        if (openEntry) {
            return this.resolveRecentContentIdentityForEntry(openEntry, options);
        }
        const durable = (await this.stores()).durable;
        if (options?.signal?.aborted || !durable || !(await this.hasStoredDoc(durable, id))) {
            return null;
        }
        const raw = await durable.port.read(`documents/${id}/manifest.json`).catch(() => null);
        if (!raw || options?.signal?.aborted) {
            return null;
        }
        try {
            const parsed = v.safeParse(MANIFEST_WITNESS_SCHEMA, safeJsonParse(new TextDecoder().decode(raw)));
            if (!parsed.success) {
                return null;
            }
            return normalizeProvenContentIdentity(parsed.output.baseline ?? parsed.output.current?.witness ?? null);
        } catch {
            return null;
        }
    }

    public async touchRecentFile(ref: string) {
        const entry = await this.requireEntry(ref);
        if (entry.retention === 'transient' || entry.memoryOnly) {
            this.pendingRecentReconciles.delete(entry.ref);
            await this.recentFiles.remove(ref);
            return;
        }
        const fileName = entry.saveName || entry.fileName;
        const deduplicateByNameAndSize = !entry.saveHandle && !managedPdfSource(entry.ref);
        const state = entry.doc?.state();
        const isDjvu = /\.djvu?$/iu.test(fileName);
        const knownIdentity =
            deduplicateByNameAndSize && !isDjvu ? normalizeProvenContentIdentity(state?.baseline ?? state?.current?.witness ?? null) : null;
        const { needsReconcile } = await this.recentFiles.touch(entry.ref, fileName, await this.sizeOf(entry).catch(() => entry.fileSize), {
            deduplicateByNameAndSize,
            contentIdentity: knownIdentity,
        });
        if (needsReconcile) {
            this.pendingRecentReconciles.add(entry.ref);
        } else {
            this.pendingRecentReconciles.delete(entry.ref);
        }
    }

    private async hasStoredDoc(store: IDocumentStore | null, id: string) {
        return store !== null && (await store.port.list('documents')).includes(id);
    }

    public async isStored(ref: string) {
        const id = browserDocumentRefId(ref);
        return this.entries.has(ref) || Boolean(await fileHandleStore.get(id)) || this.hasStoredDoc((await this.stores()).durable, id);
    }

    /**
     * Whether an open of `ref` would find nothing to read, judged as `hydrate` reads it: a picked file is its own source,
     * so its source is gone when the browser reports that file missing; otherwise it is gone with no copy stored here.
     * `ask` lets a Recent open request the read access its open would request.
     */
    public async isGone(ref: string, options: { ask?: boolean } = {}) {
        const id = browserDocumentRefId(ref);
        const live = this.entries.get(ref);
        if (live?.doc) {
            return false;
        }
        const handle = live?.saveHandle ?? (await fileHandleStore.get(id))?.handle;
        if (handle) {
            return isPickedFileGone(id, handle, options);
        }
        return !live && !(await this.hasStoredDoc((await this.stores()).durable, id));
    }

    public getRecentFiles() {
        return this.recentFiles.list();
    }

    public async removeRecentFile(ref: string) {
        return this.recentFiles.remove(ref);
    }

    public async clearRecentFiles() {
        await this.recentFiles.clear();
    }

    public async rememberRecentReadingView(workingCopy: string, view: IRecentReadingView) {
        const source = await this.admittedSource(workingCopy);
        if (source) {
            await this.recentFiles.rememberReadingView(source.sourceRef, source.witness, view);
        }
    }

    public async readRecentReadingView(workingCopy: string) {
        const source = await this.admittedSource(workingCopy);
        return source ? this.recentFiles.readReadingView(source.sourceRef, source.witness) : null;
    }

    private async admittedSource(ref: string) {
        const entry = await this.ensureEntry(ref).catch(() => null);
        if (!entry) {
            return null;
        }
        const sourceRef = entry.kind === 'working' ? entry.sourceRef : entry.ref;
        if (entry.doc) {
            const { baseline } = entry.doc.state();
            return sourceRef && baseline ? { sourceRef, witness: baseline } : null;
        }
        await this.refreshPickedFile(entry).catch(() => undefined);
        return { sourceRef: entry.ref, witness: fileFact(await this.fileOf(entry)) };
    }

    private attach(entry: IBrowserDocumentEntry) {
        markSearchablePdf(entry.ref, entry.doc?.state().current?.ocrApplied === true);
        this.entries.set(entry.ref, entry);
        return entry;
    }

    private persistentStorageRequested = false;

    private requestSilentPersistentStorage() {
        if (this.persistentStorageRequested || typeof navigator === 'undefined') {
            return;
        }
        const storage = navigator.storage;
        if (typeof storage?.persist !== 'function') {
            return;
        }
        const ua = navigator.userAgent ?? '';
        // Firefox/Gecko shows a permission dialog on storage.persist(); only ask where it is silent.
        if (/Firefox\//iu.test(ua) || (/Gecko\/\d/iu.test(ua) && !/like Gecko/iu.test(ua))) {
            this.persistentStorageRequested = true;
            return;
        }
        this.persistentStorageRequested = true;
        void Promise.resolve(typeof storage.persisted === 'function' ? storage.persisted() : false)
            .catch(() => false)
            .then((alreadyPersisted) => (alreadyPersisted ? true : storage.persist()))
            .catch(() => false);
    }

    public async nameEdited(entry: IBrowserDocumentEntry): Promise<boolean> {
        if (!entry.doc || entry.memoryOnly) {
            return false;
        }
        this.requestSilentPersistentStorage();
        return (await this.onDirectoryEdited(entry.doc.id)) !== false;
    }

    private async hold(entry: IBrowserDocumentEntry) {
        this.attach(entry);
        try {
            if (entry.doc?.state().dirty) {
                await this.nameEdited(entry);
            }
            await this.syncDurableStore(entry);
            return entry;
        } catch (error) {
            if (this.entries.get(entry.ref) === entry) {
                this.entries.delete(entry.ref);
            }
            await entry.doc?.close().catch(() => undefined);
            throw error;
        }
    }

    private baseEntry(ref: TDocumentRef, meta: TEntryMeta, extra?: Partial<IBrowserDocumentEntry>): IBrowserDocumentEntry {
        const fileName = meta.fileName ?? getBrowserDocumentFileName(ref);
        return {
            ref,
            fileName,
            mimeType: meta.mimeType ?? (/\.pdf$/iu.test(fileName) ? 'application/pdf' : 'application/octet-stream'),
            kind: meta.kind ?? 'source',
            retention: meta.retention ?? 'durable',
            saveKind: meta.saveKind ?? (/\.docx$/iu.test(fileName) ? 'docx' : /\.pdf$/iu.test(fileName) ? 'pdf' : 'generic'),
            saveName: fileName,
            saveHandle: null,
            ...(meta.sourceRef ? { sourceRef: meta.sourceRef } : {}),
            memoryOnly: false,
            fileSize: 0,
            updatedAt: Date.now(),
            doc: null,
            session: null,
            store: null,
            file: null,
            release: null,
            instance: Symbol('browser-document-entry'),
            ...extra,
        };
    }

    private createSession(entry: IBrowserDocumentEntry, doc: DocumentDirectory) {
        const instance = entry.instance;
        return new OpenDocument(doc, {
            codec: BROWSER_REVISION_CODEC,
            isActive: () => this.isActiveEntry(entry, doc, instance),
            beforeEdit: () => this.nameEdited(entry),
        });
    }

    private docEntry(ref: TDocumentRef, doc: DocumentDirectory, store: IDocumentStore, release: () => void, meta: TEntryMeta) {
        const entry = this.baseEntry(ref, meta, { doc, store, release, fileSize: doc.state().current?.length ?? 0 });
        entry.session = this.createSession(entry, doc);
        return entry;
    }

    private async attachHandleSource(ref: TDocumentRef, handle: FileSystemFileHandle, file: File | null, meta: TEntryMeta) {
        const current = file ?? (await readPickedFile(browserDocumentRefId(ref), handle).catch(() => null));
        const entry = this.attach(
            this.baseEntry(
                ref,
                { fileName: handle.name, ...meta },
                { saveHandle: handle, saveName: meta.saveName ?? handle.name, file: current, fileSize: current?.size ?? 0 },
            ),
        );
        await (entry.retention === 'durable' ? storeFileHandle : rememberFileHandle)(browserDocumentRefId(ref), handle);
        return entry;
    }

    private async lock(id: string, waitMs: number) {
        const release = await holdBrowserLock(browserDocumentLockName(id), waitMs);
        if (!release) {
            throw new Error('The document is open in another window');
        }
        return release;
    }

    private async createEntry(
        ref: TDocumentRef,
        init: TDocumentInitSource,
        meta: TEntryMeta,
        { memoryFallback = true, exclusive = false }: { memoryFallback?: boolean; exclusive?: boolean } = {},
    ) {
        const { durable, memory } = await this.stores();
        const mayUseMemory = memoryFallback && !getExternalDocuments()?.requireDurableStorage;
        if (!durable && !mayUseMemory) {
            throw new DOMException('Durable browser storage is unavailable', 'QuotaExceededError');
        }
        const id = browserDocumentRefId(ref);
        const release = await this.lock(id, 0);
        const fileName = meta.fileName ?? getBrowserDocumentFileName(ref);
        const documentInit = { ...init, id, name: fileName } as TDocumentInit;
        let store = durable ?? memory;
        let doc: DocumentDirectory | null = null;
        let existedInStore = true;
        const cleanNew = () => (!existedInStore ? store.port.remove(`documents/${id}`).catch(() => undefined) : undefined);
        try {
            // Recheck under the lock. Another process may have committed this job since hydration.
            existedInStore = await this.hasStoredDoc(store, id);
            if (exclusive && existedInStore) {
                throw new Error('A recovered document already exists');
            }
            try {
                doc = await createDocument(store, documentInit);
            } catch (error) {
                if (!durable || !mayUseMemory || !isErrorName(error, 'QuotaExceededError')) {
                    throw error;
                }
                await cleanNew();
                store = memory;
                existedInStore = await this.hasStoredDoc(store, id).catch(() => false);
                doc = await createDocument(store, documentInit);
            }
            const entry = this.docEntry(ref, doc, store, release, { ...meta, fileName });
            if (store.port === memory.port) {
                entry.memoryOnly = true;
                emitBrowserDocumentPersistenceWarning({ fileName, error: new Error('The browser refused to store this document') });
            }
            return await this.hold(entry);
        } catch (error) {
            await doc?.close().catch(() => undefined);
            await cleanNew();
            release();
            throw error;
        }
    }

    private async hydrate(ref: string): Promise<IBrowserDocumentEntry | null> {
        const parsed = parseDocumentRef(ref);
        let id: string;
        try {
            if (!parsed) {
                return null;
            }
            id = browserDocumentRefId(parsed);
        } catch {
            return null;
        }
        const stored = await fileHandleStore.get(id).catch(() => undefined);
        if (stored) {
            const file = await readPickedFile(id, stored.handle, { prompt: true });
            return this.attachHandleSource(parsed, stored.handle, file, { saveKind: /\.pdf$/iu.test(stored.name) ? 'pdf' : 'generic' });
        }
        const { durable } = await this.stores();
        if (!durable || !(await this.hasStoredDoc(durable, id))) {
            return null;
        }
        const release = await this.lock(id, DOCUMENT_LOCK_WAIT_MS);
        let doc: DocumentDirectory | null = null;
        try {
            doc = await openDocument(durable, id);
            const key = doc.state().current ? null : handleKeyOf(doc.state().destination ?? null);
            const handle = key === null ? null : await resolveFileHandle(key);
            const file = handle ? await readPickedFile(key!, handle, { prompt: true }) : null;
            const sourceRef = this.namedSources.get(parsed);
            const meta: TEntryMeta = sourceRef
                ? { kind: 'working', retention: 'transient', ...(sourceRef === parsed ? {} : { sourceRef }) }
                : {};
            return await this.hold(Object.assign(this.docEntry(parsed, doc, durable, release, meta), { file }));
        } catch (error) {
            await doc?.close().catch(() => undefined);
            release();
            throw error;
        }
    }

    private async closeEntry(entry: IBrowserDocumentEntry | undefined, removeBytes = false) {
        if (!entry) {
            return;
        }
        if (this.entries.get(entry.ref) === entry) {
            this.entries.delete(entry.ref);
        }
        entry.closed = true;
        this.pendingRecentReconciles.delete(entry.ref);
        this.cancelRecentReconcile(entry.ref, false);
        this.cancelDeferredBaseline(entry);
        markSearchablePdf(entry.ref, false);
        try {
            await entry.endStream?.(canceledWrite());
            await entry.doc?.close();
            if (removeBytes) {
                if (entry.doc && entry.store) {
                    await entry.store.port.remove(`documents/${entry.doc.id}`);
                } else if (entry.saveHandle && entry.kind !== 'working') {
                    await fileHandleStore.delete(browserDocumentRefId(entry.ref)).catch(() => undefined);
                }
            }
        } finally {
            entry.release?.();
            entry.release = null;
        }
    }

    private requireSession(entry: IBrowserDocumentEntry) {
        if (!entry.session) {
            throw new Error(`Browser document has no stored bytes: ${entry.ref}`);
        }
        return entry.session;
    }

    private async fileOf(entry: IBrowserDocumentEntry) {
        if (entry.file) {
            return entry.file;
        }
        const key = handleKeyOf(entry.doc?.state().destination ?? null);
        const handle = (!entry.doc && entry.saveHandle) || (key === null ? null : await resolveFileHandle(key));
        if (!handle) {
            throw new Error(`Browser document has no readable bytes: ${entry.ref}`);
        }
        return (entry.file = await readPickedFile(key ?? browserDocumentRefId(entry.ref), handle));
    }

    private async refreshPickedFile(entry: IBrowserDocumentEntry) {
        if (!entry.doc && entry.saveHandle) {
            const previous = this.tokenOf(entry);
            entry.file = await readPickedFile(browserDocumentRefId(entry.ref), entry.saveHandle);
            entry.fileSize = entry.file.size;
            if (this.tokenOf(entry) !== previous) {
                entry.updatedAt = Date.now();
                this.emitRevision(entry, previous, 'browser-handle-refresh');
            }
        }
    }

    private async sizeOf(entry: IBrowserDocumentEntry) {
        return entry.doc?.state().current?.length ?? (await this.fileOf(entry)).size;
    }

    private async readEntryRange(entry: IBrowserDocumentEntry, offset: number, length: number) {
        notifyBrowserStorePageRead();
        if (entry.doc?.state().current) {
            return entry.doc.read(offset, length);
        }
        return new Uint8Array(await (await this.fileOf(entry)).slice(offset, offset + length).arrayBuffer());
    }

    public tokenOf(entry: IBrowserDocumentEntry) {
        return requireDocumentRevisionToken(
            entry.session
                ? entry.session.token()
                : `drt1:browser:${browserDocumentRefId(entry.ref)}:f${entry.file?.lastModified ?? 0}-${entry.file?.size ?? 0}`,
        );
    }

    private revisionInfo(entry: IBrowserDocumentEntry): IDocumentRevisionInfo {
        return {
            version: 1,
            documentRef: entry.ref,
            authority: 'browser-document-store',
            token: this.tokenOf(entry),
            contentRevision: entry.session?.contentRevision() ?? 1,
            mintedAt: createEpochMs(entry.updatedAt),
        };
    }

    private throwStale(entry: IBrowserDocumentEntry, expected: TExpectedToken): never {
        throw createStaleRevisionError({
            documentRef: entry.ref,
            expectedRevision: requireDocumentRevisionToken(expected ?? 'none'),
            actualRevision: this.tokenOf(entry),
        });
    }

    private isActiveEntry(entry: IBrowserDocumentEntry, doc?: DocumentDirectory | null, expectedInstance?: symbol) {
        return (
            !entry.closed &&
            this.entries.get(entry.ref) === entry &&
            (doc === undefined || entry.doc === doc) &&
            (expectedInstance === undefined || entry.instance === expectedInstance)
        );
    }

    private unwrapRevisionCheck<T extends { status: string }>(
        entry: IBrowserDocumentEntry,
        expected: TExpectedToken,
        result: T,
    ): Exclude<T, { status: 'missing-revision' | 'stale-revision' }> {
        if (result.status === 'missing-revision') {
            throw createMissingRevisionError({ documentRef: entry.ref });
        }
        if (result.status === 'stale-revision') {
            this.throwStale(entry, expected);
        }
        return result as Exclude<T, { status: 'missing-revision' | 'stale-revision' }>;
    }

    private async mutate(
        entry: IBrowserDocumentEntry,
        token: TExpectedToken,
        mutation: TMutation,
        reason: TDocumentRevisionChangeReason,
        options: Pick<IWriteOptions, 'strictRevisionToken' | 'expectedByteRevision' | 'expectedInstance'> = {},
    ) {
        if (reason !== 'open') {
            this.deferActiveRecentReconciles();
        }
        const session = this.requireSession(entry);
        if (options.expectedInstance !== undefined && !this.isActiveEntry(entry, entry.doc, options.expectedInstance)) {
            this.throwStale(entry, token);
        }
        const outcome = await this.withReopen(
            session.mutate(token, mutation, {
                requireToken: entry.kind === 'working',
                strict: options.strictRevisionToken ?? false,
                openOnly: reason === 'open',
                expectedByteRevision: this.localByteRevision(entry, options.expectedByteRevision),
            }),
        );
        return this.settleOutcome(entry, token, outcome, reason);
    }

    private commitEntry(entry: IBrowserDocumentEntry, size: number, prev?: TDocumentRevisionToken, reason?: TDocumentRevisionChangeReason) {
        markSearchablePdf(entry.ref, entry.doc?.state().current?.ocrApplied === true);
        entry.file = null;
        entry.fileSize = size;
        entry.updatedAt = Date.now();
        if (reason) {
            this.emitRevision(entry, prev, reason);
        }
    }

    private settleOutcome(
        entry: IBrowserDocumentEntry,
        token: TExpectedToken,
        outcome: TOpenMutationResult,
        reason: TDocumentRevisionChangeReason,
    ) {
        const checked = this.unwrapRevisionCheck(entry, token, outcome);
        if (checked.status === 'conflict') {
            throw new BrowserDocumentSourceChangedError(entry.ref);
        }
        const prev = requireDocumentRevisionToken(checked.previousToken);
        this.commitEntry(entry, checked.revision.length, prev, reason);
        return this.revisionInfo(entry);
    }

    private emitRevision(
        entry: IBrowserDocumentEntry,
        previousToken: TDocumentRevisionToken | undefined,
        reason: TDocumentRevisionChangeReason,
    ) {
        const event = { ...this.revisionInfo(entry), ...(previousToken ? { previousToken } : {}), reason };
        for (const listener of this.revisionListeners) {
            try {
                listener(event);
            } catch (error) {
                BrowserLogger.warn('documents', 'Failed to notify a document revision listener', { error });
            }
        }
    }
}

export const browserDocumentStore = new BrowserDocumentStore();
