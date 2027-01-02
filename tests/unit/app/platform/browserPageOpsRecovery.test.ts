import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterEach, expect, it, onTestFinished, vi } from 'vitest';
import type * as TBrowserDocumentStore from '@app/platform/browserDocumentStore';
import { BrowserDocumentStore } from '@app/platform/browserDocumentStore';
import { browserPublication } from '@app/platform/browser/browserPublication';
import { openDocument } from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import {
    getBrowserProtectedSignedOriginal,
    resetInMemoryBrowserProtectedSignedOriginalsForTests,
} from '@app/platform/browser/browserSignedOriginalProtection';
import { savePdfAsFromWorkingCopy, saveWorkingBytesToSource } from '@app/platform/browser-api/browserSaveTargets';
import { createBrowserPageOpsCapability } from '@app/platform/browser-api/createBrowserPageOpsCapability';
import { createFileSystemFileHandle, MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';

const state = vi.hoisted(() => ({
    store: null as BrowserDocumentStore | null,
    engine: vi.fn(),
}));
vi.mock('@app/platform/browserDocumentStore', async (original) => ({
    ...(await original<typeof TBrowserDocumentStore>()),
    get browserDocumentStore() {
        if (!state.store) {
            throw new Error('Missing test store');
        }
        return state.store;
    },
}));
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: (...args: unknown[]) => state.engine(...args),
}));

afterEach(() => {
    resetInMemoryBrowserProtectedSignedOriginalsForTests();
    vi.unstubAllGlobals();
    vi.clearAllMocks();
});

it.each([false, true])('browser recovery keeps the source and rolls back a refused retry: %s', async (refuseRetry) => {
    vi.stubGlobal('window', { localStorage: new MemoryStorage() });
    vi.stubGlobal('document', { cookie: '' });
    const store = (state.store = new BrowserDocumentStore());
    const fixtures = resolve('native/pdf-page-ops/tests/fixtures/damaged-recovery');
    const original = new Uint8Array(await readFile(resolve(fixtures, 'object-identity.pdf')));
    const healthy = new Uint8Array(await readFile(resolve(fixtures, 'healthy.pdf')));
    const ref = await store.createStoredDocument('damaged.pdf', original, {
        mimeType: 'application/pdf',
        kind: 'working',
        saveKind: 'pdf',
    });
    onTestFinished(() => store.release(ref));
    const before = await store.getDocumentRevision(ref);
    const deleteCalls: unknown[] = [];
    const conformanceCalls: unknown[] = [];
    state.engine.mockImplementation(async (job: { kind?: string; options?: { operation?: string } }, inputs: readonly Blob[]) => {
        if (job?.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
            conformanceCalls.push(job);
            return {
                output: null,
                report: { pageCount: 0, bytes: 0, appended: false, data: { isSigned: false } },
            };
        }
        deleteCalls.push(job);
        const bytes = new Uint8Array(await inputs[0]!.arrayBuffer());
        if (new TextDecoder().decode(bytes).includes('99 0 obj') || refuseRetry) {
            throw Object.assign(new Error('PDF object 7 0 is not at its xref offset'), { code: 'corrupt-xref' });
        }
        const pdf = await PDFDocument.load(bytes);
        pdf.removePage(0);
        const data = await pdf.save();
        return {
            output: new Blob([data as Uint8Array<ArrayBuffer>], { type: 'application/pdf' }),
            report: { pageCount: 1, bytes: data.byteLength, appended: false, data: null },
        };
    });
    const repairWorkingCopy = vi.fn(async () => {
        await store.write(ref, healthy, { expectedDocumentRevisionToken: (await store.getDocumentRevision(ref)).token });
        return true;
    });
    const unused = async () => {
        throw new Error('Unexpected picker');
    };
    const api = createBrowserPageOpsCapability({
        clearSearchCaches: () => {},
        openInputAccept: '.pdf',
        pickFiles: unused,
        buildOpenPdfPickerTypes: () => [],
        createCombinedPdfFromPaths: unused,
        pickSaveTarget: unused,
        saveBytesToPickerOrDownload: unused,
        writeBytesToHandle: unused,
        repairWorkingCopy,
    });
    const pending = api.delete(ref, [1], 2, { expectedDocumentRevisionToken: before.token });
    if (refuseRetry) {
        await expect(pending).rejects.toThrow('not at its xref offset');
        expect((await store.getDocumentRevision(ref)).token).toBe(before.token);
        expect(await store.read(ref)).toEqual(original);
        await store.write(ref, healthy, { expectedDocumentRevisionToken: before.token });
        expect((await PDFDocument.load(await store.read(ref))).getPageCount()).toBe(2);
    } else {
        await expect(pending).resolves.toMatchObject({ success: true, pageCount: 1 });
        expect((await PDFDocument.load(await store.read(ref))).getPageCount()).toBe(1);
    }
    expect(deleteCalls).toHaveLength(2);
    expect(conformanceCalls).toHaveLength(1);
    expect(repairWorkingCopy).toHaveBeenCalledTimes(1);
    expect(original).toEqual(new Uint8Array(await readFile(resolve(fixtures, 'object-identity.pdf'))));
});

