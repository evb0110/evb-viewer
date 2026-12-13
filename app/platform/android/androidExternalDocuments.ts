import { contentOf } from '@document-store/contentWitness';
import type { IPublicationPort } from '@document-store/documentDirectory';
import type { TDocumentRef } from '@contracts/documentRef';
import { evbShell } from '@app/platform/android/bridge';
import { blobChunks, sendDocument } from '@app/platform/android/androidDocumentTransport';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { destinationFileName, sourceChunks } from '@app/platform/browser/browserPublication';
import { installExternalDocuments, type IExternalDocuments } from '@app/platform/browser/externalDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';

type TSource = Awaited<ReturnType<typeof evbShell.pickDocuments>>['files'][number];

// D1: a read grant is not proof of safe atomic replacement. Every publication
// gets a new destination; an interrupted write never establishes a baseline.
export const androidSafPublication: IPublicationPort = {
    async witness() {
        return null;
    },
    async source() {
        throw new Error('Android imports are OPFS snapshots, not writable handles');
    },
    async publish(destination, source, _expected, stage) {
        const name = destinationFileName(destination);
        if (!name) {
            throw new Error('Choose Save a copy to export this document');
        }
        const witness = contentOf(source.witness) ?? (await source.file.witness(source.length));
        await sendDocument('save', name, 'application/pdf', source.length, sourceChunks(source), undefined, () => stage(witness));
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

function subscribe(receive: (refs: TDocumentRef[]) => void) {
    let active = true;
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
                const { files } = await evbShell.takeDocumentIntent({});
                if (!files.length) {
                    continue;
                }
                pending = true;
                const refs = await importSources(files, 'intent');
                if (active) {
                    receive(refs);
                } else {
                    await Promise.all(refs.map((ref) => browserDocumentStore.remove(ref)));
                }
            }
        } catch (error) {
            BrowserLogger.warn('documents', 'Android document import failed', { error });
        } finally {
            draining = false;
        }
    }
    const wake = () => void drain();
    window.addEventListener('evb-document-intent', wake);
    wake();
    return () => {
        active = false;
        window.removeEventListener('evb-document-intent', wake);
    };
}

export function installAndroidDocuments() {
    if (typeof window === 'undefined') {
        return;
    }
    void navigator.storage?.persist?.().catch(() => false);
    installExternalDocuments({
        publication: androidSafPublication,
        requireDurableStorage: true,
        subscribe,
        async pickSources(accept) {
            const { files } = await evbShell.pickDocuments({ accept, multiple: true });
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
        saveCopy: (name, blob, signal) =>
            sendDocument('save', name, blob.type || 'application/octet-stream', blob.size, blobChunks(blob), signal),
        printBlob: (blob, title, signal) =>
            sendDocument('print', title || 'document.pdf', 'application/pdf', blob.size, blobChunks(blob), signal),
        async printPdfData(bytes, name) {
            try {
                const blob = new Blob([new Uint8Array(bytes)]);
                await sendDocument('print', name || 'document.pdf', 'application/pdf', blob.size, blobChunks(blob));
                return { success: true };
            } catch (error) {
                return { success: false, error: getErrorMessage(error) };
            }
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
