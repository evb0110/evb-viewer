import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentDirectOpenRequest, TOpenFileResult } from '@contracts/electronApiDocuments';
import { SerializableError } from '@contracts/serializableError';
import {
    isIndirectDjvuHeader,
    parseDjvuPageHead,
    readBrowserDjvuSourceLayout,
    type IBrowserDjvuSourceLayout,
    type IDjvuComponentFiles,
} from '@app/platform/browser-api/browserDjvuSource';
import {
    createBrowserDjvuWorker,
    type IDjvuComponentDirectory,
    type IDjvuComponentRequest,
    type IDjvuWorker,
} from '@app/platform/browser-api/browserDjvuWorkerClient';
import { getExtension } from '@app/platform/browser-api/browserFileName';
import type { IPickedBrowserFile } from '@app/platform/browser-api/browserFilePickerAdapter';
import { isSupportedOpenExtension } from '@pdf-core/documentOpenFileTypes';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { createBrowserDocumentRef, tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { emitBrowserDocumentPersistenceWarning } from '@app/platform/browser/browserDocumentPersistenceWarnings';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import {
    acquireBrowserDjvuGroupReadLock,
    computeDjvuIndexDigest,
    dedupeDjvuComponentFiles,
    getBrowserDjvuComponentGroup,
    hasLocalActiveDjvuGroupReader,
    onBrowserDjvuLastReaderReleased,
    putBrowserDjvuComponentGroup,
    rollbackNewBrowserDjvuComponentGroup,
    type IBrowserDjvuGroupReadLease,
    type IStoredDjvuComponentGroup,
} from '@app/platform/browser/browserDjvuComponentStore';
import { forgetBrowserDjvuComponentGroupForRef, releaseRestoredBrowserDjvuSourcePin } from '@app/platform/browser/browserRecentSourceRoots';

interface IComponentGroupSnapshot {
    indexDigest: string | null;
    files: readonly File[];
    reader: ReturnType<typeof createComponentFiles>;
    versionToken: string;
    pinnedInMemory: boolean;
}

interface IReplacementRollback {
    id: string;
    previousSnapshot: IComponentGroupSnapshot | null;
    installedSnapshot: IComponentGroupSnapshot | null;
    previousIdbGroup: IStoredDjvuComponentGroup | null;
    replacedIdb: boolean;
}

interface IPendingOpeningLease {
    lease: IBrowserDjvuGroupReadLease | null;
    created: boolean;
    persistedInIdb: boolean;
    replacementRollback: IReplacementRollback | null;
}

export interface IBrowserDjvuComponentReaderLease {
    componentFiles: ReturnType<typeof createComponentFiles>;
    versionToken: string;
    release: () => void;
}

type TOpenDocumentPaths = (
    paths: string[],
    progressOptions?: undefined,
    request?: IDocumentDirectOpenRequest,
) => Promise<TOpenFileResult | null>;

/**
 * The sibling files of indirect DjVu documents opened in this session.
 *
 * An indirect index names its pages and shared dictionaries as separate
 * files. Desktop reads them from the index's folder; a browser page can read
 * only the files the person selected, so the index is opened together with
 * them and each name resolves to the selected file of that name.
 */
const componentGroupsByRef = new Map<string, IComponentGroupSnapshot>();
const componentGroupsById = new Map<string, IComponentGroupSnapshot>();
const openingLeases = new Map<string, IPendingOpeningLease>();

let nextSnapshotVersion = 0;

const DJVU_FILE_NAME_PATTERN = /\.djvu?$/iu;
const DJVU_HEADER_BYTES = 25;
const DJVU_DIRM_PAGE_FLAG = 1;
const DJVU_DIRM_TYPE_MASK = 0x3f;

function createSnapshotVersion(indexDigest: string | null) {
    nextSnapshotVersion += 1;
    return `${indexDigest ?? 'memory'}:${nextSnapshotVersion}`;
}

export function hasDjvuComponentPathSeparator(name: string) {
    return /[\\/]/u.test(name);
}

// On last local reader release, drop non-pinned in-memory File references so closed tabs retain no blobs in RAM.
onBrowserDjvuLastReaderReleased((id) => {
    const group = componentGroupsById.get(id);
    if (!group || group.pinnedInMemory) {
        return;
    }
    componentGroupsById.delete(id);
    for (const [ref, candidate] of componentGroupsByRef) {
        if (candidate === group) {
            componentGroupsByRef.delete(ref);
        }
    }
});

// An index whose record leaves the store cannot reopen; release any opening lease and drop its staged group.
browserDocumentStore.onDocumentRecordRemoved((ref) => {
    const pending = openingLeases.get(ref);
    if (pending) {
        openingLeases.delete(ref);
        pending.lease?.release();
    }
    const existing = componentGroupsByRef.get(ref);
    componentGroupsByRef.delete(ref);
    const id = tryBrowserDocumentRefId(ref);
    if (id !== null) {
        if (existing && componentGroupsById.get(id) === existing && !hasLocalActiveDjvuGroupReader(id)) {
            componentGroupsById.delete(id);
        }
        void forgetBrowserDjvuComponentGroupForRef(ref);
    }
});

function baseName(name: string) {
    return name.split(/[\\/]/u).at(-1) ?? name;
}

function buildComponentLookup(files: readonly File[]) {
    const deduped = dedupeDjvuComponentFiles(files);
    const filesByName = new Map<string, File>();
    const filesByBaseName = new Map<string, File>();
    for (const file of deduped) {
        filesByName.set(file.name, file);
        const base = baseName(file.name);
        if (!filesByBaseName.has(base)) {
            filesByBaseName.set(base, file);
        }
    }
    return { deduped, filesByName, filesByBaseName };
}

function createComponentFiles(files: readonly File[]) {
    const { filesByName, filesByBaseName } = buildComponentLookup(files);
    function getFile(name: string) {
        if (hasDjvuComponentPathSeparator(name)) {
            throw new SerializableError({
                code: 'invalid-djvu',
                message: `The DjVu index references a subdirectory component path (${name}) that cannot be decoded in the browser.`,
            });
        }
        const file = filesByName.get(name) ?? filesByBaseName.get(name);
        if (!file) {
            throw new SerializableError({
                code: 'djvu-components-required',
                message: `The DjVu page file ${name} was not selected with its index.`,
            });
        }
        return file;
    }
    return {
        getFile,
        async readComponent(name: string, length?: number) {
            const file = getFile(name);
            const part = length === undefined ? file : file.slice(0, length);
            return new Uint8Array(await part.arrayBuffer());
        },
    };
}

function createComponentsRequiredError(message = 'This DjVu index keeps its pages in separate files; open it together with them.') {
    return new SerializableError({
        code: 'djvu-components-required',
        message,
    });
}

function installSnapshot(indexRef: TDocumentRef, files: readonly File[], indexDigest: string | null, pinnedInMemory: boolean) {
    const deduped = dedupeDjvuComponentFiles(files);
    const snapshot: IComponentGroupSnapshot = {
        indexDigest,
        files: deduped,
        reader: createComponentFiles(deduped),
        versionToken: createSnapshotVersion(indexDigest),
        pinnedInMemory,
    };
    componentGroupsByRef.set(indexRef, snapshot);
    const id = tryBrowserDocumentRefId(indexRef);
    if (id !== null) {
        componentGroupsById.set(id, snapshot);
    }
    return snapshot;
}

async function restoreReplacementRollback(
    indexRef: TDocumentRef,
    rollback: IReplacementRollback,
    lease?: IBrowserDjvuGroupReadLease | null,
) {
    if (rollback.installedSnapshot && componentGroupsByRef.get(indexRef) !== rollback.installedSnapshot) {
        lease?.release();
        return;
    }
    if (rollback.previousSnapshot) {
        componentGroupsByRef.set(indexRef, rollback.previousSnapshot);
        componentGroupsById.set(rollback.id, rollback.previousSnapshot);
    } else {
        componentGroupsByRef.delete(indexRef);
        if (!hasLocalActiveDjvuGroupReader(rollback.id)) {
            componentGroupsById.delete(rollback.id);
        }
    }
    if (rollback.replacedIdb) {
        if (rollback.previousIdbGroup) {
            await putBrowserDjvuComponentGroup(rollback.id, rollback.previousIdbGroup).catch(() => undefined);
            lease?.release();
            return;
        }
        lease?.release();
        await lease?.waitForRelease();
        if (!hasLocalActiveDjvuGroupReader(rollback.id)) {
            await rollbackNewBrowserDjvuComponentGroup(rollback.id);
        }
        return;
    }
    lease?.release();
}

export function getBrowserDjvuComponentFiles(indexRef: TDocumentRef) {
    return componentGroupsByRef.get(indexRef)?.reader ?? null;
}

export function setBrowserDjvuComponentFiles(indexRef: TDocumentRef, files: readonly File[]) {
    installSnapshot(indexRef, files, null, true);
}

/**
 * Acquires a shared opening lease for a browser DjVu ref before `openDocumentDirect` republishes it
 * to Recent, preventing a concurrent Clear History / eviction from deleting its component group.
 */
export async function acquireBrowserDjvuDirectOpenLease(indexRef: TDocumentRef) {
    const id = tryBrowserDocumentRefId(indexRef);
    const lease = id !== null ? await acquireBrowserDjvuGroupReadLock(id) : null;
    const previous = openingLeases.get(indexRef);
    const pending: IPendingOpeningLease = {
        lease,
        created: previous?.created ?? false,
        persistedInIdb: previous?.persistedInIdb ?? false,
        replacementRollback: previous?.replacementRollback ?? null,
    };
    openingLeases.set(indexRef, pending);
    previous?.lease?.release();
    return () => {
        if (openingLeases.get(indexRef) === pending) {
            openingLeases.delete(indexRef);
        }
        lease?.release();
    };
}

/** Releases the opening lease once a viewing worker has retained the group or the view closed. */
export function completeBrowserDjvuOpeningLease(indexRef: TDocumentRef) {
    const pending = openingLeases.get(indexRef);
    if (!pending) {
        return;
    }
    openingLeases.delete(indexRef);
    pending.lease?.release();
}

/**
 * Releases the opening lease after a post-open viewing admission failure: rolls back a newly created
 * unusable Recent entry or restores a reused ref's previously committed group without disturbing active readers.
 */
export async function failBrowserDjvuOpeningLease(indexRef: TDocumentRef) {
    const pending = openingLeases.get(indexRef);
    if (!pending) {
        return;
    }
    openingLeases.delete(indexRef);
    if (pending.replacementRollback) {
        await restoreReplacementRollback(indexRef, pending.replacementRollback, pending.lease);
    } else {
        pending.lease?.release();
    }
    if (!pending.created) {
        return;
    }
    await browserDocumentStore.removeRecentFile(indexRef).catch(() => undefined);
    const id = tryBrowserDocumentRefId(indexRef);
    if (id === null || !hasLocalActiveDjvuGroupReader(id)) {
        await browserDocumentStore.remove(indexRef).catch(() => undefined);
        if (pending.persistedInIdb && id !== null) {
            await pending.lease?.waitForRelease();
            await rollbackNewBrowserDjvuComponentGroup(id);
        }
    }
}

async function readIndirectComponentDirectory(layout: IBrowserDjvuSourceLayout) {
    let componentIndexes: Map<string, number> | null = null;
    const readComponent = (name: string) => {
        const index = componentIndexes?.get(name);
        return index === undefined
            ? Promise.reject(new Error(`DjVu component ${name} is not in the document directory`))
            : layout.readComponent({ index, name });
    };
    const worker = createBrowserDjvuWorker(readComponent);
    try {
        await worker.open(layout.documentBytes.slice().buffer, true);
        const directory = await worker.getComponentDirectory();
        if (!directory || directory.names.length === 0) {
            throw new SerializableError({
                code: 'invalid-djvu',
                message: 'The DjVu document has no component directory',
            });
        }
        componentIndexes = new Map(directory.names.map((name, index) => [name, index] as const).toReversed());
        return directory;
    } finally {
        worker.terminate();
    }
}

async function resolveSelectedIndirectComponents(indexRef: TDocumentRef, pickedComponents: readonly File[]) {
    const { deduped, filesByName, filesByBaseName } = buildComponentLookup(pickedComponents);
    const { size } = await browserDocumentStore.stat(indexRef);
    const layout = await readBrowserDjvuSourceLayout({
        fileSize: size,
        readRange: async (offset, length) => {
            const bytes = await browserDocumentStore.readRange(indexRef, offset, length);
            if (bytes.byteLength !== length) {
                throw new Error(`Browser DjVu source returned ${bytes.byteLength} bytes for requested ${length} byte range`);
            }
            return bytes;
        },
        componentFiles: createComponentFiles(deduped),
    });
    if (!layout.isIndirect) {
        return null;
    }
    const directory = await readIndirectComponentDirectory(layout);
    const matchedFiles = new Set<File>();
    const pageRequests: IDjvuComponentRequest[] = [];
    for (const [index, componentName] of directory.names.entries()) {
        if (hasDjvuComponentPathSeparator(componentName)) {
            throw new SerializableError({
                code: 'invalid-djvu',
                message: `The DjVu index references a subdirectory component path (${componentName}) that cannot be decoded in the browser.`,
            });
        }
        const matched = filesByName.get(componentName) ?? filesByBaseName.get(componentName);
        if (!matched) {
            throw createComponentsRequiredError(`The DjVu page file ${componentName} was not selected with its index.`);
        }
        matchedFiles.add(matched);
        if (((directory.flags[index] ?? 0) & DJVU_DIRM_TYPE_MASK) === DJVU_DIRM_PAGE_FLAG) {
            pageRequests.push({ index, name: componentName });
        }
    }
    if (pageRequests.length === 0) {
        throw new SerializableError({
            code: 'invalid-djvu',
            message: 'DjVu document has no pages',
        });
    }
    // Validate every page component head before committing IndexedDB or Recent so malformed pages never overwrite a working group.
    const heads = await layout.readComponentHeads(pageRequests);
    for (const [pageIndex, head] of heads.entries()) {
        parseDjvuPageHead(head, pageIndex + 1);
    }
    const referencedFiles = deduped.filter((file) => matchedFiles.has(file));
    const indexDigest = await computeDjvuIndexDigest(layout.documentBytes);
    return {
        indexDigest,
        files: referencedFiles,
    };
}

/**
 * Shared indirect DjVu picker flow: pre-acquires a group opening lease before handle publication,
 * registers the index, validates DIRM-referenced siblings and page headers, confirms durable index
 * handle storage when handle-backed, persists siblings to IndexedDB (falling back to transient
 * in-memory siblings with a persistence warning if storage refuses), and hands the lease to the
 * viewing open path with ownership-aware rollback on failure or cancellation.
 */
export async function openPickedIndirectDjvu(
    pickedIndex: IPickedBrowserFile,
    pickedComponents: readonly File[],
    openPaths: TOpenDocumentPaths,
): Promise<TOpenFileResult | null> {
    const freshRef = createBrowserDocumentRef(pickedIndex.file.name);
    const freshId = tryBrowserDocumentRefId(freshRef);
    const preLease = freshId !== null ? await acquireBrowserDjvuGroupReadLock(freshId) : null;
    let registered: Awaited<ReturnType<typeof browserDocumentStore.registerFileWithOwnership>>;
    try {
        registered = await browserDocumentStore.registerFileWithOwnership(pickedIndex.file, {
            ref: freshRef,
            kind: 'source',
            saveKind: 'pdf',
            saveHandle: pickedIndex.handle ?? null,
        });
    } catch (error) {
        preLease?.release({ skipCleanup: true });
        throw error;
    }

    const id = tryBrowserDocumentRefId(registered.ref);
    let openingLease: IBrowserDjvuGroupReadLease | null = null;
    if (registered.ref === freshRef) {
        openingLease = preLease;
    } else {
        preLease?.release({ skipCleanup: true });
    }
    let wroteIdbForNewRef = false;
    let pendingEntry: IPendingOpeningLease | null = null;
    let replacementRollback: IReplacementRollback | null = null;

    try {
        openingLease ??= id !== null ? await acquireBrowserDjvuGroupReadLock(id) : null;
        const resolved = await resolveSelectedIndirectComponents(registered.ref, pickedComponents);
        if (resolved) {
            const entry = await browserDocumentStore.ensureEntry(registered.ref);
            const indexIsDurable = entry !== null && !entry.memoryOnly && entry.retention !== 'transient';
            if (indexIsDurable && id !== null) {
                const handlePersistenceFailure = async (storageError: unknown) => {
                    emitBrowserDocumentPersistenceWarning({
                        fileName: pickedIndex.file.name,
                        error: storageError,
                    });
                    if (!registered.created) {
                        throw storageError;
                    }
                    await browserDocumentStore.setRetention(registered.ref, 'transient');
                    installSnapshot(registered.ref, resolved.files, resolved.indexDigest, false);
                };
                let handleVerified = true;
                let handleFailure: unknown = null;
                if (entry.saveHandle) {
                    try {
                        handleVerified = Boolean(await fileHandleStore.get(id));
                    } catch (error) {
                        handleVerified = false;
                        handleFailure = error;
                    }
                }
                if (!handleVerified) {
                    await handlePersistenceFailure(handleFailure ?? new Error('The browser refused to persist the DjVu index file handle'));
                } else {
                    try {
                        if (!registered.created) {
                            replacementRollback = {
                                id,
                                previousSnapshot: componentGroupsByRef.get(registered.ref) ?? null,
                                installedSnapshot: null,
                                previousIdbGroup: await getBrowserDjvuComponentGroup(id),
                                replacedIdb: false,
                            };
                        }
                        await putBrowserDjvuComponentGroup(id, {
                            indexDigest: resolved.indexDigest,
                            files: resolved.files,
                        });
                        const installed = installSnapshot(registered.ref, resolved.files, resolved.indexDigest, false);
                        if (registered.created) {
                            wroteIdbForNewRef = true;
                        } else if (replacementRollback) {
                            replacementRollback.replacedIdb = true;
                            replacementRollback.installedSnapshot = installed;
                        }
                    } catch (storageError) {
                        await handlePersistenceFailure(storageError);
                    }
                }
            } else {
                installSnapshot(registered.ref, resolved.files, resolved.indexDigest, false);
            }
        }
        const previousPending = openingLeases.get(registered.ref);
        pendingEntry = {
            lease: openingLease,
            created: registered.created,
            persistedInIdb: wroteIdbForNewRef,
            replacementRollback,
        };
        openingLeases.set(registered.ref, pendingEntry);
        previousPending?.lease?.release();

        const result = await openPaths([registered.ref]);
        if (result === null) {
            if (openingLeases.get(registered.ref) === pendingEntry) {
                openingLeases.delete(registered.ref);
            }
            if (replacementRollback) {
                await restoreReplacementRollback(registered.ref, replacementRollback, openingLease);
            } else {
                openingLease?.release();
            }
            if (registered.created) {
                await browserDocumentStore.remove(registered.ref).catch(() => undefined);
                if (wroteIdbForNewRef && id !== null) {
                    await openingLease?.waitForRelease();
                    await rollbackNewBrowserDjvuComponentGroup(id);
                }
            }
            return null;
        }
        return result;
    } catch (error) {
        if (pendingEntry && openingLeases.get(registered.ref) === pendingEntry) {
            openingLeases.delete(registered.ref);
        }
        if (replacementRollback) {
            await restoreReplacementRollback(registered.ref, replacementRollback, openingLease);
        } else {
            openingLease?.release();
        }
        if (registered.created) {
            componentGroupsByRef.delete(registered.ref);
            if (id !== null && !hasLocalActiveDjvuGroupReader(id)) {
                componentGroupsById.delete(id);
            }
            await browserDocumentStore.remove(registered.ref).catch(() => undefined);
            if (wroteIdbForNewRef && id !== null) {
                await openingLease?.waitForRelease();
                await rollbackNewBrowserDjvuComponentGroup(id);
            }
        }
        throw error;
    }
}

/**
 * Acquires an immutable component reader snapshot and a shared cross-window reader lock for an
 * indirect DjVu index. Hydrates lazily from IndexedDB on cache miss and verifies the index SHA-256
 * digest so an externally replaced handle-backed index never binds to stale siblings.
 */
export async function acquireBrowserDjvuComponentReader(
    indexRef: TDocumentRef,
    indexBytes: Uint8Array,
    signal?: AbortSignal,
): Promise<IBrowserDjvuComponentReaderLease> {
    if (signal?.aborted) {
        throw new Error('DjVu conversion canceled');
    }
    const id = tryBrowserDocumentRefId(indexRef);
    const lockLease = id !== null ? await acquireBrowserDjvuGroupReadLock(id) : null;
    let released = false;
    const release = () => {
        if (released) {
            return;
        }
        released = true;
        lockLease?.release();
    };
    try {
        if (signal?.aborted) {
            throw new Error('DjVu conversion canceled');
        }
        const indexDigest = await computeDjvuIndexDigest(indexBytes);
        if (signal?.aborted) {
            throw new Error('DjVu conversion canceled');
        }
        const cached = componentGroupsByRef.get(indexRef) ?? (id !== null ? componentGroupsById.get(id) : undefined);
        if (cached && (cached.indexDigest === null || cached.indexDigest === indexDigest)) {
            if (id !== null) {
                releaseRestoredBrowserDjvuSourcePin(id);
            }
            return {
                componentFiles: cached.reader,
                versionToken: cached.versionToken,
                release,
            };
        }
        if (id !== null) {
            const stored = await getBrowserDjvuComponentGroup(id);
            if (signal?.aborted) {
                throw new Error('DjVu conversion canceled');
            }
            if (stored && stored.indexDigest === indexDigest) {
                const hydrated = installSnapshot(indexRef, stored.files, stored.indexDigest, false);
                releaseRestoredBrowserDjvuSourcePin(id);
                return {
                    componentFiles: hydrated.reader,
                    versionToken: hydrated.versionToken,
                    release,
                };
            }
        }
        throw createComponentsRequiredError();
    } catch (error) {
        release();
        throw error;
    }
}

export async function readValidatedDjvuComponentDirectory(
    worker: IDjvuWorker,
    rejectSubdirectoryPaths: boolean,
): Promise<IDjvuComponentDirectory> {
    const directory = await worker.getComponentDirectory();
    if (!directory) {
        throw new SerializableError({
            code: 'invalid-djvu',
            message: 'The DjVu document has no component directory',
        });
    }
    if (rejectSubdirectoryPaths && directory.names.some(hasDjvuComponentPathSeparator)) {
        throw new SerializableError({
            code: 'invalid-djvu',
            message: 'This indirect DjVu index references subdirectory component paths that cannot be decoded in the browser.',
        });
    }
    return directory;
}

export function createBrowserDjvuComponentSession(djvuPath: TDocumentRef) {
    let lease: IBrowserDjvuComponentReaderLease | null = null;
    const componentFiles: IDjvuComponentFiles = {
        readComponent(name, length) {
            return lease ? lease.componentFiles.readComponent(name, length) : Promise.reject(createComponentsRequiredError());
        },
    };
    return {
        componentFiles,
        async hydrate(indexBytes: Uint8Array, signal?: AbortSignal) {
            lease = await acquireBrowserDjvuComponentReader(djvuPath, indexBytes, signal);
        },
        engineInputs(directory: IDjvuComponentDirectory) {
            const { getFile } = lease!.componentFiles;
            return directory.names.map((id) => ({ id, file: getFile(id) }));
        },
        attachToWorker(worker: IDjvuWorker) {
            const activeLease = lease;
            if (!activeLease) {
                return;
            }
            const originalTerminate = worker.terminate.bind(worker);
            worker.terminate = () => {
                try {
                    originalTerminate();
                } finally {
                    activeLease.release();
                }
            };
        },
        versionKey(baseKey: string) {
            return lease && baseKey ? `${baseKey}\u0000${lease.versionToken}` : baseKey;
        },
        release() {
            lease?.release();
        },
    };
}

export function createDjvuComponentReader(layout: IBrowserDjvuSourceLayout) {
    let componentIndexes: Map<string, number> | null = null;
    return {
        readComponent(name: string) {
            const index = componentIndexes?.get(name);
            return index === undefined
                ? Promise.reject(new Error(`DjVu component ${name} is not in the document directory`))
                : layout.readComponent({ index, name });
        },
        setDirectory(directory: IDjvuComponentDirectory | null) {
            componentIndexes = directory ? new Map(directory.names.map((name, index) => [name, index] as const).toReversed()) : null;
        },
    };
}

async function isIndirectDjvuIndexFile(file: File) {
    return (
        DJVU_FILE_NAME_PATTERN.test(file.name) &&
        file.size >= DJVU_HEADER_BYTES &&
        isIndirectDjvuHeader(new Uint8Array(await file.slice(0, DJVU_HEADER_BYTES).arrayBuffer()))
    );
}

/** A selected PDF or image is a document of its own, never a DjVu component. */
function isOtherOpenDocument(file: File) {
    const extension = getExtension(file.name);
    return isSupportedOpenExtension(extension) && !DJVU_FILE_NAME_PATTERN.test(file.name);
}

/**
 * Recognizes a selection of one indirect DjVu index and the files beside it:
 * the index is the document, every other selected file is a component it may
 * name. A selection that also holds a PDF or image is a batch of documents.
 */
export async function findIndirectDjvuSelection<T extends { file: File }>(picked: readonly T[]) {
    if (picked.length < 2 || picked.some((entry) => isOtherOpenDocument(entry.file))) {
        return null;
    }
    const indexes: T[] = [];
    for (const entry of picked) {
        if (await isIndirectDjvuIndexFile(entry.file)) {
            indexes.push(entry);
        }
    }
    const index = indexes.length === 1 ? indexes[0] : undefined;
    return index
        ? {
              index,
              components: picked.filter((entry) => entry !== index).map((entry) => entry.file),
          }
        : null;
}