it('rejects rotate on an externally replaced handle-backed PDF without committing foreign revision 1:s', async () => {
    vi.stubGlobal('window', { localStorage: new MemoryStorage() });
    vi.stubGlobal('document', { cookie: '' });
    const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'browser-pageops-foreign-'));
    onTestFinished(() => rm(root, { recursive: true, force: true }));
    const store = (state.store = new BrowserDocumentStore());
    const docStore = { port: createNodeStorePort(root), publication: browserPublication };
    vi.spyOn(store, 'stores').mockResolvedValue({ durable: docStore, memory: docStore });

    const pdfDocA = await PDFDocument.create();
    pdfDocA.addPage([200, 300]);
    const pdfA = new Uint8Array(await pdfDocA.save());
    const pdfDocB = await PDFDocument.create();
    pdfDocB.addPage([400, 500]);
    pdfDocB.addPage([400, 500]);
    const pdfB = new Uint8Array(await pdfDocB.save());

    const disk = { bytes: pdfA, lastModified: 100 };
    const handle = createFileSystemFileHandle({
        name: 'handle-rotate.pdf',
        getFile: async () => new File([disk.bytes], 'handle-rotate.pdf', { type: 'application/pdf', lastModified: disk.lastModified }),
    });
    const sourceRef = await store.registerFile(
        new File([disk.bytes], 'handle-rotate.pdf', { type: 'application/pdf', lastModified: disk.lastModified }),
        {
            saveKind: 'pdf',
            saveHandle: handle,
        },
    );
    const workingRef = await store.cloneAsWorkingCopy(sourceRef);
    onTestFinished(() => store.release(workingRef));
    const entry = await store.requireEntry(workingRef);
    const docId = entry.doc!.id;
    const before = await store.getDocumentRevision(workingRef);

    // Replace the picked file externally before any private bytes exist.
    disk.bytes = pdfB;
    disk.lastModified = 200;

    const unused = async () => {
        throw new Error('Unexpected picker');
    };
    const api = createBrowserPageOpsCapability({
        clearSearchCaches: () => {},
        openInputAccept: '.pdf',
        pickFiles: unused,
        buildOpenPdfPickerTypes: () => [],
        createCombinedPdfFromPaths: unused,
        pickSaveTarget: unused,
        saveBytesToPickerOrDownload: unused,
        writeBytesToHandle: unused,
        repairWorkingCopy: async () => false,
    });

    await expect(api.rotate(workingRef, [1], 1, 90, { expectedDocumentRevisionToken: before.token })).rejects.toMatchObject({
        name: 'BrowserDocumentSourceChangedError',
    });

    expect(entry.doc!.state().current).toBeNull();
    expect((await store.getDocumentRevision(workingRef)).token).toBe(before.token);

    // Recovery/reload must not see replacement PDF B materialized as revision 1:s.
    await entry.doc!.close();
    const reopened = await openDocument(docStore, docId);
    expect(reopened.state().current).toBeNull();
    await reopened.close();
});

