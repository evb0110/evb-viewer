import { isAbortError } from '@contracts/isAbortError';
import { managedPdfSource } from '@app/platform/browser/browserDocumentRefs';
import { blobContentWitness } from '@app/platform/browser/browserStorePort';
import { installManagedDocuments, reportDocumentNotice, reportSavedPdf } from '@app/utils/managedDocuments';
import { dispatchBrowserMenuEvent, onBrowserMenuDocumentStateChange } from '@app/platform/browserMenuBar';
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
import { observeAndroidEngine } from './androidEngine';
import { evbShell } from '@app/platform/android/bridge';
import { blobChunks, sendDocument } from '@app/platform/android/androidDocumentTransport';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { destinationFileName, sourceChunks } from '@app/platform/browser/browserPublication';
import { installExternalDocuments, type IExternalDocuments } from '@app/platform/browser/externalDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';

type TSource = Awaited<ReturnType<typeof evbShell.pickDocuments>>['files'][number];

// D1: a read grant is not proof of safe atomic replacement. Every shared publication
// gets a new destination; an interrupted write never establishes a baseline.
export const androidSafPublication: IPublicationPort = {
    async witness(destination) {
        const managed = managedPdfSource(destination);
        return managed ? managedWitness(managed) : null;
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
            return publishManagedPdf(managed, source, expected, stage);
        }
        const name = destinationFileName(destination);
        if (!name) {
            throw new Error('Choose Save a copy to export this document');
        }
        const witness = contentOf(source.witness) ?? (await source.file.witness(source.length));
        await sendDocument(
            'save',
            name,
            'application/pdf',
            source.length,
            sourceChunks(source),
            undefined,
            () => stage(witness),
            (file) => offerCopy(file, witness),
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
            refs.push(await storeHostLaunch(file.name, file.mime, await fetchSource(file, route), false));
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

function offerCopy(file: TSource | undefined, witness: string) {
    if (!file) {
        reportSavedPdf({});
        return;
    }
    reportSavedPdf({
        name: file.name,
        async open() {
            const name = /\.pdf$/iu.test(file.name) ? file.name : file.name + '.pdf';
            const [ref] = await importSources([{ ...file, name, mime: 'application/pdf' }], 'saf');
            if (!ref) {
                throw new Error('Missing exported PDF');
            }
            try {
                const snapshot = await browserDocumentStore.requireEntry(ref);
                if (!sameWitness(snapshot.doc?.state().current?.witness, witness)) {
                    throw new Error('The exported file has changed');
                }
                openPdf(ref);
            } catch (error) {
                await browserDocumentStore.remove(ref);
                throw error;
            }
        },
    });
}

// Save As outlives this page while Android's destination picker is in front: Android may
// reclaim EVB and deliver the new, still empty destination to a fresh process. Remember
// which document was being saved so that process can explain it and offer Save As again.
const PENDING_SAVE_KEY = 'evb-viewer:android:pending-save-as';
const PENDING_SAVE_SCHEMA = v.object({ name: v.pipe(v.string(), v.nonEmpty()), source: v.optional(v.string()) });

function takePendingSave() {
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

async function exportPdf(name: string, blob: Blob, signal?: AbortSignal, source?: TDocumentRef) {
    const witness = await blobContentWitness(blob);
    let actualName: string | undefined;
    safeSetLocalStorageItem(PENDING_SAVE_KEY, JSON.stringify({ name, ...(source ? { source } : {}) }));
    try {
        await sendDocument('save', name, 'application/pdf', blob.size, blobChunks(blob), signal, undefined, (file) => {
            actualName = file?.name;
            offerCopy(file, witness);
        });
    } finally {
        safeRemoveLocalStorageItem(PENDING_SAVE_KEY);
    }
    return actualName;
}

/** Reopens `source` and starts Save As on it once it is the active document. */
async function retrySaveAs(source: TDocumentRef) {
    if (!(await browserDocumentStore.exists(source))) {
        throw new Error('The document to save is no longer stored');
    }
    await new Promise<void>((resolve, reject) => {
        const timeout = window.setTimeout(() => {
            stop();
            reject(new Error('The document did not reopen'));
        }, 60_000);
        const stop = onBrowserMenuDocumentStateChange((state) => {
            if (state?.hasDocument && state.canSaveAs !== false) {
                window.clearTimeout(timeout);
                stop();
                resolve();
            }
        });
        try {
            openPdf(source);
        } catch (error) {
            window.clearTimeout(timeout);
            stop();
            reject(error);
        }
    });
    dispatchBrowserMenuEvent('onMenuSaveAs');
}

async function drainNotices(pendingSave: ReturnType<typeof takePendingSave>) {
    try {
        for (;;) {
            const { notice } = await evbShell.takeDocumentNotice();
            if (!notice) {
                return;
            }
            if (notice.kind === 'save-interrupted') {
                // Never write to, replace or remove the uncertain destination.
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
    const stopEngine = observeAndroidEngine(async (output) => {
        const { storeHostLaunch } = await import('@app/platform/browser-api/public');
        const ref = await storeHostLaunch('EVB.pdf', 'application/pdf', output.stream(), false);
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
                        reportDocumentNotice({
                            kind: 'unsupported',
                            names: files.filter((file) => !supported.includes(file)).map((file) => file.name),
                            supportedCount: supported.length,
                            ...(supported.length ? { openSupported: () => importAndOpen(supported, 'intent') } : {}),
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
    // Read once per page: a save still pending at load was interrupted by the previous process.
    const pendingSave = takePendingSave();
    const wake = () => {
        void drain();
        void drainNotices(pendingSave);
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
                await readManagedPdf(ref, (blob) => exportPdf(getBrowserDocumentFileName(ref), blob));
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
        publication: androidSafPublication,
        // During fault recovery a new worker rebinds open documents before
        // the repository becomes available. Never wait on the old repository.
        publicationForStore: (port) => ({
            ...androidSafPublication,
            settle: ({ destination }) => readCommittedWitness(port, destination),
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
