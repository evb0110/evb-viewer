import { contentOf, createContentHasher, sameWitness } from '@document-store/contentWitness';
import type { IPublicationPort, IPublishSource } from '@document-store/documentDirectory';
import { isRecord } from '@contracts/runtimeGuards';
import { fileHandleStore } from '@app/platform/browser/browserFileHandleStore';
import { keepPickedFileCopy, keepsPickedFileCopies, readPickedFileCopy } from '@app/platform/browser/browserPickedFileCopies';
import { blobContentWitness, openStoreFileBlob } from '@app/platform/browser/browserStorePort';
import { runBrowserLock } from '@app/platform/browser/runBrowserLock';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';

const HANDLE_PREFIX = 'handle:';
const DOWNLOAD_PREFIX = 'download:';
const FILE_HANDLE_LOCK_PREFIX = 'evb-file-handle:';
const PUBLISH_CHUNK_BYTES = 4 * 1024 * 1024;
const OVERLAP_PROBE_MIN_BYTES = 4 * 1024 * 1024;
const OVERLAP_PROBE_SLICE_BYTES = 512 * 1024;
// Require at least ~128 MB/s on the initial slice before overlapping concurrent read/hash + write streams,
// so slow disks (~80 MB/s HDDs) stay strictly sequential.
const OVERLAP_QUICK_STORAGE_BYTES_PER_MS = 128 * 1024;
const PUBLISH_LOCK = 'evb-viewer:browser-publish';

async function isStorageQuickForOverlap(blob: Blob): Promise<boolean> {
    if (blob.size < OVERLAP_PROBE_MIN_BYTES) {
        return true;
    }
    const probeBytes = Math.min(OVERLAP_PROBE_SLICE_BYTES, blob.size);
    const t0 = typeof performance !== 'undefined' ? performance.now() : Date.now();
    try {
        const buf = await blob.slice(0, probeBytes).arrayBuffer();
        const elapsedMs = (typeof performance !== 'undefined' ? performance.now() : Date.now()) - t0;
        if (buf.byteLength !== probeBytes) {
            return false;
        }
        return elapsedMs <= 0 || buf.byteLength / elapsedMs >= OVERLAP_QUICK_STORAGE_BYTES_PER_MS;
    } catch {
        return false;
    }
}

/** Per-source lock coordinating stored file handle publication and startup cleanup. */
export const browserFileHandleLockName = (key: string) => `${FILE_HANDLE_LOCK_PREFIX}${key}`;

/** A destination that is a file the person picked: Save writes it through its handle. */
export const handleDestination = (key: string) => `${HANDLE_PREFIX}${key}`;
/** A destination with no readable file: Save downloads the bytes again under this name. */
export const downloadDestination = (fileName: string) => `${DOWNLOAD_PREFIX}${fileName}`;

/**
 * Runs a write to a picked file under the origin's one publication lock. Save checks a file, writes it and hashes
 * what it wrote under this lock, so a Save As to the same file from another document or window waits for it.
 */
export function runBrowserPublishLock<T>(operation: () => Promise<T>, signal?: AbortSignal) {
    return runBrowserLock(PUBLISH_LOCK, operation, signal);
}

export function handleKeyOf(destination: string | null) {
    return destination?.startsWith(HANDLE_PREFIX) ? destination.slice(HANDLE_PREFIX.length) : null;
}

export function destinationFileName(destination: string | null) {
    return destination?.startsWith(DOWNLOAD_PREFIX) ? destination.slice(DOWNLOAD_PREFIX.length) : null;
}

const handles = new Map<string, FileSystemFileHandle>();

export function rememberFileHandle(key: string, handle: FileSystemFileHandle) {
    handles.set(key, handle);
}