it('surfaces page-structure disabledActions and damagedAttachments as losses on delete and extract', async () => {
    vi.stubGlobal('window', { localStorage: new MemoryStorage() });
    vi.stubGlobal('document', { cookie: '' });
    const store = (state.store = new BrowserDocumentStore());
    const sourcePdf = await PDFDocument.create();
    sourcePdf.addPage([200, 300]);
    sourcePdf.addPage([200, 300]);
    const sourceBytes = new Uint8Array(await sourcePdf.save());
    const singlePagePdf = await PDFDocument.create();
    singlePagePdf.addPage([200, 300]);
    const singleBytes = new Uint8Array(await singlePagePdf.save());
    const ref = await store.createStoredDocument('signed.pdf', sourceBytes, {
        mimeType: 'application/pdf',
        kind: 'working',
        saveKind: 'pdf',
    });
    onTestFinished(() => store.release(ref));

    const engineData = {
        damagedAttachments: [2],
        disabledActions: [{ action: 'signature' }, { action: 'script' }, { action: 'signature' }, { action: 'unknown' }],
    };
    state.engine.mockResolvedValueOnce({
        output: new Blob([singleBytes], { type: 'application/pdf' }),
        report: { pageCount: 1, bytes: singleBytes.byteLength, appended: false, data: engineData },
    });
    state.engine.mockResolvedValueOnce({
        output: null,
        report: { pageCount: 0, bytes: 0, appended: false, data: { isSigned: false } },
    });
    state.engine.mockResolvedValueOnce({
        output: new Blob([singleBytes], { type: 'application/pdf' }),
        report: { pageCount: 1, bytes: singleBytes.byteLength, appended: false, data: engineData },
    });

    const unused = async () => {
        throw new Error('Unexpected picker');
    };
    const api = createBrowserPageOpsCapability({
        clearSearchCaches: () => {},
        openInputAccept: '.pdf',
        pickFiles: unused,
        buildOpenPdfPickerTypes: () => [],
        createCombinedPdfFromPaths: unused,
        pickSaveTarget: async ({ suggestedName }) => ({ canceled: false, fileName: suggestedName, handle: null }),
        saveBytesToPickerOrDownload: async (_bytes, { suggestedName }) => ({ canceled: false, fileName: suggestedName, handle: null }),
        writeBytesToHandle: unused,
        repairWorkingCopy: async () => false,
    });

    const extracted = await api.extract(ref, [1]);
    expect(extracted).toMatchObject({
        success: true,
        losses: ['pageOps.attachmentsDamaged', 'pageOps.rewrittenSignatures', 'pageOps.scriptDisabled'],
    });
    const extractedPath = extracted.destPath;
    if (extractedPath) {
        onTestFinished(() => store.release(extractedPath));
    }

    const before = await store.getDocumentRevision(ref);
    const deleted = await api.delete(ref, [1], 2, { expectedDocumentRevisionToken: before.token });
    expect(deleted).toMatchObject({
        success: true,
        pageCount: 1,
        losses: ['pageOps.attachmentsDamaged', 'pageOps.signatureRemoved', 'pageOps.scriptDisabled'],
    });
});

