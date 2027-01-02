import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterEach, expect, it, onTestFinished, vi } from 'vitest';
import type * as TBrowserDocumentStore from '@app/platform/browserDocumentStore';
import { BrowserDocumentStore } from '@app/platform/browserDocumentStore';
import { browserPublication } from '@app/platform/browser/browserPublication';
import {
    getBrowserProtectedOriginal,
    resetInMemoryBrowserProtectedOriginalsForTests,
} from '@app/platform/browser/browserProtectedOriginal';
import { openDocument } from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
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
    resetInMemoryBrowserProtectedOriginalsForTests();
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
    state.engine.mockImplementation(async (_job: unknown, inputs: readonly Blob[]) => {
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
    expect(state.engine).toHaveBeenCalledTimes(2);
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

it('registers protected signed original only when input 0 loses a signature, not when an inserted PDF does', async () => {
    vi.stubGlobal('window', { localStorage: new MemoryStorage() });
    vi.stubGlobal('document', { cookie: '' });
    const store = (state.store = new BrowserDocumentStore());
    const twoPagePdf = await PDFDocument.create();
    twoPagePdf.addPage([200, 300]);
    twoPagePdf.addPage([200, 300]);
    const twoPageBytes = new Uint8Array(await twoPagePdf.save());
    const onePagePdf = await PDFDocument.create();
    onePagePdf.addPage([200, 300]);
    const onePageBytes = new Uint8Array(await onePagePdf.save());

    const unsignedHandle = createFileSystemFileHandle({
        name: 'unsigned.pdf',
        getFile: async () => new File([onePageBytes], 'unsigned.pdf', { type: 'application/pdf' }),
    });
    const unsignedSrc = await store.registerFile(new File([onePageBytes], 'unsigned.pdf', { type: 'application/pdf' }), {
        saveKind: 'pdf',
        saveHandle: unsignedHandle,
    });
    const unsignedWork = await store.cloneAsWorkingCopy(unsignedSrc);
    const signedInsertSrc = await store.registerFile(new File([onePageBytes], 'signed-insert.pdf', { type: 'application/pdf' }), {
        saveKind: 'pdf',
    });
    const signedHandle = createFileSystemFileHandle({
        name: 'signed.pdf',
        getFile: async () => new File([twoPageBytes], 'signed.pdf', { type: 'application/pdf' }),
    });
    const signedSrc = await store.registerFile(new File([twoPageBytes], 'signed.pdf', { type: 'application/pdf' }), {
        saveKind: 'pdf',
        saveHandle: signedHandle,
    });
    const signedWork = await store.cloneAsWorkingCopy(signedSrc);
    onTestFinished(() => Promise.all([store.release(unsignedWork), store.release(signedInsertSrc), store.release(signedWork)]));

    state.engine
        .mockResolvedValueOnce({
            output: new Blob([twoPageBytes], { type: 'application/pdf' }),
            report: {
                pageCount: 2,
                bytes: twoPageBytes.byteLength,
                appended: false,
                data: { disabledActions: [{ input: 1, action: 'signature' }] },
            },
        })
        .mockResolvedValueOnce({
            output: new Blob([onePageBytes], { type: 'application/pdf' }),
            report: {
                pageCount: 1,
                bytes: onePageBytes.byteLength,
                appended: false,
                data: { disabledActions: [{ input: 0, action: 'signature' }] },
            },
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
        repairWorkingCopy: async () => false,
    });

    await api.insertFile(unsignedWork, 1, 1, [signedInsertSrc], undefined, {
        expectedDocumentRevisionToken: (await store.getDocumentRevision(unsignedWork)).token,
    });
    expect(getBrowserProtectedOriginal(unsignedWork)).toBeNull();

    let protectedBeforeCommit: ReturnType<typeof getBrowserProtectedOriginal> = null;
    const originalRewrite = store.rewrite.bind(store);
    vi.spyOn(store, 'rewrite').mockImplementation(async (ref, token, write, opts) =>
        originalRewrite(
            ref,
            token,
            async (source, output) => {
                const bytes = await write(source, output);
                if (ref === signedWork) {
                    protectedBeforeCommit = getBrowserProtectedOriginal(signedWork);
                }
                return bytes;
            },
            opts,
        ),
    );

    await api.delete(signedWork, [1], 2, {
        expectedDocumentRevisionToken: (await store.getDocumentRevision(signedWork)).token,
    });
    expect(protectedBeforeCommit?.reason).toBe('signed-original');
    expect(protectedBeforeCommit?.handle).toBe(signedHandle);
    expect(getBrowserProtectedOriginal(signedWork)?.reason).toBe('signed-original');
    expect(getBrowserProtectedOriginal(signedWork)?.handle).toBe(signedHandle);
});