/** Keeps `handle` for `key` across reloads too, for recovery and Recent Files. */
export async function storeFileHandle(key: string, handle: FileSystemFileHandle) {
    handles.set(key, handle);
    await runBrowserLock(browserFileHandleLockName(key), () => fileHandleStore.put(key, { handle, name: handle.name })).catch(
        (error: unknown) => {
            if (isRecord(error) && (error.code === 'ENOENT' || error.name === 'NotFoundError')) {
                return;
            }
            BrowserLogger.warn('browser-publication', 'Could not persist a file handle', {
                key,
                fileName: handle.name,
                error: getErrorMessage(error),
            });
        },
    );
}

export async function resolveFileHandle(key: string) {
    const known = handles.get(key);
    if (known) {
        return known;
    }
    const stored = await fileHandleStore.get(key);
    if (stored) {
        handles.set(key, stored.handle);
    }
    return stored?.handle ?? null;
}

async function requireFileHandle(destination: string) {
    const key = handleKeyOf(destination);
    const handle = key === null ? null : await resolveFileHandle(key);
    if (!handle) {
        throw new Error(`No file is known for ${destination}`);
    }
    return { key: key!, handle };
}

type TReadPermissionHandle = FileSystemFileHandle & {
    queryPermission?: (descriptor: { mode: 'read' }) => Promise<PermissionState>;
    requestPermission?: (descriptor: { mode: 'read' }) => Promise<PermissionState>;
};

async function canRead(handle: FileSystemFileHandle) {
    const { queryPermission } = handle as TReadPermissionHandle;
    return !queryPermission || (await queryPermission.call(handle, { mode: 'read' })) === 'granted';
}

/**
 * The picked file `key` names, through `handle`. Where this browser forgets the permission to read it with the site's
 * tabs, its copy stands in until the file can be read without asking; otherwise `prompt` asks, and a refusal throws.
 * Every read of the file itself renews its copy.
 */
export async function readPickedFile(key: string, handle: FileSystemFileHandle, options: { prompt?: boolean } = {}) {
    if ((options.prompt || keepsPickedFileCopies()) && !(await canRead(handle))) {
        const copy = await readPickedFileCopy(key, handle.name);
        if (copy) {
            return copy;
        }
        const { requestPermission } = handle as TReadPermissionHandle;
        if (!options.prompt || (await requestPermission?.call(handle, { mode: 'read' })) !== 'granted') {
            throw new DOMException('Open the file again to restore read permission.', 'NotAllowedError');
        }
    }
    const file = await handle.getFile();
    keepPickedFileCopy(key, file);
    return file;
}

/**
 * Whether the picked file `key` names is gone: the browser lets this site read it and reports it missing. A file it may
 * not read is not known to be gone; `ask` requests the access an open of it would request, unless its copy stands in.
 * Any other failure to read it, such as a busy or unplugged disk, is not absence either.
 */
export async function isPickedFileGone(key: string, handle: FileSystemFileHandle, options: { ask?: boolean } = {}) {
    try {
        if (!(await canRead(handle))) {
            const { requestPermission } = handle as TReadPermissionHandle;
            if (
                !options.ask ||
                (await readPickedFileCopy(key, handle.name)) ||
                (await requestPermission?.call(handle, { mode: 'read' })) !== 'granted'
            ) {
                return false;
            }
        }
        await handle.getFile();
        return false;
    } catch (error) {
        return isRecord(error) && error.name === 'NotFoundError';
    }
}

/**
 * Asks to read the picked file a document without bytes of its own saves to, where its copy stands in for it: what is
 * built on that file, as a Save As is, then builds on it as it is now. Refused, it builds on the copy shown.
 */
export async function readPickedFileItself(document: { current: unknown; destination?: string | null | undefined } | undefined) {
    const key = document && !document.current ? handleKeyOf(document.destination ?? null) : null;
    const handle = key === null || !keepsPickedFileCopies() ? null : await resolveFileHandle(key);
    if (handle && !(await canRead(handle))) {
        await (handle as TReadPermissionHandle).requestPermission?.call(handle, { mode: 'read' }).catch(() => undefined);
    }
}

