// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { browserDocumentStore as store, browserDocumentLockName } from '@app/platform/browser/browserDocumentRepository';
import { collectOrInspectBrowserDocuments } from '@app/platform/browser/browserRecentSourceRoots';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { getExternalDocuments } from '@app/platform/browser/externalDocuments';
import { installAndroidDocuments } from '@app/platform/android/androidExternalDocuments';
import { importManagedPdf, listManagedPdfs, removeManagedPdf } from '@app/platform/android/androidManagedPdfs';
import { FakeIndexedDbFactory, FakeLockManager } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentStore } from '@document-store/documentDirectory';
import { browserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { saveWorkingBytesToSource, saveWorkingBytesToSourceStructured } from '@app/platform/browser-api/browserSaveTargets';
import { localPdfSaveKey, markSearchablePdf, pdfCopyName } from '@app/utils/managedDocuments';

vi.mock('@app/platform/android/bridge', () => ({ evbShell: { beginDocument: async () => ({ id: '' }) } }));
const bytes = (text: string) => new TextEncoder().encode(text);
const stream = () =>
    new ReadableStream<Uint8Array>({
        start(controller) {
            controller.enqueue(bytes('%PDF-original'));
            controller.close();
        },
    });
async function edit(working: TDocumentRef, text: string) {
    await store.write(working, bytes(text), { expectedDocumentRevisionToken: (await store.getDocumentRevision(working)).token });
}
async function save(working: TDocumentRef) {
    return saveWorkingBytesToSourceStructured(working, { expectedDocumentRevisionToken: (await store.getDocumentRevision(working)).token });
}
describe('Android managed PDF publication', () => {
    let durable: IDocumentStore;
    beforeEach(() => {
        vi.stubGlobal('navigator', { locks: new FakeLockManager() });
        vi.stubGlobal('indexedDB', new FakeIndexedDbFactory());
        installAndroidDocuments();
        const port = createMemoryStorePort();
        const publication = getExternalDocuments()!.publicationForStore!(port);
        durable = { port, publication };
        vi.spyOn(store, 'stores').mockResolvedValue({ durable, memory: { port: createMemoryStorePort(), publication } });
    });
    afterEach(async () => {
        for (const e of store.openEntries()) {
            await store.release(e.ref);
        }
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        localStorage.clear();
    });
    it('cancels the provider stream when the library cannot even be listed', async () => {
        const cancel = vi.fn();
        const source = new ReadableStream<Uint8Array>({ cancel });
        vi.spyOn(durable.port, 'list').mockRejectedValueOnce(new Error('storage unavailable'));
        await expect(importManagedPdf('Book.pdf', source)).rejects.toThrow('storage unavailable');
        expect(cancel).toHaveBeenCalledTimes(1);
    });
    it('keeps one source through repeated saves, release, MRU clearing and collection, without a native picker', async () => {
        const source = await importManagedPdf('Book.pdf', stream());
        const twin = await importManagedPdf('Book.pdf', stream());
        expect(twin.name).toBe('Book (2).pdf');
        const work = await store.cloneAsWorkingCopy(source.ref);
        expect(localPdfSaveKey(source.ref, work)).toBe('localPdf.saveManaged');
        await store.release(source.ref);
        for (const text of ['%PDF-edit-one', '%PDF-searchable-edit-two']) {
            await edit(work, text);
            expect(await save(work)).toMatchObject({ ok: true });
            await store.release(source.ref);
            expect(await store.read(source.ref)).toEqual(bytes(text));
        }
        await expect(removeManagedPdf(source.ref)).rejects.toMatchObject({ name: 'InvalidStateError' });
        await store.remove(work);
        await store.remove(source.ref);
        await store.clearRecentFiles();
        await collectOrInspectBrowserDocuments(durable, new Set(), browserDocumentLockName, () => []);
        expect(await listManagedPdfs()).toContainEqual({ ...source, size: bytes('%PDF-searchable-edit-two').length });
        expect(await store.read(source.ref)).toEqual(bytes('%PDF-searchable-edit-two'));
        await removeManagedPdf(source.ref);
        expect(await listManagedPdfs()).toEqual([twin]);
    });
    it('checks even a first Save against the baseline of that fork', async () => {
        const { ref } = await importManagedPdf('Study.pdf', stream());
        const a = await store.cloneAsWorkingCopy(ref);
        const b = await store.cloneAsWorkingCopy(ref);
        await edit(b, '%PDF-B');
        await edit(a, '%PDF-A');
        expect(await save(a)).toMatchObject({ ok: true });
        expect(await save(b)).toMatchObject({ ok: false, reason: 'original-changed' });
        expect(await store.read(ref)).toEqual(bytes('%PDF-A'));
        expect(await store.read(b)).toEqual(bytes('%PDF-B'));
    });
    it('keeps the prior source and recoverable edit on a failed atomic publish; retry survives reopening', async () => {
        const { ref } = await importManagedPdf('Book.pdf', stream());
        const work = await store.cloneAsWorkingCopy(ref);
        await edit(work, '%PDF-changed');
        const write = durable.port.writeAtomic.bind(durable.port);
        const fail = vi.spyOn(durable.port, 'writeAtomic').mockImplementation(async (path, data) => {
            if (path.startsWith('documents/' + browserDocumentRefId(ref) + '/')) {
                throw new DOMException('full', 'QuotaExceededError');
            }
            return write(path, data);
        });
        expect(await save(work)).toMatchObject({ ok: false });
        fail.mockRestore();
        await store.release(work);
        await store.release(ref);
        expect(await store.read(ref)).toEqual(bytes('%PDF-original'));
        expect(await store.read(work)).toEqual(bytes('%PDF-changed'));
        expect((await store.documentOf(work))?.state().dirty).toBe(true);
        expect(await save(work)).toMatchObject({ ok: true });
        expect(await store.read(ref)).toEqual(bytes('%PDF-changed'));
    });
    it('discards abandoned private revision bytes before a shorter retry', async () => {
        const { ref } = await importManagedPdf('Book.pdf', stream());
        const work = await store.cloneAsWorkingCopy(ref);
        await edit(work, '%PDF-a-much-longer-first-attempt');
        const write = durable.port.writeAtomic.bind(durable.port);
        const fail = vi.spyOn(durable.port, 'writeAtomic').mockImplementation(async (path, data) => {
            if (path.startsWith('documents/' + browserDocumentRefId(ref) + '/')) {
                throw new DOMException('full', 'QuotaExceededError');
            }
            return write(path, data);
        });
        expect(await save(work)).toMatchObject({ ok: false });
        fail.mockRestore();
        await edit(work, '%PDF-short');
        expect(await save(work)).toMatchObject({ ok: true });
        expect(await store.read(ref)).toEqual(bytes('%PDF-short'));
    });
    it('routes SAF dismissal through both cancellation contracts without discarding the draft', async () => {
        const ref = await store.createStoredDocument('Scan.pdf', bytes('%PDF-plain'), { kind: 'source', mimeType: 'application/pdf' });
        const working = await store.cloneAsWorkingCopy(ref);
        await edit(working, '%PDF-edited');
        window.EvbDocumentOutput = Object.assign(new EventTarget(), { postMessage: vi.fn() });
        try {
            expect(await save(working)).toMatchObject({ ok: false, reason: 'user-canceled', externalWriteCommitted: false });
            const expectedDocumentRevisionToken = (await store.getDocumentRevision(working)).token;
            await expect(saveWorkingBytesToSource(working, { expectedDocumentRevisionToken })).rejects.toMatchObject({
                name: 'AbortError',
            });
            expect(await store.read(working)).toEqual(bytes('%PDF-edited'));
            expect((await store.documentOf(working))?.state().dirty).toBe(true);
            expect(await store.read(ref)).toEqual(bytes('%PDF-plain'));
        } finally {
            Reflect.deleteProperty(window, 'EvbDocumentOutput');
        }
    });
    it('tracks a committed OCR append through Undo, Redo and crash recovery, not through filenames', async () => {
        const ref = await store.createStoredDocument('Scan.pdf', bytes('%PDF-plain'), { kind: 'source', mimeType: 'application/pdf' });
        const working = await store.cloneAsWorkingCopy(ref);
        const initial = (await store.getDocumentRevision(working)).token;
        await store.retainRevisions(working, [initial]);
        const layer = bytes('text-layer');
        const lease = await store.stageAppend(working, initial, async (file, base) => {
            await file.writeAt(base, layer);
            return base + layer.length;
        });
        expect(lease).not.toBeNull();
        const ocr = await store.commitAppend(working, initial, lease!, { ocrApplied: true });
        expect(localPdfSaveKey(ref, working)).toBe('localPdf.saveSearchable');
        await store.retainRevisions(working, [initial, ocr.token]);
        await store.restoreRevision(working, initial, ocr.token);
        expect(localPdfSaveKey(ref, working)).toBe('localPdf.saveCopy');
        await store.restoreRevision(working, ocr.token, initial);
        expect(localPdfSaveKey(ref, working)).toBe('localPdf.saveSearchable');
        await store.release(working);
        expect(localPdfSaveKey(ref, working)).toBe('localPdf.saveCopy');
        await store.requireEntry(working);
        expect(localPdfSaveKey(ref, working)).toBe('localPdf.saveSearchable');
    });
    it('settles a lost acknowledgement from the newly opened worker, without reentering the repository', async () => {
        const { ref } = await importManagedPdf('Lost.pdf', stream());
        const work = await store.cloneAsWorkingCopy(ref);
        await edit(work, '%PDF-published');
        const write = durable.port.writeAtomic.bind(durable.port);
        let committed = false;
        const fail = vi.spyOn(durable.port, 'writeAtomic').mockImplementation(async (path, data) => {
            if (committed && path.startsWith('documents/' + browserDocumentRefId(work) + '/')) {
                throw new Error('worker stopped');
            }
            await write(path, data);
            if (path.startsWith('documents/' + browserDocumentRefId(ref) + '/')) {
                committed = true;
            }
        });
        expect(await save(work)).toMatchObject({ ok: true, workingCopyRefreshed: false });
        fail.mockRestore();
        await store.release(work);
        await store.release(ref);
        const unavailable = vi.spyOn(store, 'requireEntry').mockRejectedValue(new Error('store reopening'));
        const { openDocument } = await import('@document-store/documentDirectory');
        const rebound = await openDocument(durable, browserDocumentRefId(work));
        expect(rebound.state().dirty).toBe(false);
        await rebound.close();
        expect(unavailable).not.toHaveBeenCalled();
        unavailable.mockRestore();
        expect(await store.read(ref)).toEqual(bytes('%PDF-published'));
    });
    it('suggests independent names for shared OCR and ordinary saves', async () => {
        const ref = (await importManagedPdf('Book.pdf', stream())).ref;
        expect(pdfCopyName('Book.pdf', ref)).toBe('Book – copy.pdf');
        markSearchablePdf(ref, true);
        expect(pdfCopyName('Book – OCR (1).pdf', ref)).toBe('Book – OCR.pdf');
        expect(localPdfSaveKey(null, ref)).toBe('localPdf.saveSearchable');
        markSearchablePdf(ref, false);
    });
});
