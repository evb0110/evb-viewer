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
import { saveWorkingBytesToSourceStructured } from '@app/platform/browser-api/browserSaveTargets';
import { localPdfSaveKey, markSearchablePdf, pdfCopyName } from '@app/utils/managedDocuments';

const shell = vi.hoisted(() => ({
    beginDocument: vi.fn<() => Promise<{ id: string; uri?: string; conflict?: boolean }>>(async () => ({ id: '' })),
    finishDocument: vi.fn<(options: { id: string; abort: boolean }) => Promise<{ ok: boolean; savedUri?: string; savedName?: string }>>(
        async () => ({ ok: true }),
    ),
    statDocument: vi.fn<() => Promise<{ exists: boolean; witness?: string; name?: string }>>(async () => ({ exists: false })),
}));
vi.mock('@app/platform/android/bridge', () => ({ evbShell: shell }));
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
    it('routes SAF dismissal through cancellation without discarding the draft', async () => {
        const ref = await store.createStoredDocument('Scan.pdf', bytes('%PDF-plain'), { kind: 'source', mimeType: 'application/pdf' });
        const working = await store.cloneAsWorkingCopy(ref);
        await edit(working, '%PDF-edited');
        window.EvbDocumentOutput = Object.assign(new EventTarget(), { postMessage: vi.fn() });
        try {
            await expect(getExternalDocuments()!.exportPdf!('Scan – copy.pdf', new Blob(['%PDF-edited']))).rejects.toMatchObject({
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
        expect(localPdfSaveKey(ref, working)).toBeUndefined();
        expect(pdfCopyName('Scan.pdf', working)).toBe('Scan – OCR.pdf');
        await store.retainRevisions(working, [initial, ocr.token]);
        await store.restoreRevision(working, initial, ocr.token);
        expect(pdfCopyName('Scan.pdf', working)).toBe('Scan – copy.pdf');
        await store.restoreRevision(working, ocr.token, initial);
        expect(pdfCopyName('Scan.pdf', working)).toBe('Scan – OCR.pdf');
        await store.release(working);
        expect(pdfCopyName('Scan.pdf', working)).toBe('Scan – copy.pdf');
        await store.requireEntry(working);
        expect(pdfCopyName('Scan.pdf', working)).toBe('Scan – OCR.pdf');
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
    it('suggests compact OEM-safe SAF copy names that preserve OCR and copy suffixes', async () => {
        const ref = (await importManagedPdf('Book.pdf', stream())).ref;
        expect(pdfCopyName('Book.pdf', ref)).toBe('Book – copy.pdf');
        markSearchablePdf(ref, true);
        expect(pdfCopyName('Book – OCR (1).pdf', ref)).toBe('Book – OCR.pdf');
        expect(localPdfSaveKey(null, ref)).toBeUndefined();
        const longCleaned = pdfCopyName('000123_scanned_reference_volume_with_a_very_long_filename-collection — cleaned.pdf', ref);
        expect(longCleaned.endsWith(' – OCR.pdf')).toBe(true);
        expect(longCleaned.replace(/\.pdf$/u, '').length).toBeLessThanOrEqual(48);
        markSearchablePdf(ref, false);
    });
    it('saves an unmanaged PDF directly to Downloads/EVB Viewer and propagates replaced URIs across repeat saves and Recent reopens', async () => {
        const uris = [
            'content://media/external_primary/downloads/91',
            'content://media/external_primary/downloads/92',
            'content://media/external_primary/downloads/93',
        ];
        const storedBytes = new Map<string, Uint8Array>();
        const port = Object.assign(new EventTarget(), {
            postMessage(data: ArrayBuffer) {
                const frame = new Uint8Array(data);
                const sep = frame.indexOf(10);
                const key = new TextDecoder().decode(frame.subarray(0, sep));
                const id = key.split(':')[0]!;
                const prev = storedBytes.get(id) ?? new Uint8Array(0);
                const chunk = frame.subarray(sep + 1);
                const next = new Uint8Array(prev.length + chunk.length);
                next.set(prev);
                next.set(chunk, prev.length);
                storedBytes.set(id, next);
                port.dispatchEvent(new MessageEvent('message', { data: key }));
            },
        });
        window.EvbDocumentOutput = port;
        try {
            let tx = 0;
            const txUris = new Map<string, string>();
            shell.beginDocument.mockImplementation(async () => {
                const uri = uris[tx]!;
                const id = `tx-${++tx}`;
                txUris.set(id, uri);
                return { id, uri };
            });
            shell.finishDocument.mockImplementation(async ({ id }: { id: string }) => ({
                ok: true,
                savedUri: txUris.get(id)!,
                savedName: 'Scan.pdf',
            }));

            const sourceRef = await store.createStoredDocument('Scan.pdf', bytes('%PDF-v0'), {
                kind: 'source',
                mimeType: 'application/pdf',
            });
            const working = await store.cloneAsWorkingCopy(sourceRef);
            await edit(working, '%PDF-v1');
            expect(await save(working)).toMatchObject({ ok: true });
            expect(shell.beginDocument).toHaveBeenLastCalledWith(expect.objectContaining({ purpose: 'save-downloads', name: 'Scan.pdf' }));
            expect((shell.beginDocument.mock.lastCall as unknown[])[0]).not.toHaveProperty('targetUri');

            // Second edit targets uri[0] with baseline witness guard and adopts replacement uri[1].
            const v1Witness = (await store.documentOf(working))?.state().baseline;
            await edit(working, '%PDF-v2');
            expect(await save(working)).toMatchObject({ ok: true });
            expect(shell.beginDocument).toHaveBeenLastCalledWith(
                expect.objectContaining({
                    purpose: 'save-downloads',
                    targetUri: uris[0],
                    expectedWitness: v1Witness,
                }),
            );
            expect((await store.documentOf(working))?.state().destination).toBe(`android-downloads:${uris[1]}`);

            // Reopening the source (Recent Files) inherits the replacement URI uri[1] and targets it on the next save.
            await store.remove(working);
            const reopened = await store.cloneAsWorkingCopy(sourceRef);
            expect((await store.documentOf(reopened))?.state().destination).toBe(`android-downloads:${uris[1]}`);
            const v2Witness = (await store.documentOf(reopened))?.state().baseline;
            await edit(reopened, '%PDF-v3');
            expect(await save(reopened)).toMatchObject({ ok: true });
            expect(shell.beginDocument).toHaveBeenLastCalledWith(
                expect.objectContaining({
                    purpose: 'save-downloads',
                    targetUri: uris[1],
                    expectedWitness: v2Witness,
                }),
            );
            expect((await store.documentOf(reopened))?.state().destination).toBe(`android-downloads:${uris[2]}`);

            // Midstream failure before publish leaves the previous URI as destination and lets recovery retry against it.
            const v3Witness = (await store.documentOf(reopened))?.state().baseline;
            const pendingUri = 'content://media/external_primary/downloads/94';
            const recoveredUri = 'content://media/external_primary/downloads/95';
            shell.beginDocument.mockResolvedValueOnce({ id: 'tx-kill', uri: pendingUri });
            shell.finishDocument.mockRejectedValueOnce(new Error('Process terminated midstream'));
            shell.finishDocument.mockResolvedValueOnce({ ok: true });
            await edit(reopened, '%PDF-v4');
            expect(await save(reopened)).toMatchObject({ ok: false });
            // Pending row is unpublished so statDocument reports exists=false during next Save's settlement.
            shell.statDocument.mockResolvedValueOnce({ exists: false });
            shell.beginDocument.mockResolvedValueOnce({ id: 'tx-retry', uri: recoveredUri });
            shell.finishDocument.mockResolvedValueOnce({ ok: true, savedUri: recoveredUri, savedName: 'Scan.pdf' });
            expect(await save(reopened)).toMatchObject({ ok: true });
            expect(shell.beginDocument).toHaveBeenLastCalledWith(
                expect.objectContaining({
                    purpose: 'save-downloads',
                    targetUri: uris[2],
                    expectedWitness: v3Witness,
                }),
            );
            expect((await store.documentOf(reopened))?.state().destination).toBe(`android-downloads:${recoveredUri}`);
        } finally {
            Reflect.deleteProperty(window, 'EvbDocumentOutput');
        }
    });
});