/** A picked file's metadata fact, its size and modification time, in the form desktop files use. Reading it reads no bytes. */
export const fileFact = (file: File) => `file-v1:${file.size}:${BigInt(file.lastModified) * 1_000_000n}`;

/**
 * Fast metadata-only precheck (0 bytes read): requires `expected` to carry a `content-v2:` witness
 * and verifies that `file` still matches its size and modification-time facts.
 * Legacy metadata-only baselines without `content-v2:` are refused so same-size, same-mtime edits
 * cannot be silently overwritten.
 */
export function fileMatchesExpectedMetadata(file: File, expected: string | null): boolean {
    if (!expected) {
        return false;
    }
    const expectedContent = contentOf(expected);
    if (!expectedContent) {
        return false;
    }
    const meta = fileFact(file);
    const hasOtherFacts = expected.split(' ').some((fact) => !fact.startsWith('content-v2:'));
    if (hasOtherFacts && !sameWitness(meta, expected)) {
        return false;
    }
    const expectedSize = Number(expectedContent.split(':')[1]);
    if (Number.isSafeInteger(expectedSize) && file.size !== expectedSize) {
        return false;
    }
    return true;
}

/**
 * Whether `file` still matches `expected`: checks size and modification time first without reading bytes,
 * and requires `expected` to carry a `content-v2:` witness whose full content hash matches `file`.
 * Legacy metadata-only baselines without `content-v2:` are refused so same-size, same-mtime edits cannot be
 * silently overwritten.
 */
export async function fileMatchesExpectedWitness(file: File, expected: string | null): Promise<boolean> {
    if (!fileMatchesExpectedMetadata(file, expected)) {
        return false;
    }
    const expectedContent = contentOf(expected)!;
    return (await blobContentWitness(file)) === expectedContent;
}

/** The published bytes a chunk at a time, each an ArrayBuffer of its own, reading OPFS File slices directly when available. */
export async function* sourceChunks(source: IPublishSource) {
    const file = await openStoreFileBlob(source.file);
    if (file && file.size >= source.length) {
        for (let offset = 0; offset < source.length; offset += PUBLISH_CHUNK_BYTES) {
            const end = Math.min(source.length, offset + PUBLISH_CHUNK_BYTES);
            const buffer = await file.slice(offset, end).arrayBuffer();
            if (buffer.byteLength !== end - offset) {
                throw new Error(`Published source ended at ${offset + buffer.byteLength} of ${source.length} bytes`);
            }
            yield buffer;
        }
        return;
    }
    for (let offset = 0; offset < source.length; offset += PUBLISH_CHUNK_BYTES) {
        const chunk = await source.file.readAt(offset, Math.min(PUBLISH_CHUNK_BYTES, source.length - offset));
        yield chunk.byteOffset === 0 && chunk.byteLength === chunk.buffer.byteLength && chunk.buffer instanceof ArrayBuffer
            ? chunk.buffer
            : chunk.slice().buffer;
    }
}

/**
 * The published bytes as an independent Blob snapshot whose lifetime survives tab close or later OPFS edits.
 * Chunks are sliced directly from the OPFS File (no worker `readAt` RPCs) and wrapped one bounded chunk at a time.
 */
export async function publishSourceBlob(source: IPublishSource, type: string) {
    const parts: Blob[] = [];
    for await (const chunk of sourceChunks(source)) {
        parts.push(new Blob([chunk]));
    }
    return new Blob(parts, { type });
}

/**
 * `blob` copied into an independent Blob one bounded chunk at a time, as `publishSourceBlob` copies a store file,
 * so a download still reading it survives the removal of the store file `blob` reads.
 */
