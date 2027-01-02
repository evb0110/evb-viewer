import { isAbortError } from '@contracts/isAbortError';
import { createBrowserDocumentRef, managedPdfSource, tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { installManagedDocuments, reportDocumentNotice, reportSavedPdf } from '@app/utils/managedDocuments';
import { dispatchBrowserMenuEvent } from '@app/platform/browserMenuBar';
import { readLocalStorageItem, safeSetLocalStorageItem, safeRemoveLocalStorageItem } from '@app/utils/localStorage';
import * as v from 'valibot';
import {
    importManagedPdf,
    listManagedPdfs,
    managedWitness,
    readCommittedWitness,
    publishManagedPdf,
    readManagedPdf,
    removeManagedPdf,
} from './androidManagedPdfs';
import { contentOf, sameWitness } from '@document-store/contentWitness';
import type { IPublicationPort } from '@document-store/documentDirectory';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { blobContentWitness } from '@app/platform/browser/browserStorePort';
import { observeAndroidEngine } from './androidEngine';
import { evbShell } from '@app/platform/android/bridge';
import { blobChunks, sendDocument, sendDownloadsDocument } from '@app/platform/android/androidDocumentTransport';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { destinationFileName, sourceChunks } from '@app/platform/browser/browserPublication';
import { installExternalDocuments, type IExternalDocuments } from '@app/platform/browser/externalDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { getDocumentKindFromPath } from '@app/utils/supportedDocumentPaths';

type TSource = Awaited<ReturnType<typeof evbShell.pickDocuments>>['files'][number];

const ANDROID_DOWNLOADS_PREFIX = 'android-downloads:';
const ANDROID_DOWNLOADS_NEW_PREFIX = 'android-downloads-new:';
const MEDIA_STORE_URI_PATTERN = /^content:\/\/media\/[A-Za-z0-9._~/-]{1,512}$/;

export function androidDownloadsDestination(uri: string) {
    return ANDROID_DOWNLOADS_PREFIX + uri;
}

export function androidDownloadsNewDestination(fileName: string) {
    return ANDROID_DOWNLOADS_NEW_PREFIX + fileName;
}

export function androidDownloadsUri(destination: string | null | undefined) {
    if (!destination?.startsWith(ANDROID_DOWNLOADS_PREFIX)) {
        return null;
    }
    const uri = destination.slice(ANDROID_DOWNLOADS_PREFIX.length);
    return MEDIA_STORE_URI_PATTERN.test(uri) ? uri : null;
}

function androidDownloadsNewName(destination: string | null | undefined) {
    if (!destination?.startsWith(ANDROID_DOWNLOADS_NEW_PREFIX)) {
        return null;
    }
    const name = destination.slice(ANDROID_DOWNLOADS_NEW_PREFIX.length);
    return name.length > 0 ? name : null;
}

async function downloadsWitness(uri: string) {
    const stat = await evbShell.statDocument({ uri });
    return stat.exists ? (stat.witness ?? null) : null;
}

// D1: external read grants are never overwritten. In-place Save writes to EVB's own
// MediaStore Downloads/EVB Viewer/ file (or an EVB-managed OPFS document), verified
// byte-for-byte with baseline conflict checks before every overwrite.
export const androidSafPublication: IPublicationPort = {
    async witness(destination) {
        const managed = managedPdfSource(destination);
        if (managed) {
            return managedWitness(managed);
        }
        const ownedUri = androidDownloadsUri(destination);
        return ownedUri ? downloadsWitness(ownedUri) : null;
    },
    async source(destination) {
        const managed = managedPdfSource(destination);
        if (managed) {
            return browserDocumentStore.readableBlob(managed);
        }
        throw new Error('Android imports are OPFS snapshots, not writable handles');
    },
    async publish(destination, source, expected, stage) {
        const managed = managedPdfSource(destination);
        if (managed) {
            const result = await publishManagedPdf(managed, source, expected, stage);
            if (result.status === 'published') {
                reportSavedPdf({ name: getBrowserDocumentFileName(managed), updated: true });
            }
            return result;
        }
        const targetUri = androidDownloadsUri(destination);
        const newName = androidDownloadsNewName(destination);
        if (targetUri || newName) {
            const witness = contentOf(source.witness) ?? (await source.file.witness(source.length));
            const expectedWitness = targetUri ? contentOf(expected) : undefined;
            const outcome = await sendDownloadsDocument(newName ?? 'document.pdf', 'application/pdf', source.length, sourceChunks(source), {
                ...(targetUri ? { targetUri } : {}),
                ...(expectedWitness ? { expectedWitness } : {}),
                beforeWrite: (resolvedUri) => stage(witness, androidDownloadsDestination(resolvedUri)),
            });
            if (outcome.status === 'conflict') {
                return { status: 'conflict' };
            }
            reportSavedPdf({
                name: outcome.name,
                ...(outcome.replaced ? { updated: true } : { location: 'downloads' }),
            });
            return {
                status: 'published',
                witness,
                destination: androidDownloadsDestination(outcome.uri),
            };
        }
        const name = destinationFileName(destination);
        if (!name) {
            throw new Error('Choose Save a copy to export this document');
        }
        const witness = contentOf(source.witness) ?? (await source.file.witness(source.length));
        await withPendingSave(name, undefined, () =>
            sendDocument(
                'save',
                name,
                'application/pdf',
                source.length,
                sourceChunks(source),
                undefined,
                () => stage(witness),
                (file) => reportSavedPdf({ ...(file?.name ? { name: file.name } : {}) }),
            ),
        );
        return { status: 'published', witness };
    },
};

async function fetchSource(source: TSource, route: 'intent' | 'saf') {
    const response = await fetch('/_evb/' + route + '/' + encodeURIComponent(source.id), { cache: 'no-store', redirect: 'error' });
    if (response.status !== 200 || !response.body) {
        throw new Error('Unable to read the selected document');
    }
    let received = 0;
    return response.body.pipeThrough(
        new TransformStream<Uint8Array, Uint8Array>({
            transform(chunk, controller) {
                received += chunk.byteLength;
                controller.enqueue(chunk);
            },
            flush() {
                if (!received || (source.size && source.size !== received)) {
                    throw new Error('The selected document is empty or incomplete');
                }
            },
        }),
    );
}

async function importSources(files: TSource[], route: 'intent' | 'saf') {
    const { isSupportedBrowserOpenFileName, storeHostLaunch } = await import('@app/platform/browser-api/public');
    const refs: TDocumentRef[] = [];
    try {
        for (const file of files) {
            if (!isSupportedBrowserOpenFileName(file.name)) {
                throw new Error('Unsupported document type');
            }
            const unsavedSoleImage = route === 'intent' && getDocumentKindFromPath(file.name) === 'image';
            const ref = await storeHostLaunch(file.name, file.mime, await fetchSource(file, route), false, undefined, unsavedSoleImage);
            refs.push(ref);
            if (file.ownedUri) {
                try {
                    const stat = await evbShell.statDocument({ uri: file.ownedUri });
                    const entry = await browserDocumentStore.requireEntry(ref);
                    if (stat.exists && sameWitness(entry.doc?.state().current?.witness, stat.witness)) {
                        await browserDocumentStore.replaceContent(ref, ref, androidDownloadsDestination(file.ownedUri));
                    }
                } catch (error) {
                    BrowserLogger.warn('documents', 'Could not bind owned Downloads destination on open', { error });
                }
            }
        }
        return refs;
    } catch (error) {
        await Promise.all(refs.map((ref) => browserDocumentStore.remove(ref).catch(() => undefined)));
        throw error;
    }
}

let openSources: ((refs: TDocumentRef[]) => void) | undefined;

function openPdf(ref: TDocumentRef) {
    if (!openSources) {
        throw new Error('The workspace is unavailable');
    }
    openSources([ref]);
}

// Save As outlives this page while Android's destination picker is in front: Android may
// reclaim EVB and deliver the new, still empty destination to a fresh process. Remember
// which document was being saved so that process can explain it and offer Save As again.
const PENDING_SAVE_KEY = 'evb-viewer:android:pending-save-as';
const PENDING_SAVE_SCHEMA = v.object({ name: v.pipe(v.string(), v.nonEmpty()), source: v.optional(v.string()) });
let savingAs = false;

function consumePendingSave() {
    const stored = readLocalStorageItem(PENDING_SAVE_KEY);
    safeRemoveLocalStorageItem(PENDING_SAVE_KEY);
    if (stored.status !== 'present') {
        return null;
    }
    try {
        const parsed = v.safeParse(PENDING_SAVE_SCHEMA, JSON.parse(stored.value));
        return parsed.success ? parsed.output : null;
    } catch {
        return null;
    }
}

async function withPendingSave<T>(name: string, source: TDocumentRef | undefined, run: () => Promise<T>): Promise<T> {
    // Android owns one picker. A second request must not replace the first request's Retry source.
    if (savingAs) {
        throw new Error('A document destination picker is already open');
    }
    savingAs = true;
    safeSetLocalStorageItem(PENDING_SAVE_KEY, JSON.stringify({ name, ...(source ? { source } : {}) }));
    try {
        return await run();
    } finally {
        savingAs = false;
        safeRemoveLocalStorageItem(PENDING_SAVE_KEY);
    }
}

async function exportPdf(name: string, blob: Blob, signal?: AbortSignal, source?: TDocumentRef) {
    let actualName: string | undefined;
    await withPendingSave(name, source, () =>
        sendDocument('save', name, 'application/pdf', blob.size, blobChunks(blob), signal, undefined, (file) => {
            actualName = file?.name;
            reportSavedPdf({ ...(file?.name ? { name: file.name } : {}) });
        }),
    );
    return actualName;
}

async function saveDirectPdf(name: string, blob: Blob, signal?: AbortSignal) {
    const outcome = await sendDownloadsDocument(name, 'application/pdf', blob.size, blobChunks(blob), {
        ...(signal ? { signal } : {}),
    });
    if (outcome.status !== 'saved') {
        throw new Error('Could not save document to Downloads');
    }
    reportSavedPdf({ name: outcome.name, location: 'downloads' });
    return { destination: androidDownloadsDestination(outcome.uri), name: outcome.name };
}

/** A new picker for the interrupted document, never for whichever tab has focus. */
async function retrySaveAs(source: TDocumentRef) {
    const path = await browserDocumentStore.getSourceRef(source);
    let opened: Promise<boolean> | undefined;
    dispatchBrowserMenuEvent('onMenuRetrySaveAs', path, (result) => {
        opened = result;
    });
    if (!(await opened)) {
        throw new Error('The document to save did not reopen');
    }
}

async function drainPendingNotices() {
    try {
        for (;;) {
            const response = await evbShell.takeDocumentNotice();
            const notice = response?.notice;
            if (!notice) {
                if (!savingAs) {
                    safeRemoveLocalStorageItem(PENDING_SAVE_KEY);
                }
                return;
            }
            if (notice.kind === 'save-interrupted') {
                // Never write to, replace or remove the uncertain destination.
                const pendingSave = savingAs ? null : consumePendingSave();
                const source = pendingSave?.source ? parseDocumentRef(pendingSave.source) : null;
                reportDocumentNotice({
                    kind: 'save-interrupted',
                    name: notice.name,
                    ...(source ? { retry: () => retrySaveAs(source) } : {}),
                });
            } else {
                reportDocumentNotice(notice);
            }
        }
    } catch (error) {
        BrowserLogger.warn('documents', 'Android document notices are unavailable', { error });
    }
}

function subscribe(receive: (refs: TDocumentRef[]) => void) {
    openSources = receive;
    let active = true;
    const stopEngine = observeAndroidEngine(async (output, jobId, stored) => {
        const { storeHostLaunch } = await import('@app/platform/browser-api/public');
        // Android can stop EVB after the import and before the service forgets the job. The next
        // process then finds the copy under the job's own id instead of importing a second one.
        const adopted = stored && tryBrowserDocumentRefId(stored) ? parseDocumentRef(stored) : null;
        if (adopted) {
            const alreadyOpen = browserDocumentStore.openEntries().some((entry) => entry.ref === adopted);
            const owner = await browserDocumentStore.ensureEntry(adopted).catch(() => null);
            const current = owner?.doc?.state().current;
            if (owner && !owner.memoryOnly && current?.length) {
                const checked = await browserDocumentStore
                    .readableRevision(adopted)
                    .then(async ({ blob }) => ({
                        witness: await blobContentWitness(blob),
                        expected: await blobContentWitness(output),
                    }))
                    .catch(() => null);
                if (checked && checked.witness === checked.expected && !owner.closed && owner.doc?.state().current === current) {
                    if (!alreadyOpen && owner.kind !== 'working') {
                        openPdf(adopted);
                    }
                    return;
                }
            }
        }
        // Never overwrite a damaged adoption target or an edited document. Recover separately under the job ID.
        const ref = createBrowserDocumentRef('EVB.pdf', `engine-${jobId}`);
        // A failed hydration is not permission to create over an existing directory.
        if (!(await browserDocumentStore.ensureEntry(ref))) {
            await storeHostLaunch('EVB.pdf', 'application/pdf', output.stream(), false, ref, true);
        }
        // Startup can restore a damaged manifest as a working tab. Read the entire committed
        // revision before releasing the service's only copy, including after a fresh import.
        const entry = await browserDocumentStore.requireEntry(ref);
        const current = entry.doc?.state().current;
        if (entry.memoryOnly || !current?.length) {
            throw new Error('Missing stored document output');
        }
        const { blob } = await browserDocumentStore.readableRevision(ref);
        const witness = await blobContentWitness(blob);
        // The first revision must still be the native output. A restored tab can have newer edits.
        const expected = current.id === 1 ? await blobContentWitness(output) : contentOf(current.witness);
        if ((expected && witness !== expected) || entry.closed || entry.doc?.state().current !== current) {
            throw new Error('Stored document output changed during recovery');
        }
        if (entry.kind === 'working') {
            return;
        }
        openPdf(ref);
    });
    let draining = false;
    let pending = false;
    async function drain() {
        pending = true;
        if (draining) {
            return;
        }
        draining = true;
        try {
            while (active && pending) {
                pending = false;
                // Android consumes one batch at a time. A failed grant or stream
                // must not strand the next share, including wakes during import.
                try {
                    const { files } = await evbShell.takeDocumentIntent({});
                    if (!files.length) {
                        continue;
                    }
                    pending = true;
                    const { isSupportedBrowserOpenFileName } = await import('@app/platform/browser-api/public');
                    const supported = files.filter((file) => isSupportedBrowserOpenFileName(file.name));
                    if (supported.length < files.length) {
                        // One unreadable format must not cancel the share silently. Name what cannot
                        // open and let the reader open the rest, in the order they were shared.
                        let openingSupported: Promise<void> | undefined;
                        reportDocumentNotice({
                            kind: 'unsupported',
                            names: files.filter((file) => !supported.includes(file)).map((file) => file.name),
                            supportedCount: supported.length,
                            ...(supported.length
                                ? {
                                      openSupported: () => {
                                          openingSupported ??= importAndOpen(supported, 'intent');
                                          return openingSupported;
                                      },
                                  }
                                : {}),
                        });
                        continue;
                    }
                    await importAndOpen(files, 'intent');
                } catch (error) {
                    BrowserLogger.warn('documents', 'Android document import failed', { error });
                    reportDocumentNotice({ kind: 'unreadable' });
                }
            }
        } finally {
            draining = false;
        }
    }
    async function importAndOpen(sources: TSource[], route: 'intent' | 'saf') {
        const refs = await importSources(sources, route);
        if (active) {
            receive(refs);
        } else {
            await Promise.all(refs.map((ref) => browserDocumentStore.remove(ref)));
        }
    }
    let drainingNotices = false;
    let pendingNotices = false;
    async function drainNotices() {
        pendingNotices = true;
        if (drainingNotices) {
            return;
        }
        drainingNotices = true;
        try {
            while (active && pendingNotices) {
                pendingNotices = false;
                await drainPendingNotices();
            }
        } finally {
            drainingNotices = false;
        }
    }
    const wake = () => {
        void drain();
        void drainNotices();
    };
    window.addEventListener('evb-document-intent', wake);
    wake();
    return () => {
        if (openSources === receive) {
            openSources = undefined;
        }
        stopEngine();
        active = false;
        window.removeEventListener('evb-document-intent', wake);
    };
}

export function installAndroidDocuments() {
    if (typeof window === 'undefined') {
        return;
    }
    void navigator.storage?.persist?.().catch(() => false);
    installManagedDocuments({
        manages: (ref) => Boolean(managedPdfSource(ref)),
        list: listManagedPdfs,
        remove: removeManagedPdf,
        async importPdf() {
            const { files } = await evbShell.pickDocuments({ accept: 'application/pdf', multiple: false });
            const file = files[0];
            if (!file) {
                return null;
            }
            if (!/\.pdf$/iu.test(file.name)) {
                throw new Error('Select a PDF');
            }
            return importManagedPdf(file.name, await fetchSource(file, 'saf'));
        },
        async open(ref) {
            if (!managedPdfSource(ref) || !(await browserDocumentStore.exists(ref))) {
                throw new Error('Unknown managed PDF');
            }
            openPdf(ref);
        },
        async exportPdf(ref) {
            try {
                await readManagedPdf(ref, (blob) => exportPdf(getBrowserDocumentFileName(ref), blob, undefined, ref));
            } catch (error) {
                if (!isAbortError(error)) {
                    throw error;
                }
            }
        },
        sharePdf(ref) {
            return readManagedPdf(ref, async (blob) => {
                await sendDocument('share', getBrowserDocumentFileName(ref), 'application/pdf', blob.size, blobChunks(blob));
            });
        },
    });
    installExternalDocuments({
        exportPdf,
        isWritableDestination: (destination) => Boolean(managedPdfSource(destination) || androidDownloadsUri(destination)),
        newDirectDestination: androidDownloadsNewDestination,
        saveDirectPdf,
        publication: androidSafPublication,
        // During fault recovery a new worker rebinds open documents before
        // the repository becomes available. Never wait on the old repository.
        publicationForStore: (port) => ({
            ...androidSafPublication,
            settle: async ({ destination }) => {
                const ownedUri = androidDownloadsUri(destination);
                if (ownedUri) {
                    return downloadsWitness(ownedUri);
                }
                return readCommittedWitness(port, destination);
            },
        }),
        requireDurableStorage: true,
        subscribe,
        async pickSources(accept) {
            const { files } = await evbShell.pickDocuments({ accept, multiple: true, purpose: 'open' });
            return importSources(files, 'saf');
        },
        async pickFiles(accept, multiple) {
            const { files } = await evbShell.pickDocuments({ accept, multiple });
            const picked: File[] = [];
            for (const file of files) {
                const blob = await new Response(await fetchSource(file, 'saf')).blob();
                picked.push(new File([blob], file.name, { type: file.mime, lastModified: file.modified }));
            }
            return picked;
        },
        async saveCopy(name, blob, signal) {
            await sendDocument('save', name, blob.type || 'application/octet-stream', blob.size, blobChunks(blob), signal);
        },
        async printBlob(blob, title, signal) {
            await sendDocument('print', title || 'document.pdf', 'application/pdf', blob.size, blobChunks(blob), signal);
        },
        async printPdfData(bytes, name) {
            try {
                const blob = new Blob([new Uint8Array(bytes)]);
                await sendDocument('print', name || 'document.pdf', 'application/pdf', blob.size, blobChunks(blob));
                return { success: true };
            } catch (error) {
                return { success: false, error: getErrorMessage(error) };
            }
        },
        async sharePdf(name, blob, beforeHandoff, signal) {
            // Only finishDocument opens the chooser. Refuse a stale snapshot even
            // when the last frame has already been acknowledged by the shell.
            async function* checkedChunks() {
                yield* blobChunks(blob);
                await beforeHandoff();
            }
            const fileName = /\.pdf$/iu.test(name) ? name : name + '.pdf';
            await sendDocument('share', fileName, 'application/pdf', blob.size, checkedChunks(), signal);
        },
        async share(ref) {
            const blob = await browserDocumentStore.readableBlob(ref);
            await sendDocument(
                'share',
                getBrowserDocumentFileName(ref),
                blob.type || 'application/octet-stream',
                blob.size,
                blobChunks(blob),
            );
            return true;
        },
    } satisfies IExternalDocuments);
}
