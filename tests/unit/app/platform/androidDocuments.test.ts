// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { androidSafPublication, installAndroidDocuments } from '@app/platform/android/androidExternalDocuments';
import { sendDocument, blobChunks } from '@app/platform/android/androidDocumentTransport';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { BrowserDocumentStore, browserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import type { TDocumentRef } from '@contracts/documentRef';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { downloadDestination, handleDestination } from '@app/platform/browser/browserPublication';
import { pickSaveTarget } from '@app/platform/browser-api/browserFilePickerAdapter';

const shell = vi.hoisted(() => ({
    beginDocument: vi.fn(),
    finishDocument: vi.fn(),
    takeDocumentIntent: vi.fn(),
    pickDocuments: vi.fn(),
}));
vi.mock('@app/platform/android/bridge', () => ({ evbShell: shell }));

function channel(onChunk: (frame: Uint8Array) => void) {
    const port = Object.assign(new EventTarget(), {
        postMessage(data: ArrayBuffer) {
            const frame = new Uint8Array(data);
            const header = frame.indexOf(10);
            const key = new TextDecoder().decode(frame.subarray(0, header));
            onChunk(frame.subarray(header + 1));
            port.dispatchEvent(new MessageEvent('message', { data: key }));
        },
    });
    window.EvbDocumentOutput = port;
}

describe('Android SAF publication', () => {
    beforeEach(() => {
        shell.beginDocument.mockResolvedValue({ id: 'test' });
        shell.finishDocument.mockResolvedValue({ ok: true });
    });
    afterEach(() => {
        vi.resetAllMocks();
        vi.unstubAllGlobals();
        Reflect.deleteProperty(window, 'EvbDocumentOutput');
    });
    it('streams the current PDF with its display name and PDF type, without opening a save picker', async () => {
        installAndroidDocuments();
        const blob = new Blob([new Uint8Array(4 * 1024 * 1024), 'edit']);
        const received: number[] = [];
        channel((bytes) => received.push(bytes.length));
        await getExternalDocuments()!.sharePdf!('Скан', blob, async () => undefined, new AbortController().signal);
        expect(shell.beginDocument).toHaveBeenCalledExactlyOnceWith({
            name: 'Скан.pdf',
            mime: 'application/pdf',
            purpose: 'share',
            size: blob.size,
        });
        expect(received).toEqual([4 * 1024 * 1024, 4]);
        expect(shell.finishDocument).toHaveBeenCalledExactlyOnceWith({ id: 'test', abort: false });
    });
    it('aborts the native share instead of opening the chooser if the source changes during transfer', async () => {
        installAndroidDocuments();
        let edited = false;
        channel(() => {
            edited = true;
        });
        const check = async () => {
            if (edited) {
                throw new Error('Stale share');
            }
        };
        await expect(getExternalDocuments()!.sharePdf!('A.PDF', new Blob(['A']), check, new AbortController().signal)).rejects.toThrow(
            'Stale share',
        );
        expect(shell.beginDocument).toHaveBeenCalledWith(expect.objectContaining({ name: 'A.PDF' }));
        expect(shell.finishDocument).toHaveBeenCalledExactlyOnceWith({ id: 'test', abort: true });
    });
    it('stages before the first write, chunks and waits for verified completion', async () => {
        const file = await createMemoryStorePort().open('doc');
        const length = 4 * 1024 * 1024 + 7;
        await file.writeAt(0, new Uint8Array(length));
        const received: number[] = [];
        const stage = vi.fn().mockResolvedValue(undefined);
        channel((bytes) => {
            expect(stage).toHaveBeenCalledOnce();
            received.push(bytes.length);
        });
        const result = await androidSafPublication.publish(downloadDestination('doc.pdf'), { file, path: 'doc', length }, null, stage);
        expect(result).toEqual({ status: 'published', witness: await file.witness(length) });
        expect(received).toEqual([length - 7, 7]);
        expect(shell.finishDocument).toHaveBeenCalledWith({ id: 'test', abort: false, returnFile: true });
    });
    it('does not acknowledge a failed verification or fall back to overwriting', async () => {
        channel(() => undefined);
        shell.finishDocument.mockResolvedValueOnce({ ok: false });
        const blob = new Blob(['document']);
        await expect(sendDocument('save', 'doc.pdf', 'application/pdf', blob.size, blobChunks(blob))).rejects.toThrow('verified');
        expect(shell.finishDocument).toHaveBeenLastCalledWith({ id: 'test', abort: true });
        const file = await createMemoryStorePort().open('doc');
        await expect(
            androidSafPublication.publish(handleDestination('original'), { file, path: 'doc', length: 0 }, null, vi.fn()),
        ).rejects.toThrow('Save a copy');
        expect(shell.beginDocument).toHaveBeenCalledOnce();
    });
    it('rejects incomplete input before native completion', async () => {
        channel(() => undefined);
        await expect(sendDocument('save', 'doc.pdf', 'application/pdf', 4, blobChunks(new Blob(['x'])))).rejects.toThrow('Incomplete');
        expect(shell.finishDocument).toHaveBeenCalledExactlyOnceWith({ id: 'test', abort: true });
    });
    it('ignores advertised browser save handles and treats picker cancellation as abort', async () => {
        installAndroidDocuments();
        const picker = vi.fn();
        vi.stubGlobal('showSaveFilePicker', picker);
        expect(await pickSaveTarget({ suggestedName: 'doc.pdf', pickerTypes: [] })).toEqual({
            fileName: 'doc.pdf',
            handle: null,
            canceled: false,
        });
        expect(picker).not.toHaveBeenCalled();
        channel(() => undefined);
        shell.beginDocument.mockResolvedValue({ id: '' });
        await expect(getExternalDocuments()?.saveCopy('doc.pdf', new Blob(['test']))).rejects.toMatchObject({ name: 'AbortError' });
        const stage = vi.fn();
        const file = await createMemoryStorePort().open('doc');
        await expect(
            androidSafPublication.publish(downloadDestination('doc.pdf'), { file, path: 'doc', length: 0 }, null, stage),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(stage).not.toHaveBeenCalled();
        expect(shell.finishDocument).not.toHaveBeenCalled();
    });
    it('does not downgrade an imported document to a volatile working copy when a fork runs out of quota', async () => {
        installAndroidDocuments();
        const store = new BrowserDocumentStore();
        const durable = { port: createMemoryStorePort(), publication: androidSafPublication };
        const memory = { port: createMemoryStorePort(), publication: androidSafPublication };
        vi.spyOn(store, 'stores').mockResolvedValue({ durable, memory });
        const source = await store.createStoredDocument('source.pdf', new Uint8Array([1, 2, 3]), {
            kind: 'source',
            retention: 'durable',
            mimeType: 'application/pdf',
            memoryFallback: false,
        });
        const full = new DOMException('Storage full', 'QuotaExceededError');
        vi.spyOn(durable.port, 'copy').mockRejectedValue(full);
        await expect(store.cloneAsWorkingCopy(source)).rejects.toThrow(full);
        expect(await memory.port.list('documents')).toEqual([]);
        expect(await store.read(source)).toEqual(new Uint8Array([1, 2, 3]));
        await store.remove(source);
    });
    it.each(['unreadable stream', 'rejected native grant'])('opens the next shared PDF after a failed import: %s', async (failure) => {
        installAndroidDocuments();
        const file = { name: 'Next.pdf', id: 'next', mime: 'application/pdf', size: 4, modified: 0, persisted: false };
        const fetch = vi.fn().mockResolvedValue(new Response('%PDF'));
        if (failure === 'unreadable stream') {
            shell.takeDocumentIntent.mockResolvedValueOnce({ files: [{ ...file, id: 'expired', name: 'Expired.pdf' }] });
            fetch.mockResolvedValueOnce(new Response(null, { status: 403 }));
        } else {
            shell.takeDocumentIntent.mockImplementationOnce(async () => {
                window.dispatchEvent(new Event('evb-document-intent'));
                throw new Error('Cannot read selected documents');
            });
        }
        shell.takeDocumentIntent.mockResolvedValueOnce({ files: [file] }).mockResolvedValue({ files: [] });
        vi.stubGlobal('fetch', fetch);
        const ref = createBrowserDocumentRef(file.name);
        const create = vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(ref);
        const received = Promise.withResolvers<TDocumentRef[]>();
        const stop = getExternalDocuments()!.subscribe(received.resolve);
        try {
            await expect(received.promise).resolves.toEqual([ref]);
            expect(create).toHaveBeenCalledExactlyOnceWith(
                file.name,
                expect.anything(),
                expect.objectContaining({ memoryFallback: false }),
            );
        } finally {
            stop();
            create.mockRestore();
        }
    });
});