export async function snapshotBlob(blob: Blob, type: string) {
    const parts: Blob[] = [];
    for (let offset = 0; offset < blob.size; offset += PUBLISH_CHUNK_BYTES) {
        const end = Math.min(blob.size, offset + PUBLISH_CHUNK_BYTES);
        const buffer = await blob.slice(offset, end).arrayBuffer();
        if (buffer.byteLength !== end - offset) {
            throw new Error(`Published source ended at ${offset + buffer.byteLength} of ${blob.size} bytes`);
        }
        parts.push(new Blob([buffer]));
    }
    return new Blob(parts, { type });
}

/** Dispatching the anchor publishes the download; nothing can take it back. */
export function downloadBlob(blob: Blob, fileName: string) {
    const href = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    anchor.href = href;
    anchor.download = fileName;
    anchor.rel = 'noopener';
    anchor.style.display = 'none';
    document.body.append(anchor);
    anchor.click();
    anchor.remove();
    window.setTimeout(() => URL.revokeObjectURL(href), 1_000);
}

/**
 * Where browser documents are saved. With a handle: check the file's size, modification time and required
 * `content-v2:` baseline at the start (0 bytes read), write the new bytes into the writable (overlapping
 * source read/hash with write only when start-of-pass storage throughput is quick), stage the manifest's
 * `pendingPublish` BEFORE the final destination check, then run ONE final check (metadata + content when
 * metadata cannot distinguish a concurrent replacement) right before `close()`. Note: browsers without
 * conditional atomic replace still have an irreducible interval between that final check and `close()`.
 * After `close`, read the file back once: the witness of that one snapshot becomes the baseline when its
 * content is what was written, and anything else is a conflict. Opening a picked file binds its metadata at
 * once and computes its `content-v2:` baseline in the store worker afterwards; `witness(destination)` returns
 * metadata by default and adds `content-v2:` when `content` is requested. Without a handle: a download, whose
 * dispatch is the receipt, so the dispatched bytes become the baseline. The caller asked for write permission
 * before taking the document's lock; nothing here prompts.
 */