it('protects a clean signed original on page deletion and caches unsigned working copies across edits', async () => {
    vi.stubGlobal('window', { localStorage: new MemoryStorage() });
    vi.stubGlobal('document', { cookie: '' });
    const store = (state.store = new BrowserDocumentStore());
    const threePages = await PDFDocument.create();
    threePages.addPage([200, 300]);
    threePages.addPage([200, 300]);
    threePages.addPage([200, 300]);
    const threeBytes = new Uint8Array(await threePages.save());

    const originalCreateWritable = vi.fn(async () => {
        throw new Error('signed original handle must never be written');
    });
    const signedHandle = Object.assign(
        createFileSystemFileHandle({
            name: 'signed.pdf',
            getFile: async () => new File([threeBytes], 'signed.pdf', { type: 'application/pdf', lastModified: 100 }),
            isSameEntry: async (other) => other === signedHandle,
        }),
        { queryPermission: vi.fn(async () => 'granted'), createWritable: originalCreateWritable },
    ) as unknown as FileSystemFileHandle;

    const signedSource = await store.registerFile(new File([threeBytes], 'signed.pdf', { lastModified: 100 }), {
        saveKind: 'pdf',
        saveHandle: signedHandle,
    });
    const signedWorking = await store.cloneAsWorkingCopy(signedSource);
    onTestFinished(() => store.release(signedWorking));
    const unsignedWorking = await store.createStoredDocument('unsigned.pdf', threeBytes, {
        mimeType: 'application/pdf',
        kind: 'working',
        saveKind: 'pdf',
    });
    onTestFinished(() => store.release(unsignedWorking));

    let currentProbeSigned = true;
    let conformanceCalls = 0;
    state.engine.mockImplementation(
        async (job: { kind?: string; options?: { operation?: string; afterPage?: number } }, inputs: readonly Blob[]) => {
            if (job?.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                expect(job.options.afterPage).toBe(8);
                conformanceCalls += 1;
                return {
                    output: null,
                    report: { pageCount: 0, bytes: 0, appended: false, data: { isSigned: currentProbeSigned } },
                };
            }
            const pdf = await PDFDocument.load(new Uint8Array(await inputs[0]!.arrayBuffer()));
            pdf.removePage(0);
            const data = await pdf.save();
            return {
                output: new Blob([data as Uint8Array<ArrayBuffer>], { type: 'application/pdf' }),
                report: { pageCount: pdf.getPageCount(), bytes: data.byteLength, appended: false, data: null },
            };
        },
    );

    const unused = async () => {
        throw new Error('Unexpected picker');
    };
    const api = createBrowserPageOpsCapability({
        clearSearchCaches: () => {},
        openInputAccept: '.pdf',
        pickFiles: unused,
        buildOpenPdfPickerTypes: () => [],
        createCombinedPdfFromPaths: unused,
        pickSaveTarget: unused,
        saveBytesToPickerOrDownload: unused,
        writeBytesToHandle: unused,
        repairWorkingCopy: async () => false,
    });

    // Clean signed PDF: deleting the page with the signature probes once and registers protection.
    expect(getBrowserProtectedSignedOriginal(signedWorking)).toBeNull();
    const rev1 = await store.getDocumentRevision(signedWorking);
    await expect(api.delete(signedWorking, [1], 3, { expectedDocumentRevisionToken: rev1.token })).resolves.toMatchObject({
        success: true,
        pageCount: 2,
    });
    expect(conformanceCalls).toBe(1);
    expect(getBrowserProtectedSignedOriginal(signedWorking)).not.toBeNull();

    // Direct Save and Save As targeting the signed original handle are both refused.
    const rev2 = await store.getDocumentRevision(signedWorking);
    await expect(saveWorkingBytesToSource(signedWorking, { expectedDocumentRevisionToken: rev2.token })).rejects.toThrow(
        'Cannot overwrite the signed original PDF',
    );
    vi.stubGlobal('window', {
        localStorage: new MemoryStorage(),
        showSaveFilePicker: vi.fn(async () => signedHandle),
    });
    await expect(savePdfAsFromWorkingCopy(signedWorking, undefined, { expectedDocumentRevisionToken: rev2.token })).rejects.toThrow(
        'Cannot overwrite the signed original PDF',
    );
    expect(originalCreateWritable).not.toHaveBeenCalled();

    // Second page deletion on an already-protected working copy does not re-probe.
    await expect(api.delete(signedWorking, [1], 2, { expectedDocumentRevisionToken: rev2.token })).resolves.toMatchObject({
        success: true,
        pageCount: 1,
    });
    expect(conformanceCalls).toBe(1);

    // Unsigned PDF: probed once on first rewrite, then cached unsigned for subsequent page edits.
    currentProbeSigned = false;
    conformanceCalls = 0;
    const uRev1 = await store.getDocumentRevision(unsignedWorking);
    await expect(api.delete(unsignedWorking, [1], 3, { expectedDocumentRevisionToken: uRev1.token })).resolves.toMatchObject({
        success: true,
        pageCount: 2,
    });
    expect(conformanceCalls).toBe(1);
    expect(getBrowserProtectedSignedOriginal(unsignedWorking)).toBeNull();

    const uRev2 = await store.getDocumentRevision(unsignedWorking);
    await expect(api.delete(unsignedWorking, [1], 2, { expectedDocumentRevisionToken: uRev2.token })).resolves.toMatchObject({
        success: true,
        pageCount: 1,
    });
    expect(conformanceCalls).toBe(1);
});
