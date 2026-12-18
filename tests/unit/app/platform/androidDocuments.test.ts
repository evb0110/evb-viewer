// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { runAndroidEngine } from '@app/platform/android/androidEngine';
import {
    androidDownloadsDestination,
    androidDownloadsNewDestination,
    androidSafPublication,
    installAndroidDocuments,
} from '@app/platform/android/androidExternalDocuments';
import { sendDocument, blobChunks } from '@app/platform/android/androidDocumentTransport';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { BrowserDocumentStore, browserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import type { TDocumentRef } from '@contracts/documentRef';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { downloadDestination, handleDestination } from '@app/platform/browser/browserPublication';
import { pickSaveTarget } from '@app/platform/browser-api/browserFilePickerAdapter';
import { onDocumentNotice, onPdfSaved, type ISavedPdf, type TDocumentNotice } from '@app/utils/managedDocuments';

const shell = vi.hoisted(() => ({
    onEngineJob: vi.fn(async () => ({ remove: vi.fn() })),
    engineStatus: vi.fn<() => Promise<unknown>>(async () => ({ visible: true })),
    submitEngine: vi.fn(),
    promptEngine: vi.fn(),
    resumeEngine: vi.fn(),
    cancelEngine: vi.fn(),
    acknowledgeEngine: vi.fn(),
    beginDocument: vi.fn(),
    finishDocument: vi.fn(),
    statDocument: vi.fn(),
    takeDocumentIntent: vi.fn(),
    takeDocumentNotice: vi.fn(),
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
    it('streams ordered snapshots and imports the completed engine result before releasing it', async () => {
        const chunks: number[] = [];
        channel((bytes) => chunks.push(bytes.length));
        shell.beginDocument.mockResolvedValueOnce({ id: 'first' }).mockResolvedValueOnce({ id: 'second' });
        shell.submitEngine.mockResolvedValue({ id: 'job' });
        const report = { pageCount: 2 };
        shell.engineStatus.mockResolvedValueOnce({
            visible: true,
            job: { id: 'job', phase: 'complete', size: 5 },
            report,
        });
        vi.stubGlobal('fetch', async (url: string) => {
            expect(url).toBe('/_evb/engine/out/job/output');
            expect(shell.acknowledgeEngine).not.toHaveBeenCalled();
            return new Response('%PDF-');
        });
        const job = { kind: 'images-to-pdf', options: { names: ['a.png', 'b.png'] } };
        const result = await runAndroidEngine(job, [new Blob(['a']), new Blob(['bb'])]);
        expect(chunks).toEqual([1, 2]);
        expect(shell.submitEngine).toHaveBeenCalledWith({ ...job, inputs: ['first', 'second'] });
        expect(await result.output?.text()).toBe('%PDF-');
        expect(result.report).toEqual(report);
        expect(shell.acknowledgeEngine).toHaveBeenCalledWith('job');
    });
    it('waits for explicit resume and returns a report without downloading a missing PDF', async () => {
        channel(() => {});
        shell.submitEngine.mockResolvedValue({ id: 'job' });
        const report = { smaller: false };
        shell.engineStatus
            .mockResolvedValueOnce({ visible: true, job: { id: 'job', phase: 'paused', reason: 'battery' } })
            .mockResolvedValueOnce({ visible: true, job: { id: 'job', phase: 'complete', size: 0 }, report });
        const choice = Promise.withResolvers<{ action: string }>();
        shell.promptEngine.mockReturnValue(choice.promise);
        const fetch = vi.fn();
        vi.stubGlobal('fetch', fetch);
        const result = runAndroidEngine({ kind: 'optimize', options: {} }, [new Blob(['%PDF-'])]);
        await vi.waitFor(() => expect(shell.promptEngine).toHaveBeenCalledWith('battery'));
        expect(shell.resumeEngine).not.toHaveBeenCalled();
        choice.resolve({ action: 'resume' });
        await expect(result).resolves.toEqual({ output: null, report });
        expect(shell.resumeEngine).toHaveBeenCalledWith('job');
        expect(fetch).not.toHaveBeenCalled();
        expect(shell.acknowledgeEngine).toHaveBeenCalledWith('job');
    });
    it('cancels the paused native job when the user discards it', async () => {
        channel(() => {});
        shell.submitEngine.mockResolvedValue({ id: 'job' });
        shell.engineStatus.mockResolvedValueOnce({ visible: true, job: { id: 'job', phase: 'paused', reason: 'interrupted' } });
        shell.promptEngine.mockResolvedValue({ action: 'discard' });
        await expect(runAndroidEngine({ kind: 'optimize', options: {} }, [new Blob(['%PDF-'])])).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(shell.cancelEngine).toHaveBeenCalledWith('job');
        expect(shell.resumeEngine).not.toHaveBeenCalled();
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
    it('saves once to Downloads/EVB Viewer, updates that URI in place on subsequent saves, and refuses external conflicts', async () => {
        installAndroidDocuments();
        const uri = 'content://media/external_primary/downloads/77';
        const savedEvents: ISavedPdf[] = [];
        const stop = onPdfSaved((event) => savedEvents.push(event));
        try {
            const port = createMemoryStorePort();
            const file = await port.open('doc');
            const v1 = new TextEncoder().encode('%PDF-1.7-first');
            await file.writeAt(0, v1);
            const w1 = await file.witness(v1.length);
            channel(() => undefined);

            shell.beginDocument.mockResolvedValueOnce({ id: 'tx-1', uri });
            shell.finishDocument.mockResolvedValueOnce({ ok: true, savedUri: uri, savedName: 'report.pdf' });
            const stage1 = vi.fn().mockResolvedValue(undefined);
            const first = await androidSafPublication.publish(
                androidDownloadsNewDestination('report.pdf'),
                { file, path: 'doc', length: v1.length },
                null,
                stage1,
            );
            expect(first).toEqual({
                status: 'published',
                witness: w1,
                destination: androidDownloadsDestination(uri),
            });
            expect(stage1).toHaveBeenCalledExactlyOnceWith(w1, androidDownloadsDestination(uri));
            expect(shell.beginDocument).toHaveBeenLastCalledWith({
                name: 'report.pdf',
                mime: 'application/pdf',
                purpose: 'save-downloads',
                size: v1.length,
            });
            expect(savedEvents).toEqual([{ name: 'report.pdf', location: 'downloads' }]);

            // Second save updates the same URI in place with baseline witness guard.
            const v2 = new TextEncoder().encode('%PDF-1.7-second-edit');
            await file.truncate(0);
            await file.writeAt(0, v2);
            const w2 = await file.witness(v2.length);
            shell.beginDocument.mockResolvedValueOnce({ id: 'tx-2', uri });
            shell.finishDocument.mockResolvedValueOnce({ ok: true, savedUri: uri, savedName: 'report.pdf' });
            const stage2 = vi.fn().mockResolvedValue(undefined);
            const second = await androidSafPublication.publish(
                androidDownloadsDestination(uri),
                { file, path: 'doc', length: v2.length },
                w1,
                stage2,
            );
            expect(second).toEqual({
                status: 'published',
                witness: w2,
                destination: androidDownloadsDestination(uri),
            });
            expect(shell.beginDocument).toHaveBeenLastCalledWith({
                name: 'document.pdf',
                mime: 'application/pdf',
                purpose: 'save-downloads',
                size: v2.length,
                targetUri: uri,
                expectedWitness: w1,
            });
            expect(savedEvents[1]).toEqual({ name: 'report.pdf', updated: true });

            // External modification conflict must abort without writing or staging.
            shell.beginDocument.mockResolvedValueOnce({ id: '', conflict: true });
            const stage3 = vi.fn().mockResolvedValue(undefined);
            const third = await androidSafPublication.publish(
                androidDownloadsDestination(uri),
                { file, path: 'doc', length: v2.length },
                w2,
                stage3,
            );
            expect(third).toEqual({ status: 'conflict' });
            expect(stage3).not.toHaveBeenCalled();

            // Witness checks delegate to statDocument.
            shell.statDocument.mockResolvedValueOnce({ exists: true, witness: w2, name: 'report.pdf' });
            expect(await androidSafPublication.witness(androidDownloadsDestination(uri))).toBe(w2);
            shell.statDocument.mockResolvedValueOnce({ exists: false });
            expect(await androidSafPublication.witness(androidDownloadsDestination(uri))).toBeNull();
        } finally {
            stop();
        }
    });
    it('exports via SAF without offering a duplicate-tab Open copy action', async () => {
        installAndroidDocuments();
        channel(() => undefined);
        const savedEvents: ISavedPdf[] = [];
        const stop = onPdfSaved((event) => savedEvents.push(event));
        try {
            const fileReceipt = {
                id: '7b9c78ca-e3fd-4901-944e-9175dfbfecef',
                name: 'report – copy.pdf',
                mime: 'application/pdf',
                size: 4,
                persisted: false,
                modified: 0,
            };
            shell.finishDocument.mockResolvedValueOnce({ ok: true, file: fileReceipt });
            const actualName = await getExternalDocuments()!.exportPdf!('report – copy.pdf', new Blob(['%PDF']));
            expect(actualName).toBe('report – copy.pdf');
            expect(savedEvents).toEqual([{ name: 'report – copy.pdf' }]);
            expect('open' in savedEvents[0]!).toBe(false);
        } finally {
            stop();
        }
    });
});

describe('Android document handoffs that cannot finish', () => {
    const intentFile = (id: string, name: string, mime: string) => ({ id, name, mime, size: 3, persisted: false, modified: 0 });
    let notices: TDocumentNotice[];
    let stopNotices: () => void;
    beforeEach(() => {
        notices = [];
        stopNotices = onDocumentNotice((notice) => notices.push(notice));
        shell.takeDocumentNotice.mockResolvedValue({});
        shell.takeDocumentIntent.mockResolvedValue({ files: [] });
    });
    afterEach(() => {
        stopNotices();
        localStorage.clear();
        vi.resetAllMocks();
        Reflect.deleteProperty(window, 'EvbDocumentOutput');
    });

    it('names a shared file EVB cannot open and opens nothing until the reader asks for the rest', async () => {
        shell.takeDocumentIntent
            .mockResolvedValueOnce({ files: [intentFile('a', 'photo.heic', 'image/heic'), intentFile('b', 'photo.png', 'image/png')] })
            .mockResolvedValue({ files: [] });
        installAndroidDocuments();
        const receive = vi.fn();
        const stop = getExternalDocuments()!.subscribe(receive);
        await vi.waitFor(() => expect(notices).toHaveLength(1));
        stop();
        expect(notices[0]).toMatchObject({ kind: 'unsupported', names: ['photo.heic'], supportedCount: 1 });
        expect(notices[0]!.kind === 'unsupported' && typeof notices[0]!.openSupported).toBe('function');
        expect(receive).not.toHaveBeenCalled();
    });

    it('explains a Save As interrupted by the previous process and offers to save the same document again', async () => {
        const source = createBrowserDocumentRef('book.pdf', 'saved-source');
        localStorage.setItem('evb-viewer:android:pending-save-as', JSON.stringify({ name: 'book copy.pdf', source }));
        shell.takeDocumentNotice
            .mockResolvedValueOnce({ notice: { kind: 'save-interrupted', name: 'book copy.pdf' } })
            .mockResolvedValue({});
        installAndroidDocuments();
        const stop = getExternalDocuments()!.subscribe(vi.fn());
        await vi.waitFor(() => expect(notices).toHaveLength(1));
        stop();
        expect(notices[0]).toMatchObject({ kind: 'save-interrupted', name: 'book copy.pdf' });
        expect(notices[0]!.kind === 'save-interrupted' && typeof notices[0]!.retry).toBe('function');
        expect(localStorage.getItem('evb-viewer:android:pending-save-as')).toBeNull();
    });

    it('remembers the document being saved only while the destination picker is open', async () => {
        installAndroidDocuments();
        channel(() => undefined);
        const source = createBrowserDocumentRef('book.pdf', 'saved-source');
        let pendingDuringPicker: string | null = null;
        shell.beginDocument.mockImplementation(async () => {
            pendingDuringPicker = localStorage.getItem('evb-viewer:android:pending-save-as');
            return { id: '' };
        });
        await expect(getExternalDocuments()!.exportPdf!('book copy.pdf', new Blob(['%PDF']), undefined, source)).rejects.toThrow();
        expect(JSON.parse(pendingDuringPicker!)).toEqual({ name: 'book copy.pdf', source });
        expect(localStorage.getItem('evb-viewer:android:pending-save-as')).toBeNull();
    });
});