export const browserPublication: IPublicationPort = {
    async witness(destination, content) {
        if (handleKeyOf(destination) === null) {
            return null;
        }
        const { key, handle } = await requireFileHandle(destination);
        // Recovery compares content with what a Save wrote, so it reads the file itself.
        const file = content ? await handle.getFile() : await readPickedFile(key, handle);
        return content ? `${fileFact(file)} ${await blobContentWitness(file)}` : fileFact(file);
    },
    async source(destination) {
        const { key, handle } = await requireFileHandle(destination);
        return readPickedFile(key, handle);
    },
    async publish(destination, source, expected, stage) {
        const fileName = destinationFileName(destination);
        if (fileName !== null) {
            const witness = contentOf(source.witness) ?? (await source.file.witness(source.length));
            await stage(witness);
            downloadBlob(await publishSourceBlob(source, 'application/pdf'), fileName);
            return { status: 'published', witness };
        }
        const { key, handle } = await requireFileHandle(destination);
        // Two documents can name one file (it was opened twice). Every publication to a file takes one lock, so
        // the check sees what another document's save wrote.
        return runBrowserPublishLock(async () => {
            const before = await handle.getFile();
            if (expected !== null && !fileMatchesExpectedMetadata(before, expected)) {
                return { status: 'conflict' } as const;
            }
            const beforeMeta = fileFact(before);
            const expectedContent = expected !== null ? contentOf(expected)! : null;
            const [writable, sourceFile] = await Promise.all([handle.createWritable(), openStoreFileBlob(source.file)]);
            let witness = contentOf(source.witness) ?? null;
            const hasDirectBlob =
                sourceFile !== null &&
                sourceFile.size >= source.length &&
                typeof FileSystemWritableFileStream !== 'undefined' &&
                writable instanceof FileSystemWritableFileStream;
            let sourceWitnessTask: Promise<string> | null = null;
            try {
                const overlapStreams = witness === null && (await isStorageQuickForOverlap(sourceFile ?? before));
                // Use direct Blob write when the revision's immutable content witness is already known (0 extra reads)
                // or when start-of-pass throughput is quick enough to overlap source hashing with writing.
                // On slow storage with an unknown witness, stream sequentially in bounded 4 MiB chunks so the source
                // is read only once with zero competing disk streams.
                if (hasDirectBlob && (witness !== null || overlapStreams)) {
                    const writeBlob = sourceFile.size === source.length ? sourceFile : sourceFile.slice(0, source.length);
                    if (witness === null) {
                        sourceWitnessTask = source.file.witness(source.length);
                        await writable.write(writeBlob);
                        witness = await sourceWitnessTask;
                    } else {
                        await writable.write(writeBlob);
                    }
                } else {
                    const sourceHasher = witness === null ? createContentHasher() : null;
                    if (overlapStreams) {
                        const chunks = sourceChunks(source)[Symbol.asyncIterator]();
                        let nextChunk = chunks.next();
                        try {
                            for (;;) {
                                const step = await nextChunk;
                                if (step.done) {
                                    break;
                                }
                                nextChunk = chunks.next();
                                const chunk = step.value;
                                if (sourceHasher) {
                                    await Promise.all([writable.write(chunk), sourceHasher.update(new Uint8Array(chunk))]);
                                } else {
                                    await writable.write(chunk);
                                }
                            }
                        } catch (error) {
                            void nextChunk.catch(() => undefined);
                            await chunks.return?.().catch(() => undefined);
                            throw error;
                        }
                    } else {
                        for await (const chunk of sourceChunks(source)) {
                            await writable.write(chunk);
                            if (sourceHasher) {
                                await sourceHasher.update(new Uint8Array(chunk));
                            }
                        }
                    }
                    if (sourceHasher) {
                        witness = await sourceHasher.finish();
                    }
                }
            } catch (error) {
                void sourceWitnessTask?.catch(() => undefined);
                await writable.abort().catch(() => undefined);
                throw error;
            }
            // Stage the manifest intent BEFORE the final destination check so any external write landing
            // while the manifest commit is delayed is caught before `writable.close()`.
            try {
                await stage(witness!);
            } catch (error) {
                await writable.abort().catch(() => undefined);
                throw error;
            }
            try {
                if (expectedContent !== null) {
                    const currentFile = await handle.getFile();
                    if (!fileMatchesExpectedMetadata(currentFile, expected) || fileFact(currentFile) !== beforeMeta) {
                        await writable.abort().catch(() => undefined);
                        return { status: 'conflict' } as const;
                    }
                    // Metadata alone cannot distinguish a concurrent same-size, same-mtime replacement,
                    // so run the single destination content check here after staging and right before `close()`.
                    const finalContentMatched = await blobContentWitness(currentFile).then(
                        (actual) => actual === expectedContent,
                        async (error: unknown) => {
                            if (isRecord(error) && error.name === 'NotReadableError') {
                                const rechecked = await handle.getFile().catch(() => null);
                                if (rechecked && fileFact(rechecked) !== beforeMeta) {
                                    return false;
                                }
                            }
                            throw error;
                        },
                    );
                    if (!finalContentMatched) {
                        await writable.abort().catch(() => undefined);
                        return { status: 'conflict' } as const;
                    }
                }
            } catch (error) {
                await writable.abort().catch(() => undefined);
                throw error;
            }
            await writable.close();
            // One snapshot of the file names what it holds now: another program may have written it since the close.
            // The store worker hashes it while this lock is held, so no other publication writes the file meanwhile.
            const written = await handle.getFile();
            const content = await blobContentWitness(written);
            if (content === witness) {
                keepPickedFileCopy(key, written);
            }
            return content === witness
                ? ({ status: 'published', witness: `${fileFact(written)} ${content}` } as const)
                : ({ status: 'conflict' } as const);
        });
    },
};
