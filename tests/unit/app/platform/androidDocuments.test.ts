// @vitest-environment happy-dom
import { PDFDocument } from 'pdf-lib';
import { ref, shallowRef } from 'vue';
import { subscribeBrowserMenuEvent, setBrowserMenuDocumentState } from '@app/platform/browserMenuBar';
import { registerTabsMenuBindings } from '@app/modules/workspace-shell/menu/registerTabsMenuBindings';
import { createWorkspaceExposeFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { observeAndroidEngine, runAndroidEngine } from '@app/platform/android/androidEngine';
import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import {
    androidDownloadsDestination,
    androidDownloadsNewDestination,
    androidSafPublication,
    installAndroidDocuments,
} from '@app/platform/android/androidExternalDocuments';
import { sendDocument, sendDownloadsDocument, blobChunks } from '@app/platform/android/androidDocumentTransport';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { BrowserDocumentStore, browserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import type { TDocumentRef } from '@contracts/documentRef';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { downloadDestination, handleDestination } from '@app/platform/browser/browserPublication';
import { pickSaveTarget } from '@app/platform/browser-api/browserFilePickerAdapter';
import { getManagedDocuments, onDocumentNotice, onPdfSaved, type ISavedPdf, type TDocumentNotice } from '@app/utils/managedDocuments';

const shell = vi.hoisted(() => ({
    onEngineJob: vi.fn<(listener: (event: { route: string }) => void) => Promise<{ remove: ReturnType<typeof vi.fn> }>>(async () => ({
        remove: vi.fn(),
    })),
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
    it('keeps orphan scan-detect records out of PDF recovery while still recovering completed PDFs', async () => {
        const recordJson = new TextEncoder().encode(JSON.stringify({ pageNumber: 1, recommendedOutputMode: 'bw' }));
        const recordBytes = new Uint8Array(16 + recordJson.byteLength);
        const header = new DataView(recordBytes.buffer);
        header.setBigUint64(0, 16n, true);
        header.setBigUint64(8, BigInt(recordBytes.byteLength), true);
        recordBytes.set(recordJson, 16);

        let onJobEvent: ((event: { route: string }) => void) | undefined;
        shell.onEngineJob.mockImplementation(async (listener: (event: { route: string }) => void) => {
            onJobEvent = listener;
            return { remove: vi.fn() };
        });

        // 1. Orphan scan-detect after renderer replacement: must never fetch/relabel as PDF or import as EVB.pdf.
        shell.engineStatus.mockResolvedValue({
            visible: true,
            job: { id: 'detect-job', kind: 'scan-detect', phase: 'complete', size: recordBytes.byteLength },
            report: { pageCount: 1 },
        });
        const fetchMock = vi.fn(async () => new Response(recordBytes));
        vi.stubGlobal('fetch', fetchMock);
        const recovered: Blob[] = [];
        const open = vi.fn(async (output: Blob) => {
            recovered.push(output);
        });
        shell.promptEngine.mockResolvedValueOnce({ action: 'later' }).mockResolvedValueOnce({ action: 'ok' });

        const stop = observeAndroidEngine(open);
        try {
            await vi.waitFor(() => expect(shell.promptEngine).toHaveBeenCalledTimes(1));
            expect(shell.promptEngine).toHaveBeenLastCalledWith('review');
            expect(open).not.toHaveBeenCalled();
            expect(fetchMock).not.toHaveBeenCalled();
            expect(shell.acknowledgeEngine).not.toHaveBeenCalled();

            // User explicitly acknowledges the review prompt: still never opens as PDF, then acknowledges.
            onJobEvent?.({ route: 'job' });
            await vi.waitFor(() => expect(shell.acknowledgeEngine).toHaveBeenCalledWith('detect-job'));
            expect(open).not.toHaveBeenCalled();
            expect(fetchMock).not.toHaveBeenCalled();
        } finally {
            stop();
        }

        // 2. Live scan-detect caller: output must keep binary MIME, never application/pdf.
        channel(() => {});
        shell.submitEngine.mockResolvedValueOnce({ id: 'live-detect' });
        shell.engineStatus.mockResolvedValueOnce({
            visible: true,
            job: { id: 'live-detect', kind: 'scan-detect', phase: 'complete', size: recordBytes.byteLength },
            report: { pageCount: 1 },
        });
        const live = await runAndroidEngine({ kind: 'scan-detect', options: {} }, [new Blob(['%PDF-'])]);
        expect(live.output?.type).toBe('application/octet-stream');
        expect(new Uint8Array(await live.output!.arrayBuffer())).toEqual(recordBytes);

        // 3. Positive control: orphan PDF-producing job still recovers as application/pdf before acknowledge.
        const pdfBytes = new Uint8Array(readFileSync(resolve(process.cwd(), 'tests/fixtures/release/packaged-core-smoke.pdf')));
        shell.engineStatus.mockResolvedValue({
            visible: true,
            job: { id: 'pdf-job', kind: 'images-to-pdf', phase: 'complete', size: pdfBytes.byteLength },
            report: { pageCount: 1 },
        });
        fetchMock.mockReset().mockResolvedValueOnce(new Response(pdfBytes));
        shell.promptEngine.mockClear();
        shell.acknowledgeEngine.mockClear();
        const events: string[] = [];
        const openPdf = vi.fn(async (output: Blob) => {
            events.push(`open:${output.type}:${output.size}`);
            expect(shell.acknowledgeEngine).not.toHaveBeenCalled();
            expect(new Uint8Array(await output.arrayBuffer())).toEqual(pdfBytes);
        });
        shell.acknowledgeEngine.mockImplementation(async (id: string) => {
            events.push(`ack:${id}`);
        });

        const stopPdf = observeAndroidEngine(openPdf);
        try {
            await vi.waitFor(() => expect(shell.acknowledgeEngine).toHaveBeenCalledWith('pdf-job'));
            expect(openPdf).toHaveBeenCalledOnce();
            expect(shell.promptEngine).not.toHaveBeenCalled();
            expect(events).toEqual([`open:application/pdf:${pdfBytes.byteLength}`, 'ack:pdf-job']);
        } finally {
            stopPdf();
        }
    });
    it('preserves the completed native job when OPFS import fails and acknowledges once after durable write', async () => {
        vi.stubGlobal('__EVB_ANDROID_SHELL__', true);
        const pdfBytes = new Uint8Array(readFileSync(resolve(process.cwd(), 'tests/fixtures/release/packaged-core-smoke.pdf')));
        channel(() => {});

        const events: string[] = [];
        let nativeJob: { id: string; kind: string; phase: 'complete'; size: number } | undefined;
        shell.submitEngine.mockImplementation(async ({ kind }: { kind: string }) => {
            nativeJob = { id: 'combine-job', kind, phase: 'complete', size: pdfBytes.byteLength };
            return { id: 'combine-job' };
        });
        shell.engineStatus.mockImplementation(async () => ({
            visible: true,
            ...(nativeJob ? { job: nativeJob, report: { pageCount: 1 } } : {}),
        }));
        shell.acknowledgeEngine.mockImplementation(async (id: string) => {
            events.push(`native-ack:${id}`);
            if (nativeJob?.id === id) {
                nativeJob = undefined;
            }
        });
        vi.stubGlobal('fetch', async (url: string) => {
            expect(url).toBe('/_evb/engine/out/combine-job/output');
            return new Response(pdfBytes);
        });

        let failQuota = true;
        const writtenChunks: Uint8Array<ArrayBuffer>[] = [];
        const opfsRoot = {
            getDirectoryHandle: vi.fn(async () => opfsRoot),
            getFileHandle: vi.fn(async () => ({
                createWritable: vi.fn(async () => {
                    if (failQuota) {
                        events.push('opfs-quota');
                        throw new DOMException('The document store is full', 'QuotaExceededError');
                    }
                    return new WritableStream<Uint8Array>({
                        write(chunk) {
                            writtenChunks.push(new Uint8Array(chunk));
                        },
                        close() {
                            events.push('opfs-write-complete');
                        },
                    });
                }),
            })),
        };
        const originalStorage = navigator.storage;
        Object.defineProperty(navigator, 'storage', {
            configurable: true,
            value: { getDirectory: vi.fn(async () => opfsRoot) },
        });
        try {
            // 1. Failing OPFS write must NOT acknowledge or discard the native job.
            await expect(
                runBrowserEngine({ kind: 'images-to-pdf', options: { names: ['page.png'] } }, [new Blob(['image-bytes'])], {
                    outputPath: 'documents/combined.pdf',
                }),
            ).rejects.toMatchObject({ name: 'QuotaExceededError' });
            expect(events).toEqual(['opfs-quota']);
            expect(shell.acknowledgeEngine).not.toHaveBeenCalled();
            expect(await shell.engineStatus()).toMatchObject({
                visible: true,
                job: { id: 'combine-job', kind: 'images-to-pdf', phase: 'complete', size: pdfBytes.byteLength },
            });

            // 2. Once space is freed, durable OPFS import completes strictly before native acknowledge.
            failQuota = false;
            events.length = 0;
            const result = await runBrowserEngine(
                { kind: 'images-to-pdf', options: { names: ['page.png'] } },
                [new Blob(['image-bytes'])],
                { outputPath: 'documents/combined.pdf' },
            );
            expect(result).toEqual({ report: { pageCount: 1 }, output: null });
            expect(events).toEqual(['opfs-write-complete', 'native-ack:combine-job']);
            expect(shell.acknowledgeEngine).toHaveBeenCalledExactlyOnceWith('combine-job');
            const combined = new Uint8Array(await new Blob(writtenChunks).arrayBuffer());
            expect(combined).toEqual(pdfBytes);
            expect(await shell.engineStatus()).toEqual({ visible: true });
        } finally {
            Object.defineProperty(navigator, 'storage', { configurable: true, value: originalStorage });
        }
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

            // Second save writes a new pending row, replaces the old row, and teaches the caller the new URI.
            const uri2 = 'content://media/external_primary/downloads/78';
            const v2 = new TextEncoder().encode('%PDF-1.7-second-edit');
            await file.truncate(0);
            await file.writeAt(0, v2);
            const w2 = await file.witness(v2.length);
            shell.beginDocument.mockResolvedValueOnce({ id: 'tx-2', uri: uri2 });
            shell.finishDocument.mockResolvedValueOnce({ ok: true, savedUri: uri2, savedName: 'report.pdf', replaced: true });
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
                destination: androidDownloadsDestination(uri2),
            });
            expect(stage2).toHaveBeenCalledExactlyOnceWith(w2, androidDownloadsDestination(uri2));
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
                androidDownloadsDestination(uri2),
                { file, path: 'doc', length: v2.length },
                w2,
                stage3,
            );
            expect(third).toEqual({ status: 'conflict' });
            expect(stage3).not.toHaveBeenCalled();

            // Witness checks delegate to statDocument.
            shell.statDocument.mockResolvedValueOnce({ exists: true, witness: w2, name: 'report.pdf' });
            expect(await androidSafPublication.witness(androidDownloadsDestination(uri2))).toBe(w2);
            shell.statDocument.mockResolvedValueOnce({ exists: false });
            expect(await androidSafPublication.witness(androidDownloadsDestination(uri2))).toBeNull();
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

    it.each(['other first', 'source first'] as const)(
        'writes the interrupted source to the new Save As destination (%s)',
        async (order) => {
            const source = createBrowserDocumentRef('same.pdf', 'first');
            const other = createBrowserDocumentRef('same.pdf', 'second');
            const pending = Promise.withResolvers<void>();
            const written: number[] = [];
            channel((bytes) => written.push(...bytes));
            shell.beginDocument.mockResolvedValue({ id: 'new-picker' });
            shell.finishDocument.mockResolvedValue({ ok: true });
            const workspace = (path: TDocumentRef) =>
                createWorkspaceExposeFixture({
                    getWorkspaceDocumentRefs: () => ({ sourceRef: path, workingCopyRef: path, requiresSaveAsOnFirstSave: false }),
                    handleSaveAs: async () => {
                        await getExternalDocuments()!.exportPdf!(
                            'copy.pdf',
                            await browserDocumentStore.readableBlob(path),
                            undefined,
                            path,
                        );
                        return true;
                    },
                });
            const a = workspace(source);
            const b = workspace(other);
            const activeWorkspace = shallowRef(b);
            const reopened = Promise.withResolvers<void>();
            const open = async (path: TDocumentRef, action?: 'save-as') => {
                reopened.resolve();
                if (action) {
                    expect(path).toBe(source);
                }
                await pending.promise;
                return action === 'save-as' ? a.handleSaveAs() : true;
            };
            const api = createPlatformApiFixture();
            api.documentMenu.onMenuSaveAs = subscribeBrowserMenuEvent('onMenuSaveAs');
            const cleanup = registerTabsMenuBindings(api, {
                isActive: ref(true),
                activeWorkspace,
                activeTabId: ref('b'),
                createTab: vi.fn(),
                handleCloseTab: vi.fn(),
                handleFallbackToolbarOpenFile: vi.fn(),
                openPathInAppropriateTab: open,
                openPathsInAppropriateTab: vi.fn(),
                clearRecentFiles: vi.fn(),
                loadRecentFiles: vi.fn(),
                openNewPane: vi.fn(),
                toggleMaximizedPane: vi.fn(),
                togglePenTabletMode: vi.fn(),
                openNewWhiteboard: vi.fn(),
            });
            const stores = vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({
                durable: { port: createMemoryStorePort(), publication: androidSafPublication },
                memory: { port: createMemoryStorePort(), publication: androidSafPublication },
            });
            for (const [ref, width] of [
                [source, 101],
                [other, 202],
            ] as const) {
                const pdf = await PDFDocument.create();
                pdf.addPage([width, 300]);
                await browserDocumentStore.createStoredDocument('same.pdf', await pdf.save(), {
                    kind: 'source',
                    mimeType: 'application/pdf',
                    ref,
                    memoryFallback: false,
                });
            }
            const working = await browserDocumentStore.cloneAsWorkingCopy(source);
            const savedRef = order === 'other first' ? source : working;
            localStorage.setItem('evb-viewer:android:pending-save-as', JSON.stringify({ name: 'copy.pdf', source: savedRef }));
            shell.takeDocumentNotice.mockResolvedValueOnce({ notice: { kind: 'save-interrupted', name: 'copy.pdf' } });
            installAndroidDocuments();
            const stop = getExternalDocuments()!.subscribe(([path]) => {
                if (path) {
                    void open(path);
                }
            });
            try {
                await vi.waitFor(() => expect(notices).toHaveLength(1));
                const notice = notices[0]!;
                if (notice.kind !== 'save-interrupted' || !notice.retry) {
                    throw new Error('Missing Retry');
                }
                const retry = notice.retry();
                await reopened.promise;
                if (order === 'source first') {
                    activeWorkspace.value = a;
                    pending.resolve();
                }
                setBrowserMenuDocumentState({ hasDocument: true, canSave: true, canSaveAs: true });
                activeWorkspace.value = b;
                pending.resolve();
                await retry;
                await vi.waitFor(() => expect(written.length).toBeGreaterThan(0));
                expect((await PDFDocument.load(new Uint8Array(written))).getPage(0).getWidth()).toBe(101);
                expect(shell.beginDocument).toHaveBeenCalledTimes(1);
            } finally {
                pending.resolve();
                stop();
                cleanup.forEach((fn) => fn());
                await browserDocumentStore.remove(working);
                await browserDocumentStore.remove(source);
                await browserDocumentStore.remove(other);
                stores.mockRestore();
            }
        },
    );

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

    it('keeps the first picker source when a second Save As races it', async () => {
        installAndroidDocuments();
        channel(() => undefined);
        const first = createBrowserDocumentRef('book.pdf', 'first');
        const second = createBrowserDocumentRef('book.pdf', 'second');
        const picker = Promise.withResolvers<{ id: string }>();
        shell.beginDocument.mockReturnValueOnce(picker.promise);
        const save = (source: TDocumentRef) => getExternalDocuments()!.exportPdf!('copy.pdf', new Blob(['%PDF']), undefined, source);
        const pending = save(first);
        try {
            await expect(save(second)).rejects.toThrow();
            expect(JSON.parse(localStorage.getItem('evb-viewer:android:pending-save-as')!)).toEqual({ name: 'copy.pdf', source: first });
        } finally {
            picker.resolve({ id: '' });
            await expect(pending).rejects.toThrow();
        }
    });

    it('records the managed PDF source during Save As so process death can offer Retry', async () => {
        installAndroidDocuments();
        channel(() => undefined);
        const originalLocks = navigator.locks;
        Object.defineProperty(navigator, 'locks', {
            configurable: true,
            value: {
                request: async (_name: string, optionsOrCb: unknown, maybeCb?: (lock: { name: string }) => Promise<unknown>) =>
                    typeof optionsOrCb === 'function' ? optionsOrCb({ name: _name }) : maybeCb?.({ name: _name }),
            },
        });
        const stores = vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({
            durable: { port: createMemoryStorePort(), publication: androidSafPublication },
            memory: { port: createMemoryStorePort(), publication: androidSafPublication },
        });
        const managedRef = createBrowserDocumentRef('notes.pdf', 'managed-00000000-0000-4000-8000-000000000001');
        const created = await browserDocumentStore.createStoredDocument('notes.pdf', new Uint8Array([37, 80, 68, 70]), {
            kind: 'source',
            mimeType: 'application/pdf',
            ref: managedRef,
            memoryFallback: false,
        });
        let pendingDuringPicker: string | null = null;
        shell.beginDocument.mockImplementation(async () => {
            pendingDuringPicker = localStorage.getItem('evb-viewer:android:pending-save-as');
            return { id: '' };
        });
        try {
            await getManagedDocuments()!.exportPdf(created);
            expect(JSON.parse(pendingDuringPicker!)).toEqual({ name: 'notes.pdf', source: created });
            expect(localStorage.getItem('evb-viewer:android:pending-save-as')).toBeNull();
        } finally {
            await browserDocumentStore.remove(created);
            stores.mockRestore();
            Object.defineProperty(navigator, 'locks', { configurable: true, value: originalLocks });
        }
    });

    it('keeps pending Save As across a transient notice read failure and serializes concurrent notice wakes', async () => {
        const source = createBrowserDocumentRef('book.pdf', 'transient-source');
        localStorage.setItem('evb-viewer:android:pending-save-as', JSON.stringify({ name: 'book copy.pdf', source }));
        const inFlight = Promise.withResolvers<{ notice?: { kind: 'save-interrupted'; name: string } }>();
        let concurrentCalls = 0;
        let maxConcurrentCalls = 0;
        let attempt = 0;
        shell.takeDocumentNotice.mockImplementation(async () => {
            concurrentCalls += 1;
            maxConcurrentCalls = Math.max(maxConcurrentCalls, concurrentCalls);
            attempt += 1;
            try {
                if (attempt === 1) {
                    throw new Error('Bridge temporarily unavailable');
                }
                if (attempt === 2) {
                    return await inFlight.promise;
                }
                return {};
            } finally {
                concurrentCalls -= 1;
            }
        });
        installAndroidDocuments();
        const stop = getExternalDocuments()!.subscribe(vi.fn());
        try {
            await vi.waitFor(() => expect(attempt).toBe(1));
            // Transient failure must not discard the saved source before the notice arrives.
            expect(localStorage.getItem('evb-viewer:android:pending-save-as')).not.toBeNull();

            // Two rapid wakes must serialize takeDocumentNotice rather than racing concurrently.
            window.dispatchEvent(new Event('evb-document-intent'));
            window.dispatchEvent(new Event('evb-document-intent'));
            await vi.waitFor(() => expect(attempt).toBe(2));
            expect(maxConcurrentCalls).toBe(1);

            inFlight.resolve({ notice: { kind: 'save-interrupted', name: 'book copy.pdf' } });
            await vi.waitFor(() => expect(notices).toHaveLength(1));
            expect(notices[0]).toMatchObject({ kind: 'save-interrupted', name: 'book copy.pdf' });
            expect(notices[0]!.kind === 'save-interrupted' && typeof notices[0]!.retry).toBe('function');
            expect(localStorage.getItem('evb-viewer:android:pending-save-as')).toBeNull();
        } finally {
            stop();
        }
    });

    it('deduplicates concurrent taps on openSupported for mixed shares so the single-use stream is fetched once', async () => {
        shell.takeDocumentIntent
            .mockResolvedValueOnce({ files: [intentFile('a', 'photo.heic', 'image/heic'), intentFile('b', 'photo.png', 'image/png')] })
            .mockResolvedValue({ files: [] });
        let fetchCount = 0;
        const gate = Promise.withResolvers<Response>();
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => {
                fetchCount += 1;
                return fetchCount === 1 ? gate.promise : new Response(null, { status: 404 });
            }),
        );
        const ref = createBrowserDocumentRef('photo.png');
        const create = vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(ref);
        installAndroidDocuments();
        const receive = vi.fn();
        const stop = getExternalDocuments()!.subscribe(receive);
        try {
            await vi.waitFor(() => expect(notices).toHaveLength(1));
            const notice = notices[0]!;
            if (notice.kind !== 'unsupported' || !notice.openSupported) {
                throw new Error('Expected openSupported callback');
            }
            const first = notice.openSupported();
            const second = notice.openSupported();
            gate.resolve(new Response(new Uint8Array([1, 2, 3])));
            await Promise.all([first, second]);
            expect(fetchCount).toBe(1);
            expect(receive).toHaveBeenCalledExactlyOnceWith([ref]);
        } finally {
            stop();
            create.mockRestore();
            vi.unstubAllGlobals();
        }
    });

    it('aborts after beginDocument without staging beforeWrite and aborts stalled frames immediately', async () => {
        const beginSave = Promise.withResolvers<{ id: string }>();
        shell.beginDocument.mockReturnValueOnce(beginSave.promise);
        shell.finishDocument.mockResolvedValue({ ok: true });
        channel(() => undefined);

        const controller1 = new AbortController();
        const beforeWrite1 = vi.fn();
        const savePromise = sendDocument(
            'save',
            'doc.pdf',
            'application/pdf',
            4,
            blobChunks(new Blob(['%PDF'])),
            controller1.signal,
            beforeWrite1,
        );
        controller1.abort();
        beginSave.resolve({ id: 'late-save' });
        await expect(savePromise).rejects.toMatchObject({ name: 'AbortError' });
        expect(beforeWrite1).not.toHaveBeenCalled();
        expect(shell.finishDocument).toHaveBeenCalledWith({ id: 'late-save', abort: true });

        // Same for sendDownloadsDocument when aborted during beginDocument.
        const beginDownloads = Promise.withResolvers<{ id: string; uri: string }>();
        shell.beginDocument.mockReturnValueOnce(beginDownloads.promise);
        const controller2 = new AbortController();
        const beforeWrite2 = vi.fn();
        const downloadsPromise = sendDownloadsDocument('doc.pdf', 'application/pdf', 4, blobChunks(new Blob(['%PDF'])), {
            signal: controller2.signal,
            beforeWrite: beforeWrite2,
        });
        controller2.abort();
        beginDownloads.resolve({ id: 'late-dl', uri: 'content://media/external_primary/downloads/99' });
        await expect(downloadsPromise).rejects.toMatchObject({ name: 'AbortError' });
        expect(beforeWrite2).not.toHaveBeenCalled();
        expect(shell.finishDocument).toHaveBeenCalledWith({ id: 'late-dl', abort: true });

        // Stalled writeFrame must abort immediately when signal fires instead of waiting 30s.
        const stalledPort = Object.assign(new EventTarget(), {
            postMessage: vi.fn(),
        });
        window.EvbDocumentOutput = stalledPort;
        shell.beginDocument.mockResolvedValueOnce({ id: 'stalled-share' });
        const controller3 = new AbortController();
        const sharePromise = sendDocument('share', 'doc.pdf', 'application/pdf', 4, blobChunks(new Blob(['%PDF'])), controller3.signal);
        await vi.waitFor(() => expect(stalledPort.postMessage).toHaveBeenCalledOnce());
        controller3.abort();
        await expect(sharePromise).rejects.toMatchObject({ name: 'AbortError' });
        expect(shell.finishDocument).toHaveBeenCalledWith({ id: 'stalled-share', abort: true });
    });

    it('persists Android share/open-with image imports as unsaved while leaving intent PDFs and SAF picker images clean', async () => {
        shell.takeDocumentIntent
            .mockResolvedValueOnce({
                files: [intentFile('i1', 'shared.jpg', 'image/jpeg'), intentFile('i2', 'shared.pdf', 'application/pdf')],
            })
            .mockResolvedValue({ files: [] });
        shell.pickDocuments.mockResolvedValueOnce({ files: [intentFile('s1', 'picked.jpg', 'image/jpeg')] });
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new Uint8Array([0xff, 0xd8, 0xff]))),
        );
        const createSpy = vi
            .spyOn(browserDocumentStore, 'createStoredDocument')
            .mockImplementation(async (name) => createBrowserDocumentRef(name));
        installAndroidDocuments();
        const received: TDocumentRef[][] = [];
        const stop = getExternalDocuments()!.subscribe((refs) => received.push(refs));
        try {
            await vi.waitFor(() => expect(received).toHaveLength(1));
            expect(createSpy).toHaveBeenNthCalledWith(1, 'shared.jpg', expect.anything(), expect.objectContaining({ unsaved: true }));
            expect(createSpy).toHaveBeenNthCalledWith(2, 'shared.pdf', expect.anything(), expect.objectContaining({ unsaved: false }));

            await getExternalDocuments()!.pickSources('image/*');
            expect(createSpy).toHaveBeenNthCalledWith(3, 'picked.jpg', expect.anything(), expect.objectContaining({ unsaved: false }));
        } finally {
            stop();
            createSpy.mockRestore();
            vi.unstubAllGlobals();
        }
    });
});
