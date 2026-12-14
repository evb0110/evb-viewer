import type { IStorePort } from '@document-store/storePort';
import { BrowserLogger } from '@app/utils/browserLogger';
import { browserDocumentLockName } from '@app/platform/browser/browserDocumentRepository';
import { holdBrowserLock } from '@app/platform/browser/runBrowserLock';
import { sameWitness } from '@document-store/contentWitness';
import { decodeManifest, DOCUMENTS_DIR, MANIFEST_NAME, type IPublishSource, type TPublishResult } from '@document-store/documentDirectory';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IManagedPdf } from '@app/utils/managedDocuments';
import {
    browserDocumentRefId,
    createBrowserDocumentRef,
    isManagedPdfId,
    managedPdfSource,
} from '@app/platform/browser/browserDocumentRefs';
import { browserDocumentStore as store } from '@app/platform/browserDocumentStore';
import { runBrowserLock } from '@app/platform/browser/runBrowserLock';
import { sourceChunks } from '@app/platform/browser/browserPublication';

function withLibraryPdf<T>(ref: TDocumentRef, operation: () => Promise<T>) {
    if (!managedPdfSource(ref) || !navigator.locks) {
        throw new Error('Managed PDF storage is unavailable');
    }
    return runBrowserLock('evb:library:' + browserDocumentRefId(ref), operation);
}

// No secondary catalogue or Recent Files dependency. A crash before the
// first manifest commits leaves no list entry, and a later revision switches
// the name, length and bytes together through DocumentDirectory's manifest.
export async function listManagedPdfs(): Promise<IManagedPdf[]> {
    const { durable } = await store.stores();
    if (!durable) {
        throw new Error('Durable document storage is unavailable');
    }
    const items: IManagedPdf[] = [];
    for (const id of (await durable.port.list(DOCUMENTS_DIR)).filter(isManagedPdfId)) {
        const dir = DOCUMENTS_DIR + '/' + id;
        try {
            if (!(await durable.port.list(dir)).includes(MANIFEST_NAME)) {
                if (!navigator.locks) {
                    continue;
                }
                const release = await holdBrowserLock(browserDocumentLockName(id));
                if (release) {
                    try {
                        // Only crash debris from an incomplete first import. Never
                        // discard a committed but unreadable manifest.
                        if (!(await durable.port.list(dir)).includes(MANIFEST_NAME)) {
                            await durable.port.remove(dir);
                        }
                    } finally {
                        release();
                    }
                }
                continue;
            }
            const { name, current } = decodeManifest(await durable.port.read(dir + '/' + MANIFEST_NAME));
            if (name && current) {
                items.push({ ref: createBrowserDocumentRef(name, id), name, size: current.length });
            }
        } catch (error) {
            BrowserLogger.warn('documents', 'Could not read a library entry', { id, error });
        }
    }
    return items.sort((a, b) => a.name.localeCompare(b.name));
}

export async function importManagedPdf(name: string, stream: ReadableStream<Uint8Array>): Promise<IManagedPdf> {
    try {
        return await runBrowserLock('evb:library:import', async () => {
            const existing = new Set((await listManagedPdfs()).map((item) => item.name.toLowerCase()));
            const stem = name.replace(/\.pdf$/iu, '');
            for (let i = 2; existing.has(name.toLowerCase()); i++) {
                name = stem + ' (' + i + ').pdf';
            }
            const ref = createBrowserDocumentRef(name, 'managed-' + crypto.randomUUID());
            return withLibraryPdf(ref, async () => {
                await store.createStoredDocument(name, stream, {
                    ref,
                    kind: 'source',
                    mimeType: 'application/pdf',
                    memoryFallback: false,
                });
                const entry = await store.requireEntry(ref);
                const size = entry.fileSize;
                await store.release(ref);
                return { ref, name, size };
            });
        });
    } catch (error) {
        // fetchSource has already opened a provider stream, even when
        // acquiring the lock or listing existing names fails before reading.
        await stream.cancel().catch(() => undefined);
        throw error;
    }
}

export async function readCommittedWitness(port: IStorePort, destination: string) {
    const ref = managedPdfSource(destination);
    if (!ref) {
        return null;
    }
    const path = [DOCUMENTS_DIR, browserDocumentRefId(ref), MANIFEST_NAME].join('/');
    return decodeManifest(await port.read(path)).current?.witness ?? null;
}

export function removeManagedPdf(ref: TDocumentRef) {
    return withLibraryPdf(ref, () => store.deleteManagedPdf(ref));
}

export async function managedWitness(ref: TDocumentRef) {
    const { durable } = await store.stores();
    if (!durable) {
        throw new Error('Durable storage unavailable');
    }
    return readCommittedWitness(durable.port, ref);
}

export function readManagedPdf<T>(ref: TDocumentRef, read: (blob: Blob) => Promise<T>) {
    return withLibraryPdf(ref, async () => {
        const held = store.openEntries().some((item) => item.ref === ref);
        try {
            return await read(await store.readableBlob(ref));
        } finally {
            if (!held) {
                await store.release(ref);
            }
        }
    });
}

export function publishManagedPdf(
    ref: TDocumentRef,
    source: IPublishSource,
    expected: string | null,
    stage: (witness: string) => Promise<void>,
): Promise<TPublishResult> {
    return withLibraryPdf(ref, async () => {
        const held = store.openEntries().some((item) => item.ref === ref);
        try {
            const entry = await store.requireEntry(ref);
            const doc = entry.doc;
            if (!doc || entry.memoryOnly || !sameWitness(doc.state().current?.witness, expected)) {
                return { status: 'conflict' };
            }
            const witness = await source.file.witness(source.length);
            const revision = doc.state().current!.id;
            await stage(witness);
            // Write a fresh revision, verify it, then swap the source manifest.
            // The working manifest's pending witness settles either crash boundary.
            const result = await doc.mutate(revision, {
                kind: 'rewrite',
                imported: true,
                drafts: 'clear',
                source: async (file) => {
                    // A failed manifest swap can leave this unreferenced private
                    // revision file behind. Never retain a longer attempt's tail.
                    await file.truncate(0);
                    let offset = 0;
                    for await (const chunk of sourceChunks(source)) {
                        await file.writeAt(offset, new Uint8Array(chunk));
                        offset += chunk.byteLength;
                    }
                    if (offset !== source.length || (await file.size()) !== offset || !sameWitness(await file.witness(offset), witness)) {
                        throw new Error('Managed PDF revision could not be verified');
                    }
                },
            });
            if (result.status !== 'committed') {
                return { status: 'conflict' };
            }
            entry.fileSize = result.revision.length;
            entry.updatedAt = Date.now();
            await store
                .touchRecentFile(ref)
                .catch((error: unknown) => BrowserLogger.warn('documents', 'Could not refresh the saved library entry', { error }));
            return { status: 'published', witness };
        } finally {
            if (!held) {
                await store
                    .release(ref)
                    .catch((error: unknown) => BrowserLogger.warn('documents', 'Could not release the saved library entry', { error }));
            }
        }
    });
}
