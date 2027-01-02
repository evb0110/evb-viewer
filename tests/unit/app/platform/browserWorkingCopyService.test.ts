import type * as TBrowserWindowTabs from '@app/platform/browserWindowTabs';
import type * as TAppendBase from '@app/platform/browser-api/browserPdfAppendBase';
import { createHash } from 'node:crypto';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { collectDocuments } from '@document-store/collectDocuments';
import { decodeManifest, type IManifest, isDirty } from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { readWorkspaceCheckpoints } from '@document-store/workspaceCheckpoint';
import { collectOrInspectBrowserDocuments } from '@app/platform/browser/browserRecentSourceRoots';
import { browserDocumentLockName, browserDocumentStore as windowDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { browserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { browserPublication } from '@app/platform/browser/browserPublication';
import { createMemoryStorePort } from '@app/platform/browser/browserStorePort';
import { nameBrowserWorkspaceDirectory } from '@app/platform/browser/browserWorkspaceRecovery';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { createFileSystemFileHandle, MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import { createBrowserExtensionViewerUrl } from '@contracts/browserExtensionLaunch';
import { MAX_DOCUMENT_ALLOCATION_BYTES } from '@contracts/electronApiDocuments';
import { PDF_DECRYPT_PASSWORD_MAX_BYTES } from '@contracts/pdfDecryptSchemas';
import type * as TBrowserDocumentStore from '@app/platform/browserDocumentStore';
import { BrowserDocumentStore } from '@app/platform/browserDocumentStore';
import * as workingCopyService from '@app/platform/browser-api/browserWorkingCopyService';

const serviceState = vi.hoisted(() => ({ store: null as BrowserDocumentStore | null }));

vi.mock('@app/platform/browserWindowTabs', async (importOriginal) => ({
    ...(await importOriginal<typeof TBrowserWindowTabs>()),
    reserveBrowserDocumentWorkingCopy: async (fileName: string) => {
        const { createBrowserDocumentRef } = await import('@app/platform/browser/browserDocumentRefs');
        return createBrowserDocumentRef(fileName);
    },
    retireBrowserDocumentWorkingCopy: async () => {},
}));

vi.mock('@app/platform/browserDocumentStore', async (importOriginal) => ({
    ...(await importOriginal<typeof TBrowserDocumentStore>()),
    get browserDocumentStore() {
        if (!serviceState.store) {
            throw new Error('Missing working-copy test store');
        }
        return serviceState.store;
    },
}));

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));
// Node runs no engine worker; tests that open a PDF see the input its append admission was given.
const normalizeAppendBaseRun = vi.hoisted(() => vi.fn());
const probeSignedOverride = vi.hoisted(() => ({
    run: null as
        ((input: Uint8Array | Blob, options?: { signal?: AbortSignal; repairedFallback?: Blob | null }) => Promise<boolean>) | null,
}));
vi.mock('@app/platform/browser-api/browserPdfAppendBase', async (importOriginal) => {
    const original = await importOriginal<typeof TAppendBase>();
    return {
        ...original,
        normalizeBrowserPdfAppendBase: normalizeAppendBaseRun,
        probeBrowserPdfSignedOrInconclusive: (
            input: Uint8Array | Blob,
            options?: { signal?: AbortSignal; repairedFallback?: Blob | null },
        ) =>
            probeSignedOverride.run
                ? probeSignedOverride.run(input, options)
                : original.probeBrowserPdfSignedOrInconclusive(input, options),
    };
});
const PDF_SOURCE_OPTIONS = {
    mimeType: 'application/pdf',
    kind: 'source',
    saveKind: 'pdf',
} as const;
const ENCRYPTED_PDF = Uint8Array.from(new TextEncoder().encode('%PDF-1.7\n/Encrypt 1 0 R\n'));
const DECRYPTED_PDF = Uint8Array.from(new TextEncoder().encode('%PDF-1.7\nplain document\n'));
const DECRYPT_OPENED = {
    format: 'evb-pdf-decrypt',
    schemaVersion: 1,
    outcome: 'opened',
    wasEncrypted: false,
    revision: null,
} as const;
const decryptOpenedEngineResult = () => ({
    output: null,
    report: { pageCount: 0, bytes: 0, data: DECRYPT_OPENED, appended: false },
});
const decryptRewrittenEngineResult = (data: Uint8Array = DECRYPTED_PDF) => ({
    output: new Blob([data as Uint8Array<ArrayBuffer>], { type: 'application/pdf' }),
    report: {
        pageCount: 1,
        bytes: data.byteLength,
        data: {
            format: 'evb-pdf-decrypt' as const,
            schemaVersion: 1 as const,
            outcome: 'rewritten' as const,
            wasEncrypted: true as const,
            revision: 6,
        },
        appended: false,
    },
});
function engineError(code: string, message: string): Error & { code: string } {
    return Object.assign(new Error(message), { code });
}
async function defaultEngineImpl(job: { kind: string; options?: { operation?: string } }, inputs: readonly Blob[]) {
    if (job.kind === 'fingerprint') {
        const bytes = new Uint8Array(await inputs[0]!.arrayBuffer());
        return {
            output: null,
            report: {
                bytes: bytes.byteLength,
                sha256: createHash('sha256').update(bytes).digest('hex'),
            },
        };
    }
    if (job.kind === 'pdf-operation' && job.options?.operation === 'decryptFile') {
        return decryptOpenedEngineResult();
    }
    if (job.kind === 'pdf-structure') {
        return { output: null, report: { pageCount: 1, warnings: [] } };
    }
    if (job.kind === 'images-to-pdf') {
        return { output: new Blob([DECRYPTED_PDF], { type: 'application/pdf' }), report: { pageCount: inputs.length } };
    }
    throw new Error(`Unexpected engine job in test: ${JSON.stringify(job)}`);
}

/** Closes the files the test's store holds open; Node fails a test run whose file handles are only collected. */
async function closeStoreDocuments() {
    await Promise.all(serviceState.store?.openEntries().map((entry) => entry.doc?.close()) ?? []);
}

function loadService() {
    if (!serviceState.store) {
        throw new Error('Missing working-copy test store');
    }
    return {
        browserDocumentStore: serviceState.store,
        ...workingCopyService,
    };
}

describe('browser working-copy decryption', () => {
    beforeEach(() => {
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
        vi.clearAllMocks();
        vi.stubGlobal('window', { localStorage: new MemoryStorage() });
        vi.stubGlobal('document', { cookie: '' });
        serviceState.store = new BrowserDocumentStore();
        probeSignedOverride.run = null;
        normalizeAppendBaseRun.mockReset();
        normalizeAppendBaseRun.mockResolvedValue({ output: null });
        engineRun.mockReset();
        engineRun.mockImplementation(defaultEngineImpl);
    });

    afterEach(async () => {
        vi.unstubAllGlobals();
        await closeStoreDocuments();
    });

    it('passes the transient password to the writer and replaces the working copy only after success', async () => {
        const { browserDocumentStore, decryptBrowserWorkingCopy } = await loadService();
        const workingPath = await browserDocumentStore.createStoredDocument('protected.pdf', ENCRYPTED_PDF, {
            ...PDF_SOURCE_OPTIONS,
            kind: 'working',
        });
        engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult());

        await expect(decryptBrowserWorkingCopy(workingPath, 'correct-password')).resolves.toEqual({
            outcome: 'decrypted',
            wasEncrypted: true,
        });
        expect(engineRun).toHaveBeenCalledOnce();
        expect(engineRun.mock.calls[0]!.slice(0, 2)).toEqual([
            { kind: 'pdf-operation', options: { operation: 'decryptFile', payload: 'correct-password' } },
            [expect.any(Blob)],
        ]);
        const passedBlob = (engineRun.mock.calls[0]![1] as Blob[])[0]!;
        expect(new Uint8Array(await passedBlob.arrayBuffer())).toEqual(ENCRYPTED_PDF);
        await expect(browserDocumentStore.read(workingPath)).resolves.toEqual(DECRYPTED_PDF);
    });

    it('opens encrypted PDFs without making them recoverable: no file starts clean, a picked file stays unnamed until its first edit', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        // A durable store on disk, shared with the window checkpoint writer, so its persisted checkpoint can be read.
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'working-copy-open-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const durable = { port: createNodeStorePort(root), publication: browserPublication };
        const stores = { durable, memory: { port: createMemoryStorePort(), publication: browserPublication } };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue(stores);
        vi.spyOn(windowDocumentStore, 'stores').mockResolvedValue(stores);
        const windowId = 'opened-documents-window';
        browserDocumentStore.onDirectoryEdited = (id) => nameBrowserWorkspaceDirectory(windowId, id);
        const named = async () =>
            Object.values((await readWorkspaceCheckpoints(durable.port)).get(windowId)?.tabs ?? {}).map((tab) => tab.directory);
        // What a reload's collection does with `id` alone: removed, kept as unsaved work for recovery, or neither.
        const collect = (id: string) => collectDocuments(durable, async (other) => (other === id ? () => {} : null));
        const sourcePath = await browserDocumentStore.createStoredDocument('protected.pdf', ENCRYPTED_PDF, PDF_SOURCE_OPTIONS);
        const manifests: IManifest[] = [];
        const writeAtomic = durable.port.writeAtomic.bind(durable.port);
        vi.spyOn(durable.port, 'writeAtomic').mockImplementation(async (path, bytes) => {
            if (path.endsWith('/manifest.json')) {
                manifests.push(decodeManifest(bytes));
            }
            return writeAtomic(path, bytes);
        });
        const openPicked = async () => {
            const handle = createFileSystemFileHandle({
                name: 'picked.pdf',
                getFile: async () => new File([ENCRYPTED_PDF], 'picked.pdf', { lastModified: 1 }),
            });
            const pickedPath = await browserDocumentStore.registerFile(await handle.getFile(), {
                ...PDF_SOURCE_OPTIONS,
                saveHandle: handle,
            });
            engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult());
            const opened = await openDocumentPaths([pickedPath], undefined, { password: 'correct-password' });
            if (opened?.kind !== 'pdf') {
                throw new Error('Expected an opened PDF');
            }
            return { workingPath: opened.workingPath, doc: (await browserDocumentStore.requireEntry(opened.workingPath)).doc! };
        };
        engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult());

        const result = await openDocumentPaths([sourcePath], undefined, { password: 'correct-password' });
        if (result?.kind !== 'pdf') {
            throw new Error('Expected an opened PDF');
        }

        expect(result).toMatchObject({ wasEncrypted: true });
        expect(manifests).not.toHaveLength(0);
        expect(manifests.filter(isDirty)).toEqual([]);
        await expect(browserDocumentStore.read(result.workingPath)).resolves.toEqual(DECRYPTED_PDF);
        const unedited = await openPicked();
        // The picked file stays the baseline Save checks, so the decrypted copy differs from it, yet no edit named it.
        expect(unedited.doc.state()).toMatchObject({ dirty: true, destination: expect.stringMatching(/^handle:/u) });
        expect((await browserDocumentStore.requireEntry(unedited.workingPath)).memoryOnly).toBe(false);
        expect(await named()).toEqual([]);
        expect((await collect(unedited.doc.id)).removed).toEqual([unedited.doc.id]);
        const noFile = (await browserDocumentStore.requireEntry(result.workingPath)).doc!;
        expect((await collect(noFile.id)).removed).toEqual([noFile.id]);

        const edited = await openPicked();
        const { token } = await browserDocumentStore.getDocumentRevision(edited.workingPath);
        await browserDocumentStore.write(edited.workingPath, new TextEncoder().encode('%PDF-1.7\nedited\n'), {
            expectedDocumentRevisionToken: token,
        });
        expect(await named()).toEqual([edited.doc.id]);
        expect(await collect(edited.doc.id)).toMatchObject({ removed: [], unsaved: [edited.doc.id], unreadable: [] });
    });

    it('marks unsaved Scan Cleanup output working copies dirty for workspace recovery without keeping the transient output orphan', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'working-copy-generated-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const durable = { port: createNodeStorePort(root), publication: browserPublication };
        const stores = { durable, memory: { port: createMemoryStorePort(), publication: browserPublication } };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue(stores);
        vi.spyOn(windowDocumentStore, 'stores').mockResolvedValue(stores);
        const windowId = 'generated-output-window';
        browserDocumentStore.onDirectoryEdited = (id) => nameBrowserWorkspaceDirectory(windowId, id);

        const outputRef = await browserDocumentStore.createStoredDocument('scan_cleaned.pdf', DECRYPTED_PDF, {
            mimeType: 'application/pdf',
            saveKind: 'pdf',
            kind: 'output',
            retention: 'transient',
        });
        const outputDirId = (await browserDocumentStore.requireEntry(outputRef)).doc!.id;
        const opened = await openDocumentPaths([outputRef]);
        if (opened?.kind !== 'pdf') {
            throw new Error('Expected an opened generated PDF');
        }
        expect(opened.isGenerated).toBe(true);
        const workingDoc = (await browserDocumentStore.requireEntry(opened.workingPath)).doc!;
        expect(workingDoc.state()).toMatchObject({ dirty: true, baseline: null, destination: null });

        const checkpoints = await readWorkspaceCheckpoints(durable.port);
        const namedDirectories = Object.values(checkpoints.get(windowId)?.tabs ?? {}).map((tab) => tab.directory);
        expect(namedDirectories).toContain(workingDoc.id);
        expect(namedDirectories).not.toContain(outputDirId);

        // Simulate Chrome discarding the tab and reopening: collection must keep the unsaved working copy and drop the clean transient output.
        await browserDocumentStore.release(opened.workingPath);
        const collected = await collectDocuments(durable, async () => () => {});
        expect(collected.unsaved).toEqual([workingDoc.id]);
        expect(collected.removed).toContain(outputDirId);
        expect(collected.removed).not.toContain(workingDoc.id);
        await expect(browserDocumentStore.read(opened.workingPath)).resolves.toEqual(DECRYPTED_PDF);
    });

    it.each(['output', 'source'] as const)('opens a finished %s as unsaved work and then recovers only its working copy', async (kind) => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'working-copy-result-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const durable = { port: createNodeStorePort(root), publication: browserPublication };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({
            durable,
            memory: { port: createMemoryStorePort(), publication: browserPublication },
        });
        const result = await browserDocumentStore.createStoredDocument('finished.pdf', DECRYPTED_PDF, {
            ...PDF_SOURCE_OPTIONS,
            kind,
            unsaved: true,
        });
        const resultId = (await browserDocumentStore.requireEntry(result)).doc!.id;
        // The process that finished it is gone: before a tab has it, the result itself is what startup keeps.
        await browserDocumentStore.release(result);
        expect((await collectDocuments(durable, async () => () => {})).unsaved).toEqual([resultId]);

        const opened = await openDocumentPaths([result]);
        if (opened?.kind !== 'pdf') {
            throw new Error('Expected an opened result');
        }
        expect(opened.isGenerated).toBe(true);
        const workingId = (await browserDocumentStore.requireEntry(opened.workingPath)).doc!.id;
        await browserDocumentStore.release(opened.workingPath);
        expect((await collectDocuments(durable, async () => () => {})).unsaved).toEqual([workingId]);
        await expect(browserDocumentStore.read(opened.workingPath)).resolves.toEqual(DECRYPTED_PDF);
    });

    it('opens a single file-backed picture clean, recovers edits, cleans up stored copies once Recent forgets it, and keeps sole-copy or multi-image opens unsaved', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'working-copy-single-image-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const durable = { port: createNodeStorePort(root), publication: browserPublication };
        const stores = { durable, memory: { port: createMemoryStorePort(), publication: browserPublication } };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue(stores);
        vi.spyOn(windowDocumentStore, 'stores').mockResolvedValue(stores);
        const windowId = 'single-image-window';
        browserDocumentStore.onDirectoryEdited = (id) => nameBrowserWorkspaceDirectory(windowId, id);

        // 1. Single picture from a real file opens clean, requires Save As on first save, and leaves no open lock on the source or raw image.
        const rawImageRef = await browserDocumentStore.registerFile(
            new File([new Uint8Array([0xff, 0xd8, 0xff])], 'photo.jpg', { type: 'image/jpeg' }),
        );
        const rawImageId = browserDocumentRefId(rawImageRef);
        const opened = await openDocumentPaths([rawImageRef]);
        if (opened?.kind !== 'pdf') {
            throw new Error('Expected an opened PDF');
        }
        expect(opened).toMatchObject({ kind: 'pdf', requiresSaveAsOnFirstSave: true });
        expect(opened).not.toHaveProperty('isGenerated');
        const originalId = browserDocumentRefId(opened.originalPath);
        const workingDoc = (await browserDocumentStore.requireEntry(opened.workingPath)).doc!;
        expect(workingDoc.state()).toMatchObject({ dirty: false, destination: null });
        expect(workingDoc.state().baseline).toMatch(/^content-v2:/u);
        expect(browserDocumentStore.openEntries().map((entry) => entry.ref)).toEqual([opened.workingPath]);
        expect(browserDocumentStore.getRecentFiles().map((item) => item.originalPath)).toEqual([opened.originalPath]);

        // Unedited close deletes the working copy immediately; while Recent holds originalPath, collection keeps only originalPath and drops the raw image directory.
        await browserDocumentStore.cleanupDetachedDocument(opened.workingPath);
        const whileRecent = await collectOrInspectBrowserDocuments(durable, new Set(), browserDocumentLockName);
        expect(whileRecent.unsaved).toEqual([]);
        expect(await durable.port.list('documents')).toEqual([originalId]);

        // Once the Recent entry is removed, startup collection deletes the made PDF source too (nothing left on disk).
        await browserDocumentStore.removeRecentFile(opened.originalPath);
        const afterRecentRemoved = await collectOrInspectBrowserDocuments(durable, new Set(), browserDocumentLockName);
        expect(afterRecentRemoved.unsaved).toEqual([]);
        expect(await durable.port.list('documents')).toEqual([]);
        expect(rawImageId).not.toBe(originalId);

        // 1b. After a crash before touchRecentFile (recordRecent: false), the clean made PDF is removed on next startup.
        const crashImageRef = await browserDocumentStore.registerFile(
            new File([new Uint8Array([0xff, 0xd8, 0xff])], 'crash-before-recent.jpg', { type: 'image/jpeg' }),
        );
        const openedWithoutRecent = await openDocumentPaths([crashImageRef], undefined, { recordRecent: false });
        if (openedWithoutRecent?.kind !== 'pdf') {
            throw new Error('Expected an opened PDF');
        }
        await browserDocumentStore.release(openedWithoutRecent.workingPath);
        const afterCrash = await collectOrInspectBrowserDocuments(durable, new Set(), browserDocumentLockName);
        expect(afterCrash.unsaved).toEqual([]);
        expect(await durable.port.list('documents')).toEqual([]);

        // 2. Editing an opened single picture still marks it dirty and keeps it for recovery across restart.
        const secondImageRef = await browserDocumentStore.registerFile(
            new File([new Uint8Array([0xff, 0xd8, 0xff])], 'edited.jpg', { type: 'image/jpeg' }),
        );
        const openedEdited = await openDocumentPaths([secondImageRef]);
        if (openedEdited?.kind !== 'pdf') {
            throw new Error('Expected an opened PDF');
        }
        const editedBytes = new TextEncoder().encode('%PDF-1.7\nedited picture\n');
        const { token } = await browserDocumentStore.getDocumentRevision(openedEdited.workingPath);
        await browserDocumentStore.write(openedEdited.workingPath, editedBytes, { expectedDocumentRevisionToken: token });
        const editedWorkingId = browserDocumentRefId(openedEdited.workingPath);
        const editedOriginalId = browserDocumentRefId(openedEdited.originalPath);
        await browserDocumentStore.release(openedEdited.workingPath);
        await browserDocumentStore.removeRecentFile(openedEdited.originalPath);
        const afterRestart = await collectOrInspectBrowserDocuments(durable, new Set(), browserDocumentLockName);
        expect(afterRestart.unsaved).toEqual([editedWorkingId]);
        expect(await durable.port.list('documents')).toEqual([editedWorkingId]);
        expect(editedOriginalId).not.toBe(editedWorkingId);
        await expect(browserDocumentStore.read(openedEdited.workingPath)).resolves.toEqual(editedBytes);
        await browserDocumentStore.remove(openedEdited.workingPath);

        // 3. A sole-copy single picture (web-page drop, Android share or "open with") persists unsaved across reload and still opens unsaved and recoverable.
        const soleCopyRef = await browserDocumentStore.registerFile(
            new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], 'shared.png', { type: 'image/png' }),
            { unsaved: true },
        );
        const soleCopySourceId = browserDocumentRefId(soleCopyRef);
        // Simulate a reload between registering the sole-copy image and opening it: ensureEntry must hydrate unsaved from disk.
        await browserDocumentStore.release(soleCopyRef);
        const openedSoleCopy = await openDocumentPaths([soleCopyRef]);
        if (openedSoleCopy?.kind !== 'pdf') {
            throw new Error('Expected an opened PDF');
        }
        expect(openedSoleCopy).toMatchObject({ kind: 'pdf', isGenerated: true });
        expect((await browserDocumentStore.requireEntry(openedSoleCopy.workingPath)).doc!.state()).toMatchObject({
            dirty: true,
            baseline: null,
            destination: null,
        });
        const soleWorkingId = browserDocumentRefId(openedSoleCopy.workingPath);
        await browserDocumentStore.release(openedSoleCopy.workingPath);
        const soleCollected = await collectOrInspectBrowserDocuments(durable, new Set(), browserDocumentLockName);
        expect(soleCollected.unsaved).toEqual([soleWorkingId]);
        expect(soleCollected.unsaved).not.toContain(soleCopySourceId);
        await browserDocumentStore.remove(openedSoleCopy.workingPath);

        // 4. Two drops of the same File: file first then web page becomes unsaved; web page first then file stays unsaved.
        const sameFileA = new File([new Uint8Array([0xff, 0xd8, 0xff])], 'same-a.jpg', { type: 'image/jpeg' });
        const fileFirst = await browserDocumentStore.registerFileWithOwnership(sameFileA);
        const webSecond = await browserDocumentStore.registerFileWithOwnership(sameFileA, { unsaved: true });
        expect(webSecond.created).toBe(true);
        expect(webSecond.ref).not.toBe(fileFirst.ref);
        expect((await browserDocumentStore.requireEntry(webSecond.ref)).doc?.state().dirty).toBe(true);
        const openedFileThenWeb = await openDocumentPaths([webSecond.ref]);
        expect(openedFileThenWeb).toMatchObject({ kind: 'pdf', isGenerated: true });
        if (openedFileThenWeb?.kind === 'pdf') {
            await browserDocumentStore.remove(openedFileThenWeb.workingPath);
        }
        await browserDocumentStore.remove(fileFirst.ref);

        const sameFileB = new File([new Uint8Array([0xff, 0xd8, 0xff])], 'same-b.jpg', { type: 'image/jpeg' });
        const webFirst = await browserDocumentStore.registerFileWithOwnership(sameFileB, { unsaved: true });
        const fileSecond = await browserDocumentStore.registerFileWithOwnership(sameFileB);
        expect(fileSecond).toEqual({ ref: webFirst.ref, created: false });
        expect((await browserDocumentStore.requireEntry(fileSecond.ref)).doc?.state().dirty).toBe(true);
        const openedWebThenFile = await openDocumentPaths([fileSecond.ref]);
        expect(openedWebThenFile).toMatchObject({ kind: 'pdf', isGenerated: true });
        if (openedWebThenFile?.kind === 'pdf') {
            await browserDocumentStore.remove(openedWebThenFile.workingPath);
        }

        // 5. Opening multiple pictures together stays generated/unsaved.
        const multiA = await browserDocumentStore.registerFile(new File([new Uint8Array([1])], 'a.jpg', { type: 'image/jpeg' }));
        const multiB = await browserDocumentStore.registerFile(new File([new Uint8Array([2])], 'b.jpg', { type: 'image/jpeg' }));
        const openedMulti = await openDocumentPaths([multiA, multiB]);
        expect(openedMulti).toMatchObject({ kind: 'pdf', isGenerated: true });
        if (openedMulti?.kind === 'pdf') {
            await browserDocumentStore.remove(openedMulti.workingPath);
        }
    });

    it('returns a typed wrong-password result without changing the encrypted working copy', async () => {
        const { browserDocumentStore, decryptBrowserWorkingCopy } = await loadService();
        const workingPath = await browserDocumentStore.createStoredDocument('protected.pdf', ENCRYPTED_PDF, {
            ...PDF_SOURCE_OPTIONS,
            kind: 'working',
        });
        engineRun.mockRejectedValueOnce(engineError('needs-password', 'password rejected'));

        await expect(decryptBrowserWorkingCopy(workingPath, 'wrong-password')).resolves.toEqual({
            outcome: 'needs-password',
            wasEncrypted: true,
        });
        await expect(browserDocumentStore.read(workingPath)).resolves.toEqual(ENCRYPTED_PDF);
    });

    it('removes a browser working copy when decryption fails before producing a typed outcome', async () => {
        const { browserDocumentStore, createBrowserWorkingCopyFromBytes } = await loadService();
        const remove = vi.spyOn(browserDocumentStore, 'remove');
        engineRun.mockRejectedValueOnce(engineError('invalid-request', 'malformed PDF'));

        await expect(
            createBrowserWorkingCopyFromBytes({
                fileName: 'malformed.pdf',
                data: ENCRYPTED_PDF,
            }),
        ).rejects.toThrow('malformed PDF');
        expect(remove).toHaveBeenCalledOnce();
        await expect(browserDocumentStore.requireEntry(remove.mock.calls[0]![0])).rejects.toThrow();
    });

    it('opens a small plaintext PDF as plain when the decrypt probe hits a structural too-large cap, while refusing an oversized encrypted PDF', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const smallPlaintext = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const smallSource = await browserDocumentStore.createStoredDocument('many-xref-entries.pdf', smallPlaintext, PDF_SOURCE_OPTIONS);
        engineRun.mockRejectedValueOnce(engineError('too-large', 'PDF exceeds the 1000000-object admission ceiling'));

        const opened = await openDocumentPaths([smallSource]);
        expect(opened).toMatchObject({ kind: 'pdf', originalPath: smallSource });
        expect(opened).not.toHaveProperty('wasEncrypted');

        // An encrypted PDF above MAX_DOCUMENT_ALLOCATION_BYTES still throws the desktop-app refusal.
        const oversizedSource = await browserDocumentStore.createStoredDocument(
            'oversized-encrypted.pdf',
            ENCRYPTED_PDF,
            PDF_SOURCE_OPTIONS,
        );
        const readableRevisionSpy = vi.spyOn(browserDocumentStore, 'readableRevision').mockImplementationOnce(async (ref) => {
            const actual = await BrowserDocumentStore.prototype.readableRevision.call(browserDocumentStore, ref);
            const oversizedBlob = new Blob([ENCRYPTED_PDF]);
            Object.defineProperty(oversizedBlob, 'size', { value: MAX_DOCUMENT_ALLOCATION_BYTES + 1 });
            return { ...actual, blob: oversizedBlob };
        });
        engineRun.mockRejectedValueOnce(
            engineError(
                'too-large',
                `Encrypted PDF input exceeds the ${MAX_DOCUMENT_ALLOCATION_BYTES}-byte admission ceiling and cannot be decrypted by the bounded reader`,
            ),
        );
        try {
            await expect(openDocumentPaths([oversizedSource])).rejects.toThrow('Open it in the desktop app');
        } finally {
            readableRevisionSpy.mockRestore();
        }
    });

    it('treats literal /Encrypt comment bytes as plaintext when OP_DECRYPT_FILE reports opened', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const commentPdf = new TextEncoder().encode('%PDF-1.7\n% /Encrypt 99 0 R\n%%EOF\n');
        const sourcePath = await browserDocumentStore.createStoredDocument('encrypt-comment.pdf', commentPdf, PDF_SOURCE_OPTIONS);
        engineRun.mockResolvedValueOnce(decryptOpenedEngineResult());

        const result = await openDocumentPaths([sourcePath]);
        expect(result).toMatchObject({ kind: 'pdf', originalPath: sourcePath });
        expect(result).not.toHaveProperty('wasEncrypted');
    });

    it('repairs corrupt-xref snapshots before re-running decrypt and probing signatures', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const damaged = new TextEncoder().encode('%PDF-1.7\ncorrupt-xref\n');
        const repaired = new TextEncoder().encode('%PDF-1.7\nrepaired-plain\n');
        const sourcePath = await browserDocumentStore.createStoredDocument('corrupt-open.pdf', damaged, PDF_SOURCE_OPTIONS);
        engineRun.mockRejectedValueOnce(engineError('corrupt-xref', 'damaged xref')).mockResolvedValueOnce(decryptOpenedEngineResult());
        normalizeAppendBaseRun.mockResolvedValueOnce({
            output: new Blob([repaired]),
        });
        probeSignedOverride.run = async () => false;

        const result = await openDocumentPaths([sourcePath]);
        expect(result).toMatchObject({ kind: 'pdf', originalPath: sourcePath });
        expect(result).not.toHaveProperty('wasEncrypted');
        expect(engineRun).toHaveBeenCalledTimes(2);
    });

    it('rejects an oversized password before invoking the browser writer', async () => {
        const { browserDocumentStore, decryptBrowserWorkingCopy } = await loadService();
        const workingPath = await browserDocumentStore.createStoredDocument('protected.pdf', ENCRYPTED_PDF, {
            ...PDF_SOURCE_OPTIONS,
            kind: 'working',
        });

        await expect(decryptBrowserWorkingCopy(workingPath, 'p'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES + 1))).rejects.toThrow(
            `${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`,
        );
        expect(engineRun).not.toHaveBeenCalled();
    });

    it('removes the working copy when publication fails after decryption', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const sourcePath = await browserDocumentStore.createStoredDocument('protected.pdf', ENCRYPTED_PDF, PDF_SOURCE_OPTIONS);
        engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult());
        const remove = vi.spyOn(browserDocumentStore, 'remove');

        await expect(
            openDocumentPaths([sourcePath], {
                onProgress: () => {
                    throw new Error('progress consumer failed');
                },
            }),
        ).rejects.toThrow('progress consumer failed');

        expect(remove).toHaveBeenCalledOnce();
        const failedWorkingPath = remove.mock.calls[0]![0];
        expect(failedWorkingPath).not.toBe(sourcePath);
        await expect(browserDocumentStore.requireEntry(failedWorkingPath)).rejects.toThrow();
    });

    it('opens a memory-only PDF when exposed IndexedDB refuses access without touching Recent Files', async () => {
        vi.stubGlobal('indexedDB', {
            open: () => {
                throw new Error('IndexedDB access denied');
            },
        });
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const sourcePath = await browserDocumentStore.registerFile(
            new File([DECRYPTED_PDF], 'volatile.pdf', { type: 'application/pdf' }),
            PDF_SOURCE_OPTIONS,
        );

        const result = await openDocumentPaths([sourcePath]);

        expect(result).toEqual(
            expect.objectContaining({
                kind: 'pdf',
                originalPath: sourcePath,
            }),
        );
        expect((await browserDocumentStore.requireEntry(sourcePath)).memoryOnly).toBe(true);
        expect(browserDocumentStore.getRecentFiles()).toEqual([]);
    });

    it('rejects decrypted output for an input revision changed while CPU work was pending', async () => {
        const { browserDocumentStore, decryptBrowserWorkingCopy } = await loadService();
        const workingPath = await browserDocumentStore.createStoredDocument('protected.pdf', ENCRYPTED_PDF, {
            ...PDF_SOURCE_OPTIONS,
            kind: 'working',
        });
        const writerStarted = Promise.withResolvers<undefined>();
        const writerResult = Promise.withResolvers<ReturnType<typeof decryptRewrittenEngineResult>>();
        engineRun.mockImplementationOnce(() => {
            writerStarted.resolve(undefined);
            return writerResult.promise;
        });
        const decryption = decryptBrowserWorkingCopy(workingPath, 'correct-password');
        await writerStarted.promise;
        const revision = await browserDocumentStore.getDocumentRevision(workingPath);
        const replacement = new TextEncoder().encode('%PDF-1.7\nNew accepted bytes');
        await browserDocumentStore.write(workingPath, replacement, { expectedDocumentRevisionToken: revision.token });
        const rejection = expect(decryption).rejects.toThrow('STALE_REVISION');
        writerResult.resolve(decryptRewrittenEngineResult());
        await rejection;
        await expect(browserDocumentStore.read(workingPath)).resolves.toEqual(replacement);
    });

    // Undo brings a revision's token back, so a token read apart from the bytes could name bytes it never held.
    it('refuses a repair whose working copy was edited and undone while its input was read', async () => {
        const { browserDocumentStore, repairBrowserWorkingCopy } = loadService();
        const damaged = new TextEncoder().encode('%PDF-1.7\nrevision A, damaged\n');
        const working = await browserDocumentStore.createStoredDocument('damaged.pdf', damaged, { ...PDF_SOURCE_OPTIONS, kind: 'working' });
        const revisionA = (await browserDocumentStore.getDocumentRevision(working)).token;
        const readableBlob = browserDocumentStore.readableBlob.bind(browserDocumentStore);
        vi.spyOn(browserDocumentStore, 'readableBlob').mockImplementationOnce(async (ref) => {
            await browserDocumentStore.write(working, new TextEncoder().encode('%PDF-1.7\nedit B\n'), {
                expectedDocumentRevisionToken: revisionA,
            });
            const blob = await readableBlob(ref);
            await browserDocumentStore.restoreRevision(working, revisionA, (await browserDocumentStore.getDocumentRevision(working)).token);
            return blob;
        });
        await expect(repairBrowserWorkingCopy(working)).rejects.toMatchObject({ code: 'STALE_REVISION' });
        expect(engineRun).not.toHaveBeenCalled();
        await expect(browserDocumentStore.read(working)).resolves.toEqual(damaged);
        await expect(browserDocumentStore.getDocumentRevision(working)).resolves.toMatchObject({ token: revisionA });
    });

    it('rejects repair when a concurrent stageAppend materializes changed picked bytes while the engine runs', async () => {
        const { browserDocumentStore, repairBrowserWorkingCopy } = loadService();
        const bytesA = new TextEncoder().encode('%PDF-1.7\nrevision A, damaged\n');
        const bytesB = new TextEncoder().encode('%PDF-1.7\nchanged picked file B, longer content\n');
        let currentFile = new File([bytesA], 'picked.pdf', {
            type: 'application/pdf',
            lastModified: 1,
        });
        const handle = createFileSystemFileHandle({
            name: 'picked.pdf',
            getFile: async () => currentFile,
        });
        const picked = await browserDocumentStore.registerFile(currentFile, {
            ...PDF_SOURCE_OPTIONS,
            saveHandle: handle,
        });
        const working = await browserDocumentStore.cloneAsWorkingCopy(picked);
        const tokenA = (await browserDocumentStore.getDocumentRevision(working)).token;

        const rewriteStarted = Promise.withResolvers<undefined>();
        const rewriteResult = Promise.withResolvers<{ output: Blob }>();
        engineRun.mockReset().mockImplementationOnce(async () => {
            rewriteStarted.resolve(undefined);
            return rewriteResult.promise;
        });

        const repair = repairBrowserWorkingCopy(working);
        await rewriteStarted.promise;

        currentFile = new File([bytesB], 'picked.pdf', {
            type: 'application/pdf',
            lastModified: 2,
        });
        const appendedTail = new TextEncoder().encode('\n% staged append');
        const lease = await browserDocumentStore.stageAppend(
            working,
            tokenA,
            async (file, base) => {
                await file.writeAt(base, appendedTail);
                return base + appendedTail.byteLength;
            },
            { allowForeignBase: true },
        );
        expect(lease).toEqual(expect.any(String));
        const stagedToken = (await browserDocumentStore.getDocumentRevision(working)).token;
        expect(stagedToken).toMatch(/:1:s$/u);

        rewriteResult.resolve({ output: new Blob(['%PDF-1.7 repaired A']) });

        await expect(repair).rejects.toMatchObject({ code: 'STALE_REVISION' });
        await expect(browserDocumentStore.getDocumentRevision(working)).resolves.toMatchObject({ token: stagedToken });
        const stagedBlob = await browserDocumentStore.appendedContent(working, lease!);
        expect(new Uint8Array(await stagedBlob.arrayBuffer())).toEqual(new Uint8Array([...bytesB, ...appendedTail]));
        await expect(browserDocumentStore.read(working)).resolves.toEqual(bytesB);
    });

    it('rejects a queued ordinary write derived from file A when stageAppend materializes changed picked file B', async () => {
        const { browserDocumentStore } = loadService();
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'working-copy-queued-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const durable = { port: createNodeStorePort(root), publication: browserPublication };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({
            durable,
            memory: { port: createMemoryStorePort(), publication: browserPublication },
        });
        const bytesA = new TextEncoder().encode('%PDF-1.7\nrevision A\n');
        const bytesB = new TextEncoder().encode('%PDF-1.7\nchanged picked file B, longer content\n');
        let currentFile = new File([bytesA], 'picked.pdf', {
            type: 'application/pdf',
            lastModified: 1,
        });
        const handle = createFileSystemFileHandle({
            name: 'picked.pdf',
            getFile: async () => currentFile,
        });
        const picked = await browserDocumentStore.registerFile(currentFile, {
            ...PDF_SOURCE_OPTIONS,
            saveHandle: handle,
        });
        const working = await browserDocumentStore.cloneAsWorkingCopy(picked);
        const tokenA = (await browserDocumentStore.getDocumentRevision(working)).token;

        const editedStarted = Promise.withResolvers<undefined>();
        const editedRelease = Promise.withResolvers<undefined>();
        browserDocumentStore.onDirectoryEdited = async () => {
            editedStarted.resolve(undefined);
            await editedRelease.promise;
        };

        let lease: string | null = null;
        const appendedTail = new TextEncoder().encode('\n% staged append on B');
        try {
            const writeFailure = browserDocumentStore
                .write(working, new TextEncoder().encode('%PDF-1.7\nwrite derived from A\n'), { expectedDocumentRevisionToken: tokenA })
                .then(
                    () => null,
                    (error: unknown) => error,
                );
            await editedStarted.promise;

            currentFile = new File([bytesB], 'picked.pdf', {
                type: 'application/pdf',
                lastModified: 2,
            });
            lease = await browserDocumentStore.stageAppend(
                working,
                tokenA,
                async (file, base) => {
                    await file.writeAt(base, appendedTail);
                    return base + appendedTail.byteLength;
                },
                { allowForeignBase: true },
            );
            expect(lease).toEqual(expect.any(String));

            editedRelease.resolve(undefined);
            await expect(writeFailure).resolves.toMatchObject({ code: 'STALE_REVISION' });

            await browserDocumentStore.commitAppend(working, tokenA, lease!);
            await expect(browserDocumentStore.read(working)).resolves.toEqual(new Uint8Array([...bytesB, ...appendedTail]));
        } finally {
            editedRelease.resolve(undefined);
            browserDocumentStore.onDirectoryEdited = async () => {};
        }
    });

    it('rejects save({commit}) and stageAppend after release and lock handoff without mutating the second store', async () => {
        const { browserDocumentStore } = loadService();
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'working-copy-save-handoff-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const basePort = createNodeStorePort(root);
        let pauseWriteAtomic: { started: PromiseWithResolvers<undefined>; release: PromiseWithResolvers<undefined> } | null = null;
        const durablePort: typeof basePort = {
            ...basePort,
            async writeAtomic(path, bytes) {
                if (pauseWriteAtomic && path.endsWith('/manifest.json')) {
                    const paused = pauseWriteAtomic;
                    pauseWriteAtomic = null;
                    await basePort.writeAtomic(path, bytes);
                    paused.started.resolve(undefined);
                    await paused.release.promise;
                    return;
                }
                await basePort.writeAtomic(path, bytes);
            },
        };
        const durable = { port: durablePort, publication: browserPublication };
        const memory = { port: createMemoryStorePort(), publication: browserPublication };
        vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({ durable, memory });
        const secondStore = new BrowserDocumentStore();
        vi.spyOn(secondStore, 'stores').mockResolvedValue({ durable, memory });

        const bytesA = new TextEncoder().encode('%PDF-1.7\nsave handoff A\n');
        const appendedTail = new TextEncoder().encode('%appended-tail\n');
        const working = await browserDocumentStore.createStoredDocument('save-handoff.pdf', bytesA, {
            ...PDF_SOURCE_OPTIONS,
            kind: 'working',
        });
        const tokenA = (await browserDocumentStore.getDocumentRevision(working)).token;
        const lease = await browserDocumentStore.stageAppend(working, tokenA, async (file, base) => {
            await file.writeAt(base, appendedTail);
            return base + appendedTail.byteLength;
        });
        expect(lease).toEqual(expect.any(String));

        pauseWriteAtomic = {
            started: Promise.withResolvers<undefined>(),
            release: Promise.withResolvers<undefined>(),
        };
        const pausedCommit = pauseWriteAtomic;
        const staleSave = browserDocumentStore.save(working, tokenA, { commit: lease! }).then(
            () => null,
            (error: unknown) => error,
        );
        await pausedCommit.started.promise;

        const releasing = browserDocumentStore.release(working);
        pausedCommit.release.resolve(undefined);
        await releasing;

        // A second store takes over the directory and owns it exclusively.
        const secondBytes = await secondStore.read(working);
        expect(secondBytes).toEqual(new Uint8Array([...bytesA, ...appendedTail]));
        await expect(staleSave).resolves.toMatchObject({ code: 'STALE_REVISION' });
        await secondStore.release(working);

        // Also verify restoreRevision paused in nameEdited rejects cleanly after release or byteRevision advance.
        const undoWorking = await browserDocumentStore.createStoredDocument('restore-guard.pdf', bytesA, {
            ...PDF_SOURCE_OPTIONS,
            kind: 'working',
        });
        const token1 = (await browserDocumentStore.getDocumentRevision(undoWorking)).token;
        await browserDocumentStore.write(undoWorking, new TextEncoder().encode('%PDF-1.7\nedit B\n'), {
            expectedDocumentRevisionToken: token1,
        });
        const token2 = (await browserDocumentStore.getDocumentRevision(undoWorking)).token;

        const editedStarted = Promise.withResolvers<undefined>();
        const editedRelease = Promise.withResolvers<undefined>();
        browserDocumentStore.onDirectoryEdited = async () => {
            editedStarted.resolve(undefined);
            await editedRelease.promise;
        };
        try {
            const staleRestore = browserDocumentStore.restoreRevision(undoWorking, token1, token2).then(
                () => null,
                (error: unknown) => error,
            );
            await editedStarted.promise;
            await browserDocumentStore.release(undoWorking);
            editedRelease.resolve(undefined);
            await expect(staleRestore).resolves.toMatchObject({ code: 'STALE_REVISION' });
        } finally {
            editedRelease.resolve(undefined);
            browserDocumentStore.onDirectoryEdited = async () => {};
        }
    });

    it('preserves signed-original Save As guard across browser open-time repair and decryption without guarding healthy or unsigned files', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const originalBytes = new TextEncoder().encode('%PDF-1.7\noriginal-signed-or-damaged\n%%EOF\n');
        const rewrittenBytes = new TextEncoder().encode('%PDF-1.7\nrewritten-base\n%%EOF\n');
        const probeInputs: Uint8Array[] = [];

        // (a) Signed + damaged xref (normalized): probes pre-rewrite original bytes and sets requiresSaveAsOnFirstSave.
        probeSignedOverride.run = async (input) => {
            probeInputs.push(input instanceof Blob ? new Uint8Array(await input.arrayBuffer()) : input.slice());
            return true;
        };
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: new Blob([rewrittenBytes]) });
        const signedDamagedSource = await browserDocumentStore.createStoredDocument(
            'signed-damaged.pdf',
            originalBytes,
            PDF_SOURCE_OPTIONS,
        );
        const signedDamagedResult = await openDocumentPaths([signedDamagedSource]);
        expect(signedDamagedResult).toMatchObject({
            kind: 'pdf',
            originalPath: signedDamagedSource,
            requiresSaveAsOnFirstSave: true,
        });
        expect(probeInputs).toEqual([originalBytes]);
        await expect(browserDocumentStore.read((signedDamagedResult as { workingPath: string }).workingPath)).resolves.toEqual(
            rewrittenBytes,
        );

        // (b) Signed + healthy xref (not rewritten): skips probe and does NOT set requiresSaveAsOnFirstSave.
        probeInputs.length = 0;
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: null });
        const signedHealthySource = await browserDocumentStore.createStoredDocument(
            'signed-healthy.pdf',
            originalBytes,
            PDF_SOURCE_OPTIONS,
        );
        const signedHealthyResult = await openDocumentPaths([signedHealthySource]);
        expect(signedHealthyResult).toMatchObject({
            kind: 'pdf',
            originalPath: signedHealthySource,
        });
        expect(signedHealthyResult).not.toHaveProperty('requiresSaveAsOnFirstSave');
        expect(probeInputs).toEqual([]);

        // (c) Unsigned + damaged xref (normalized): probe returns false, does NOT set requiresSaveAsOnFirstSave.
        probeSignedOverride.run = async () => false;
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: new Blob([rewrittenBytes]) });
        const unsignedDamagedSource = await browserDocumentStore.createStoredDocument(
            'unsigned-damaged.pdf',
            originalBytes,
            PDF_SOURCE_OPTIONS,
        );
        const unsignedDamagedResult = await openDocumentPaths([unsignedDamagedSource]);
        expect(unsignedDamagedResult).toMatchObject({
            kind: 'pdf',
            originalPath: unsignedDamagedSource,
        });
        expect(unsignedDamagedResult).not.toHaveProperty('requiresSaveAsOnFirstSave');

        // (e) Signed + encrypted: probes decrypted bytes before normalize and sets both wasEncrypted and requiresSaveAsOnFirstSave.
        probeInputs.length = 0;
        probeSignedOverride.run = async (input) => {
            probeInputs.push(input instanceof Blob ? new Uint8Array(await input.arrayBuffer()) : input.slice());
            return true;
        };
        engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult());
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: null });
        const signedEncryptedSource = await browserDocumentStore.createStoredDocument(
            'signed-encrypted.pdf',
            ENCRYPTED_PDF,
            PDF_SOURCE_OPTIONS,
        );
        const signedEncryptedResult = await openDocumentPaths([signedEncryptedSource], undefined, { password: 'secret' });
        expect(signedEncryptedResult).toMatchObject({
            kind: 'pdf',
            originalPath: signedEncryptedSource,
            wasEncrypted: true,
            requiresSaveAsOnFirstSave: true,
        });
        expect(probeInputs).toEqual([DECRYPTED_PDF]);

        // Unsigned + encrypted: decrypted bytes probe unsigned -> wasEncrypted without requiresSaveAsOnFirstSave.
        probeSignedOverride.run = async () => false;
        engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult());
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: null });
        const unsignedEncryptedSource = await browserDocumentStore.createStoredDocument(
            'unsigned-encrypted.pdf',
            ENCRYPTED_PDF,
            PDF_SOURCE_OPTIONS,
        );
        const unsignedEncryptedResult = await openDocumentPaths([unsignedEncryptedSource], undefined, { password: 'secret' });
        expect(unsignedEncryptedResult).toMatchObject({
            kind: 'pdf',
            originalPath: unsignedEncryptedSource,
            wasEncrypted: true,
        });
        expect(unsignedEncryptedResult).not.toHaveProperty('requiresSaveAsOnFirstSave');

        // Signed + encrypted + repairable: carries one unlocked Blob across admission and pre-normalization signature probe,
        // writes the repaired bytes, and sets both wasEncrypted and requiresSaveAsOnFirstSave.
        const admissionInputs: unknown[] = [];
        const rawProbeInputs: unknown[] = [];
        probeSignedOverride.run = async (input) => {
            rawProbeInputs.push(input);
            return true;
        };
        engineRun.mockResolvedValueOnce(decryptRewrittenEngineResult(DECRYPTED_PDF));
        normalizeAppendBaseRun.mockImplementationOnce(async (input) => {
            admissionInputs.push(input);
            return { output: new Blob([rewrittenBytes], { type: 'application/pdf' }) };
        });
        const signedEncryptedRepairableSource = await browserDocumentStore.createStoredDocument(
            'signed-encrypted-repairable.pdf',
            ENCRYPTED_PDF,
            PDF_SOURCE_OPTIONS,
        );
        const signedEncryptedRepairableResult = await openDocumentPaths([signedEncryptedRepairableSource], undefined, {
            password: 'secret',
        });
        expect(signedEncryptedRepairableResult).toMatchObject({
            kind: 'pdf',
            originalPath: signedEncryptedRepairableSource,
            wasEncrypted: true,
            requiresSaveAsOnFirstSave: true,
        });
        expect(admissionInputs[0]).toBeInstanceOf(Blob);
        expect(rawProbeInputs[0]).toBe(admissionInputs[0]);
        expect(new Uint8Array(await (rawProbeInputs[0] as Blob).arrayBuffer())).toEqual(DECRYPTED_PDF);
        await expect(browserDocumentStore.read((signedEncryptedRepairableResult as { workingPath: string }).workingPath)).resolves.toEqual(
            rewrittenBytes,
        );
    });

    it('rejects browser Save As overwriting a protected signed original handle (isSameEntry) and succeeds to a different handle', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const { savePdfAsFromWorkingCopy } = await import('@app/platform/browser-api/browserSaveTargets');
        const originalBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n');
        const rewrittenBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Rewritten true >>\nendobj\n%%EOF\n');
        let storedOriginalBytes = originalBytes.slice();
        const originalCreateWritable = vi.fn(async () => ({
            write: vi.fn(async (chunk: BlobPart) => {
                storedOriginalBytes = new Uint8Array(await new Blob([chunk]).arrayBuffer());
            }),
            close: vi.fn(async () => undefined),
            abort: vi.fn(async () => undefined),
        }));
        const originalHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'signed-original.pdf',
                getFile: async () => new File([storedOriginalBytes], 'signed-original.pdf', { type: 'application/pdf', lastModified: 100 }),
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: originalCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;

        const aliasHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'signed-original.pdf',
                getFile: async () => new File([storedOriginalBytes], 'signed-original.pdf', { type: 'application/pdf', lastModified: 100 }),
                isSameEntry: async (other) => other === originalHandle,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: originalCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;

        let savedCopyBytes = new Uint8Array();
        const copyHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'signed-copy.pdf',
                getFile: async () => new File([savedCopyBytes], 'signed-copy.pdf', { type: 'application/pdf', lastModified: 200 }),
                isSameEntry: async () => false,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: vi.fn(async () => ({
                    write: vi.fn(async (chunk: BlobPart) => {
                        savedCopyBytes = new Uint8Array(await new Blob([chunk]).arrayBuffer());
                    }),
                    close: vi.fn(async () => undefined),
                    abort: vi.fn(async () => undefined),
                })),
            },
        ) as unknown as FileSystemFileHandle;

        probeSignedOverride.run = async () => true;
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: new Blob([rewrittenBytes]) });
        const sourceRef = await browserDocumentStore.createStoredDocument('signed-original.pdf', originalBytes, {
            ...PDF_SOURCE_OPTIONS,
            saveHandle: originalHandle,
            storageMode: 'handle',
        });
        const opened = await openDocumentPaths([sourceRef]);
        expect(opened).toMatchObject({ kind: 'pdf', originalPath: sourceRef, requiresSaveAsOnFirstSave: true });
        const workingPath = (opened as { workingPath: import('@contracts/documentRef').TDocumentRef }).workingPath;

        const pickerMock = vi
            .fn<() => Promise<FileSystemFileHandle>>()
            .mockResolvedValueOnce(aliasHandle)
            .mockResolvedValueOnce(copyHandle);
        vi.stubGlobal('window', { showSaveFilePicker: pickerMock });

        try {
            const { getBrowserProtectedSignedOriginal } = await import('@app/platform/browser-api/browserWorkingCopyDecrypt');
            expect(getBrowserProtectedSignedOriginal(workingPath)).not.toBeNull();
            const revision = await browserDocumentStore.getDocumentRevision(workingPath);

            // Picking a handle with isSameEntry(originalHandle) === true must be rejected without writing to the original handle.
            await expect(
                savePdfAsFromWorkingCopy(workingPath, undefined, { expectedDocumentRevisionToken: revision.token }),
            ).rejects.toThrow('Cannot overwrite the signed original PDF');
            expect(originalCreateWritable).not.toHaveBeenCalled();
            expect(storedOriginalBytes).toEqual(originalBytes);

            // Picking a different handle succeeds, leaves the original untouched, and clears the protected-original guard.
            engineRun.mockResolvedValueOnce({ report: { pageCount: 1, warnings: [] } });
            const savedRef = await savePdfAsFromWorkingCopy(workingPath, undefined, { expectedDocumentRevisionToken: revision.token });
            expect(savedRef).toBeTruthy();
            expect(originalCreateWritable).not.toHaveBeenCalled();
            expect(storedOriginalBytes).toEqual(originalBytes);
            expect(savedCopyBytes).toEqual(rewrittenBytes);
            // The old working copy keeps its protection until retired so a crash before adoption cannot unmask the signed original.
            expect(getBrowserProtectedSignedOriginal(workingPath)).not.toBeNull();
            expect(getBrowserProtectedSignedOriginal(savedRef!)).toBeNull();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('refuses plain fallback on under-limit too-large decrypt failure when /Encrypt marker is present, while allowing plaintext PDFs', async () => {
        const { browserDocumentStore } = await loadService();
        const { decryptBrowserWorkingCopy } = await import('@app/platform/browser-api/browserWorkingCopyDecrypt');
        const encryptedTrailerBytes = new TextEncoder().encode(
            '%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R /Encrypt 2 0 R >>\n%%EOF\n',
        );
        const plainBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n');

        const encryptedRef = await browserDocumentStore.createStoredDocument(
            'struct-limit-encrypted.pdf',
            encryptedTrailerBytes,
            PDF_SOURCE_OPTIONS,
        );
        const plainRef = await browserDocumentStore.createStoredDocument('struct-limit-plain.pdf', plainBytes, PDF_SOURCE_OPTIONS);

        engineRun.mockRejectedValue(engineError('too-large', 'PDF exceeded structural xref object budget'));
        try {
            const encryptedOutcome = await decryptBrowserWorkingCopy(encryptedRef, undefined, { fileName: 'struct-limit-encrypted.pdf' });
            expect(encryptedOutcome).toEqual({ outcome: 'unsupported', wasEncrypted: true });

            const plainOutcome = await decryptBrowserWorkingCopy(plainRef, undefined, { fileName: 'struct-limit-plain.pdf' });
            expect(plainOutcome).toEqual({ outcome: 'plain', wasEncrypted: false });
        } finally {
            engineRun.mockReset();
            engineRun.mockImplementation(defaultEngineImpl);
        }
    });

    it('refuses a 0-byte PDF as empty-pdf during browser open without invoking the engine', async () => {
        const { browserDocumentStore } = await loadService();
        const { decryptBrowserWorkingCopy } = await import('@app/platform/browser-api/browserWorkingCopyDecrypt');
        const emptyRef = await browserDocumentStore.createStoredDocument('empty.pdf', new Uint8Array(), PDF_SOURCE_OPTIONS);
        engineRun.mockClear();
        await expect(decryptBrowserWorkingCopy(emptyRef, undefined, { fileName: 'empty.pdf' })).rejects.toMatchObject({
            name: 'DocumentOpenRefusalError',
            code: 'empty-pdf',
            fileName: 'empty.pdf',
        });
        expect(engineRun).not.toHaveBeenCalled();
    });

    it('probes structural signature with conformance-repair retry and fails closed when inconclusive', async () => {
        const { probeBrowserPdfSignedOrInconclusive } = await import('@app/platform/browser-api/browserPdfAppendBase');
        const { SerializableError } = await import('@contracts/serializableError');
        const rawBytes = new TextEncoder().encode('%PDF-1.7\ndamaged-original\n%%EOF\n');
        const repairedBytes = new TextEncoder().encode('%PDF-1.7\nrepaired-for-conformance\n%%EOF\n');
        const factsResult = (isSigned: boolean) => ({
            output: null,
            report: {
                pageCount: 0,
                bytes: 0,
                data: {
                    isSigned,
                    isEncrypted: false,
                    isTagged: false,
                    hasAcroForm: isSigned,
                    hasXfa: false,
                    hasAcroFormFields: null,
                    needsRendering: null,
                    pdfaLevel: null,
                    pdfaMetadataReason: 'absent',
                },
                appended: false,
            },
        });
        const structureRepairCalls = () => engineRun.mock.calls.filter(([job]) => (job as { kind?: string }).kind === 'pdf-structure');

        // 1. Direct structural read succeeds without invoking conformance-repair.
        engineRun.mockReset().mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                return factsResult(false);
            }
            return { output: new Blob([repairedBytes]) };
        });
        await expect(probeBrowserPdfSignedOrInconclusive(rawBytes)).resolves.toBe(false);
        expect(structureRepairCalls()).toEqual([]);

        // 2. Structural failure retries on conformance-repair.
        let attempt = 0;
        engineRun.mockReset().mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                attempt += 1;
                if (attempt === 1) {
                    throw new SerializableError({ code: 'native-failure', message: 'corrupt xref' });
                }
                return factsResult(false);
            }
            return { output: new Blob([repairedBytes]) };
        });
        await expect(probeBrowserPdfSignedOrInconclusive(rawBytes)).resolves.toBe(false);
        expect(structureRepairCalls()).toHaveLength(1);
        expect(structureRepairCalls()[0]).toEqual([
            { kind: 'pdf-structure', options: { kind: 'conformance-repair' } },
            [expect.any(Blob)],
            expect.any(Object),
        ]);

        // 3. Signed damaged PDF: corrupt-xref -> conformance-repair -> isSigned: true.
        attempt = 0;
        engineRun.mockReset().mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                attempt += 1;
                if (attempt === 1) {
                    throw new SerializableError({ code: 'corrupt-xref', message: 'corrupt xref' });
                }
                return factsResult(true);
            }
            return { output: new Blob([repairedBytes]) };
        });
        await expect(probeBrowserPdfSignedOrInconclusive(rawBytes)).resolves.toBe(true);
        expect(structureRepairCalls()).toHaveLength(1);

        // 4. Inconclusive probe (conformance-repair fails) fails closed to true.
        engineRun.mockReset().mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                throw new SerializableError({ code: 'corrupt-xref', message: 'corrupt xref' });
            }
            throw new Error('unable to recover');
        });
        await expect(probeBrowserPdfSignedOrInconclusive(rawBytes)).resolves.toBe(true);
        expect(structureRepairCalls()).toHaveLength(1);

        // 5. AbortError is propagated, never swallowed.
        const controller = new AbortController();
        controller.abort(new DOMException('canceled', 'AbortError'));
        await expect(probeBrowserPdfSignedOrInconclusive(rawBytes, { signal: controller.signal })).rejects.toMatchObject({
            name: 'AbortError',
        });

        // 6. When repairedFallback is supplied, probe reuses it instead of running conformance-repair a second time.
        attempt = 0;
        engineRun.mockReset().mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'conformance') {
                attempt += 1;
                if (attempt === 1) {
                    throw new SerializableError({ code: 'corrupt-xref', message: 'corrupt xref' });
                }
                return factsResult(false);
            }
            throw new Error('conformance-repair must not run twice when repairedFallback is provided');
        });
        await expect(probeBrowserPdfSignedOrInconclusive(rawBytes, { repairedFallback: new Blob([repairedBytes]) })).resolves.toBe(false);
        expect(structureRepairCalls()).toEqual([]);
    });

    it('checks conformance-repair pagesMissing only after repair succeeds and leaves healthy or refused files untouched', async () => {
        const actualAppendBase = await vi.importActual<typeof TAppendBase>('@app/platform/browser-api/browserPdfAppendBase');
        const originalBlob = new Blob([new TextEncoder().encode('%PDF-1.4\ndamaged\n%%EOF\n')], { type: 'application/pdf' });
        const rewrittenBlob = new Blob([new TextEncoder().encode('%PDF-1.4\nrewritten\n%%EOF\n')], { type: 'application/pdf' });
        const conformanceBlob = new Blob([new TextEncoder().encode('%PDF-1.4\nconformance\n%%EOF\n')], { type: 'application/pdf' });
        const admission = (verdict: 'appendable' | 'repairable', repairKind?: 'xref' | 'page-tree') => ({
            output: null,
            report: {
                pageCount: 1,
                bytes: 0,
                appended: false,
                data:
                    verdict === 'appendable'
                        ? {
                              format: 'evb-pdf-append-admission',
                              schemaVersion: 1,
                              verdict: 'appendable',
                              reason: null,
                          }
                        : {
                              format: 'evb-pdf-append-admission',
                              schemaVersion: 1,
                              verdict: 'repairable',
                              repairKind: repairKind ?? 'xref',
                              reason: 'damaged',
                          },
            },
        });

        // 1. Healthy file: zero rewrite and zero conformance-repair calls.
        engineRun.mockReset().mockResolvedValueOnce(admission('appendable'));
        await expect(actualAppendBase.normalizeBrowserPdfAppendBase(originalBlob)).resolves.toEqual({
            output: null,
            pagesMissing: false,
            conformanceRepaired: null,
        });
        expect(engineRun).toHaveBeenCalledTimes(1);

        // 2. Lossless xref repair: conformance-repair runs once on original and reports pagesMissing: false.
        engineRun
            .mockReset()
            .mockResolvedValueOnce(admission('repairable', 'xref'))
            .mockResolvedValueOnce({ output: rewrittenBlob, report: { pageCount: 2, warnings: [] } })
            .mockResolvedValueOnce(admission('appendable'))
            .mockResolvedValueOnce({ output: conformanceBlob, report: { pageCount: 2, warnings: ['rebuilt'], pagesMissing: false } });
        await expect(actualAppendBase.normalizeBrowserPdfAppendBase(originalBlob)).resolves.toEqual({
            output: rewrittenBlob,
            pagesMissing: false,
            conformanceRepaired: conformanceBlob,
        });
        expect(engineRun.mock.calls[3]).toEqual([{ kind: 'pdf-structure', options: { kind: 'conformance-repair' } }, [originalBlob]]);

        // 3. Incomplete page-tree repair: conformance-repair runs after repairPageTreeFile and reports pagesMissing: true.
        engineRun
            .mockReset()
            .mockResolvedValueOnce(admission('repairable', 'page-tree'))
            .mockResolvedValueOnce({ output: rewrittenBlob, report: { pageCount: 1, bytes: 0, appended: false, data: {} } })
            .mockResolvedValueOnce(admission('appendable'))
            .mockResolvedValueOnce({ output: conformanceBlob, report: { pageCount: 1, warnings: ['mended'], pagesMissing: true } });
        await expect(actualAppendBase.normalizeBrowserPdfAppendBase(originalBlob)).resolves.toEqual({
            output: rewrittenBlob,
            pagesMissing: true,
            conformanceRepaired: conformanceBlob,
        });

        // 4. Refused damaged file (no-pages): throws refusal without invoking conformance-repair.
        engineRun
            .mockReset()
            .mockResolvedValueOnce(admission('repairable', 'page-tree'))
            .mockRejectedValueOnce(engineError('no-pages', 'No pages left'));
        await expect(actualAppendBase.normalizeBrowserPdfAppendBase(originalBlob)).rejects.toMatchObject({ code: 'no-pages' });
        expect(engineRun).toHaveBeenCalledTimes(2);
    });

    it('protects an incomplete repaired original from plain Save and Save As while letting healthy files save in place', async () => {
        const { browserDocumentStore, openDocumentPaths } = await loadService();
        const { savePdfAsFromWorkingCopy, saveWorkingBytesToSource, saveWorkingBytesToSourceStructured } =
            await import('@app/platform/browser-api/browserSaveTargets');
        const { inheritBrowserProtectedOriginal, isBrowserProtectedIncompleteOriginal, isBrowserProtectedSignedOriginal } =
            await import('@app/platform/browser/browserSignedOriginalProtection');
        const { getRepairedPdfName } = await import('@app/platform/browser-api/browserFileName');

        expect(getRepairedPdfName('report.pdf')).toBe('report-repaired.pdf');
        expect(getRepairedPdfName('report.2024')).toBe('report.2024-repaired.pdf');

        const originalBytes = new TextEncoder().encode('%PDF-1.4\noriginal-damaged-2-pages\n%%EOF\n');
        const repairedBytes = new TextEncoder().encode('%PDF-1.4\nrepaired-1-page\n%%EOF\n');
        const editedBytes = new TextEncoder().encode('%PDF-1.4\nedited-1-page\n%%EOF\n');
        let storedOriginal = originalBytes.slice();
        const originalCreateWritable = vi.fn(async () => ({
            write: vi.fn(async (chunk: BlobPart) => {
                storedOriginal = new Uint8Array(await new Blob([chunk]).arrayBuffer());
            }),
            close: vi.fn(async () => undefined),
            abort: vi.fn(async () => undefined),
        }));
        const originalHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'damaged.pdf',
                getFile: async () => new File([storedOriginal], 'damaged.pdf', { type: 'application/pdf', lastModified: 100 }),
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: originalCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;
        const aliasHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'damaged.pdf',
                getFile: async () => new File([storedOriginal], 'damaged.pdf', { type: 'application/pdf', lastModified: 100 }),
                isSameEntry: async (other) => other === originalHandle,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: originalCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;
        let savedCopyBytes = new Uint8Array();
        const copyHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'damaged-repaired.pdf',
                getFile: async () => new File([savedCopyBytes], 'damaged-repaired.pdf', { type: 'application/pdf', lastModified: 200 }),
                isSameEntry: async () => false,
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: vi.fn(async () => ({
                    write: vi.fn(async (chunk: BlobPart) => {
                        savedCopyBytes = new Uint8Array(await new Blob([chunk]).arrayBuffer());
                    }),
                    close: vi.fn(async () => undefined),
                    abort: vi.fn(async () => undefined),
                })),
            },
        ) as unknown as FileSystemFileHandle;

        // 1. Unsigned incomplete repaired file: flags pagesMissing + requiresSaveAsOnFirstSave, signed=false, incomplete=true.
        probeSignedOverride.run = async () => false;
        normalizeAppendBaseRun.mockResolvedValueOnce({
            output: new Blob([repairedBytes]),
            pagesMissing: true,
            conformanceRepaired: new Blob([repairedBytes]),
        });
        const damagedSource = await browserDocumentStore.createStoredDocument('damaged.pdf', originalBytes, {
            ...PDF_SOURCE_OPTIONS,
            saveHandle: originalHandle,
            storageMode: 'handle',
        });
        const openedDamaged = await openDocumentPaths([damagedSource]);
        expect(openedDamaged).toMatchObject({
            kind: 'pdf',
            originalPath: damagedSource,
            requiresSaveAsOnFirstSave: true,
            pagesMissing: true,
        });
        const damagedWorking = (openedDamaged as { workingPath: import('@contracts/documentRef').TDocumentRef }).workingPath;
        expect(isBrowserProtectedIncompleteOriginal(damagedWorking)).toBe(true);
        expect(isBrowserProtectedSignedOriginal(damagedWorking)).toBe(false);

        const rev = await browserDocumentStore.getDocumentRevision(damagedWorking);
        await browserDocumentStore.write(damagedWorking, editedBytes, { expectedDocumentRevisionToken: rev.token });
        const editedRev = await browserDocumentStore.getDocumentRevision(damagedWorking);

        // Plain Save (both direct and structured) refuses with the general message (never signed) and leaves original unchanged.
        await expect(saveWorkingBytesToSource(damagedWorking, { expectedDocumentRevisionToken: editedRev.token })).rejects.toThrow(
            'Cannot overwrite the original PDF with a copy; choose a different file location.',
        );
        const structured = await saveWorkingBytesToSourceStructured(damagedWorking, { expectedDocumentRevisionToken: editedRev.token });
        expect(structured).toMatchObject({
            ok: false,
            externalWriteCommitted: false,
            message: 'Cannot overwrite the original PDF with a copy; choose a different file location.',
        });
        expect(structured.ok === false && structured.message).not.toMatch(/signed/iu);
        expect(originalCreateWritable).not.toHaveBeenCalled();
        expect(storedOriginal).toEqual(originalBytes);

        // Save As proposes `<stem>-repaired.pdf`, refuses original handle with general message, succeeds to a new handle.
        const pickerOptions: Array<{ suggestedName?: string }> = [];
        const pickerMock = vi
            .fn<(opts?: { suggestedName?: string }) => Promise<FileSystemFileHandle>>()
            .mockImplementationOnce(async (opts) => {
                pickerOptions.push(opts ?? {});
                return aliasHandle;
            })
            .mockImplementationOnce(async (opts) => {
                pickerOptions.push(opts ?? {});
                return copyHandle;
            });
        const previousWindow = globalThis.window;
        vi.stubGlobal('window', { localStorage: new MemoryStorage(), showSaveFilePicker: pickerMock });
        try {
            await expect(
                savePdfAsFromWorkingCopy(damagedWorking, undefined, { expectedDocumentRevisionToken: editedRev.token }),
            ).rejects.toThrow('Cannot overwrite the original PDF with a copy; choose a different file location.');
            expect(pickerOptions[0]?.suggestedName).toBe('damaged-repaired.pdf');
            expect(originalCreateWritable).not.toHaveBeenCalled();

            engineRun.mockResolvedValueOnce({ report: { pageCount: 1, warnings: [] } });
            const savedRef = await savePdfAsFromWorkingCopy(damagedWorking, undefined, {
                expectedDocumentRevisionToken: editedRev.token,
            });
            expect(savedRef).toBeTruthy();
            expect(storedOriginal).toEqual(originalBytes);
            expect(savedCopyBytes).toEqual(editedBytes);
            expect(isBrowserProtectedIncompleteOriginal(savedRef!)).toBe(false);
        } finally {
            vi.stubGlobal('window', previousWindow);
        }

        // 2. Non-handle original (OPFS Recent / Android destination): direct saveWorkingBytesToSource also refuses before saving.
        const opfsSource = await browserDocumentStore.createStoredDocument('android-or-opfs.pdf', originalBytes, PDF_SOURCE_OPTIONS);
        probeSignedOverride.run = async () => false;
        normalizeAppendBaseRun.mockResolvedValueOnce({
            output: new Blob([repairedBytes]),
            pagesMissing: true,
            conformanceRepaired: new Blob([repairedBytes]),
        });
        const openedOpfs = await openDocumentPaths([opfsSource]);
        const opfsWorking = (openedOpfs as { workingPath: import('@contracts/documentRef').TDocumentRef }).workingPath;
        await expect(saveWorkingBytesToSource(opfsWorking)).rejects.toThrow(
            'Cannot overwrite the original PDF with a copy; choose a different file location.',
        );
        // Forking inherits the same incomplete, unsigned protection record.
        const forkedWorking = await browserDocumentStore.cloneAsWorkingCopy(opfsWorking);
        await inheritBrowserProtectedOriginal(forkedWorking, opfsWorking, opfsSource);
        expect(isBrowserProtectedIncompleteOriginal(forkedWorking)).toBe(true);
        expect(isBrowserProtectedSignedOriginal(forkedWorking)).toBe(false);

        // 3. Healthy file: no pagesMissing, no requiresSaveAsOnFirstSave, plain Save writes to handle in place.
        let healthyStored = originalBytes.slice();
        const healthyCreateWritable = vi.fn(async () => {
            let pending = new Uint8Array();
            return {
                write: vi.fn(async (chunk: BlobPart) => {
                    pending = new Uint8Array(await new Blob([chunk]).arrayBuffer());
                }),
                close: vi.fn(async () => {
                    healthyStored = pending;
                }),
                abort: vi.fn(async () => undefined),
            };
        });
        const healthyHandle = Object.assign(
            createFileSystemFileHandle({
                name: 'healthy.pdf',
                getFile: async () => new File([healthyStored], 'healthy.pdf', { type: 'application/pdf', lastModified: 300 }),
            }),
            {
                queryPermission: vi.fn(async () => 'granted'),
                createWritable: healthyCreateWritable,
            },
        ) as unknown as FileSystemFileHandle;
        normalizeAppendBaseRun.mockResolvedValueOnce({ output: null, pagesMissing: false, conformanceRepaired: null });
        const healthySource = await browserDocumentStore.registerFile(
            new File([healthyStored], 'healthy.pdf', { type: 'application/pdf', lastModified: 300 }),
            { saveHandle: healthyHandle },
        );
        const openedHealthy = await openDocumentPaths([healthySource]);
        expect(openedHealthy).toMatchObject({ kind: 'pdf', originalPath: healthySource });
        expect(openedHealthy).not.toHaveProperty('requiresSaveAsOnFirstSave');
        expect(openedHealthy).not.toHaveProperty('pagesMissing');
        const healthyWorking = (openedHealthy as { workingPath: import('@contracts/documentRef').TDocumentRef }).workingPath;
        expect(isBrowserProtectedIncompleteOriginal(healthyWorking)).toBe(false);
        const healthyRev = await browserDocumentStore.getDocumentRevision(healthyWorking);
        await browserDocumentStore.write(healthyWorking, editedBytes, { expectedDocumentRevisionToken: healthyRev.token });
        const healthyEditedRev = await browserDocumentStore.getDocumentRevision(healthyWorking);
        await expect(
            saveWorkingBytesToSource(healthyWorking, { expectedDocumentRevisionToken: healthyEditedRev.token }),
        ).resolves.toBeTruthy();
        expect(healthyCreateWritable).toHaveBeenCalledOnce();
        expect(healthyStored).toEqual(editedBytes);
    });
});

// The Chrome extension's viewer page downloads the document it was launched with straight into the store.
describe('Chrome extension launch', () => {
    const DOCUMENT_URL = 'https://papers.example/download?id=7';
    const CHUNK_SIZES = [1, 700, 65_536, 300_000, 7, 131_072];

    beforeEach(() => {
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
        vi.stubGlobal('window', { localStorage: new MemoryStorage() });
        vi.stubGlobal('document', { cookie: '' });
        serviceState.store = new BrowserDocumentStore();
        normalizeAppendBaseRun.mockReset();
        normalizeAppendBaseRun.mockResolvedValue({ output: null });
        engineRun.mockReset();
        engineRun.mockImplementation(defaultEngineImpl);
        const viewerUrl = new URL(createBrowserExtensionViewerUrl('chrome-extension://evb-viewer-test/', DOCUMENT_URL));
        vi.stubGlobal('location', viewerUrl);
        const history = { state: null as unknown, replaceState: (state: unknown) => void (history.state = state) };
        vi.stubGlobal('history', history);
    });

    afterEach(async () => {
        vi.unstubAllGlobals();
        await closeStoreDocuments();
    });

    // A document-sized deep equality would compare element by element.
    const sameBytes = (left: Uint8Array, right: Uint8Array) => Buffer.from(left).equals(Buffer.from(right));

    /**
     * The durable store on disk, recording each write into a document's revision file and how much was written. As
     * the origin private file system does, it refuses to remove a directory while a file in it is open. `failManifest`
     * makes the next manifest write report failure after it replaced the manifest, as a failed flush does.
     */
    async function recordingStore() {
        const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'extension-launch-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const port = createNodeStorePort(root);
        const writes: number[] = [];
        const opened = new Map<string, number>();
        let manifestFault = false;
        const open = port.open.bind(port);
        const recorded = {
            ...port,
            open: async (path: string) => {
                const file = await open(path);
                opened.set(path, (opened.get(path) ?? 0) + 1);
                const close = async () => {
                    await file.close();
                    opened.set(path, opened.get(path)! - 1);
                };
                if (!/\/r\d+\.pdf$/u.test(path)) {
                    return { ...file, close };
                }
                return {
                    ...file,
                    close,
                    writeAt: async (offset: number, bytes: Uint8Array) => {
                        await file.writeAt(offset, bytes);
                        writes.push(bytes.byteLength);
                    },
                };
            },
            remove: async (path: string) => {
                if ([...opened].some(([file, count]) => count > 0 && (file === path || file.startsWith(`${path}/`)))) {
                    throw new DOMException('A file in it is open', 'NoModificationAllowedError');
                }
                await port.remove(path);
            },
            writeAtomic: async (path: string, bytes: Uint8Array) => {
                await port.writeAtomic(path, bytes);
                if (manifestFault && path.endsWith('/manifest.json')) {
                    manifestFault = false;
                    throw new DOMException('The manifest could not be flushed', 'InvalidStateError');
                }
            },
        };
        const durable = { port: recorded, publication: browserPublication };
        vi.spyOn(serviceState.store!, 'stores').mockResolvedValue({
            durable,
            memory: { port: createMemoryStorePort(), publication: browserPublication },
        });
        const manifests = async () =>
            (
                await Promise.all(
                    (await port.list('documents')).map(async (id) => (await port.list(`documents/${id}`)).includes('manifest.json')),
                )
            ).filter(Boolean).length;
        return {
            writes,
            written: () => writes.reduce((total, size) => total + size, 0),
            manifests,
            documents: () => port.list('documents'),
            failManifest: () => void (manifestFault = true),
        };
    }

    /** A response body served in uneven network chunks as the reader asks for them; `fail` errors it at that offset. */
    function servedBody(bytes: Uint8Array, written: () => number, fail?: number) {
        let offset = 0;
        let chunk = 0;
        let mostHeld = 0;
        let cancelled = false;
        const body = new ReadableStream<Uint8Array>({
            cancel() {
                cancelled = true;
            },
            pull(controller) {
                mostHeld = Math.max(mostHeld, offset - written());
                if (fail !== undefined && offset >= fail) {
                    controller.error(new TypeError('network error'));
                    return;
                }
                if (offset === bytes.byteLength) {
                    controller.close();
                    return;
                }
                const size = CHUNK_SIZES[chunk++ % CHUNK_SIZES.length]!;
                controller.enqueue(bytes.slice(offset, offset + size));
                offset = Math.min(bytes.byteLength, offset + size);
            },
        });
        return { body, mostHeld: () => mostHeld, cancelled: () => cancelled };
    }

    function serve(body: ReadableStream<Uint8Array>, headers: Record<string, string> = {}, status = 200) {
        const fetchMock = vi.fn(async () => new Response(body, { headers, status }));
        vi.stubGlobal('fetch', fetchMock);
        return fetchMock;
    }

    function chromeRuntime() {
        const sendMessage = vi.fn(async () => true);
        vi.stubGlobal('chrome', { runtime: { sendMessage } });
        return sendMessage;
    }

    async function runExtensionLaunch(prefetched?: { url: string; controller: AbortController; response: Promise<Response> }) {
        const { createBrowserExtensionLaunchSession } = await import('@app/platform/browserExtensionLaunch');
        const { openBrowserExtensionDocument } = await import('@app/platform/browser-api/openBrowserExtensionDocument');
        const session = createBrowserExtensionLaunchSession({ prefetched });
        const ref = await openBrowserExtensionDocument(session);
        return { session, ref };
    }

    it('streams a downloaded PDF into the store byte for byte, holding one batch of it at a time, and opens it from its file', async () => {
        const { BROWSER_DOCUMENT_CHUNK_SIZE } = await import('@app/platform/browserDocumentStore');
        const store = await recordingStore();
        const pdf = new TextEncoder().encode(`%PDF-1.7\n${'0123456789'.repeat(950_000)}\n%%EOF\n`);
        const served = servedBody(pdf, store.written);
        const fetchMock = serve(served.body, {
            'content-type': 'application/pdf',
            'content-disposition': 'attachment; filename="report.pdf"',
        });
        const sendMessage = chromeRuntime();

        const { session, ref } = await runExtensionLaunch();

        expect(fetchMock).toHaveBeenCalledWith(DOCUMENT_URL, { credentials: 'include', signal: expect.any(AbortSignal) });
        expect(sendMessage).not.toHaveBeenCalled();
        expect(ref).not.toBeNull();
        expect(history.state).toBeNull();
        session.markOpened(ref!);
        expect((history.state as { evbExtensionDocument: string }).evbExtensionDocument).toBe(ref);
        const entry = await serviceState.store!.requireEntry(ref!);
        expect(entry).toMatchObject({ kind: 'source', fileName: 'report.pdf', mimeType: 'application/pdf' });
        expect(sameBytes(await serviceState.store!.read(ref!, { maxBytes: pdf.byteLength }), pdf)).toBe(true);
        expect(entry.doc!.state()).toMatchObject({ dirty: false });
        // Batches of at most one store chunk, and no more than about one batch held beyond what reached the store.
        expect(store.writes).toHaveLength(Math.ceil(pdf.byteLength / BROWSER_DOCUMENT_CHUNK_SIZE));
        expect(Math.max(...store.writes)).toBeLessThanOrEqual(BROWSER_DOCUMENT_CHUNK_SIZE);
        expect(served.mostHeld()).toBeLessThanOrEqual(BROWSER_DOCUMENT_CHUNK_SIZE + 2 * Math.max(...CHUNK_SIZES));

        // Opening it as the workspace does hands the append admission the stored file, not bytes read into the window.
        const read = vi.spyOn(serviceState.store!, 'read');
        const { openDocumentPaths } = await loadService();
        const opened = await openDocumentPaths([ref!]);
        expect(opened).toMatchObject({ kind: 'pdf' });
        expect(read).not.toHaveBeenCalled();
        const [input] = normalizeAppendBaseRun.mock.calls[0]! as [unknown];
        expect(input).toBeInstanceOf(Blob);
        expect(sameBytes(new Uint8Array(await (input as Blob).arrayBuffer()), pdf)).toBe(true);
    });

    it('hands Chrome a response that is not a document, or one whose download fails part way, and keeps nothing of it', async () => {
        const store = await recordingStore();
        const sendMessage = chromeRuntime();
        serve(servedBody(new TextEncoder().encode('<!doctype html><title>Sign in</title>'), store.written).body, {
            'content-type': 'application/pdf',
        });
        await runExtensionLaunch();
        expect(sendMessage).toHaveBeenLastCalledWith({ type: expect.any(String), url: DOCUMENT_URL });

        // The connection drops after the first batch of it reached the store.
        const pdf = new TextEncoder().encode(`%PDF-1.7\n${'0123456789'.repeat(600_000)}`);
        serve(servedBody(pdf, store.written, 5_000_000).body, { 'content-type': 'application/pdf' });
        await runExtensionLaunch();
        expect(sendMessage).toHaveBeenCalledTimes(2);
        expect(history.state).toBeNull();
        expect(await store.manifests()).toBe(0);
        // Nor its directory.
        expect(store.writes).toHaveLength(1);
        expect(await store.documents()).toEqual([]);

        // The whole document arrives, and its first manifest replaces the old one but reports failure.
        store.failManifest();
        serve(servedBody(pdf, store.written).body, { 'content-type': 'application/pdf' });
        await runExtensionLaunch();
        expect(sendMessage).toHaveBeenCalledTimes(3);
        expect(history.state).toBeNull();
        expect(store.writes.length).toBeGreaterThan(1);
        // Neither its revision file, nor its manifest, nor its directory.
        expect(await store.manifests()).toBe(0);
        expect(await store.documents()).toEqual([]);
        expect(serviceState.store!.openEntries()).toEqual([]);
    });

    // A part of a PDF: 206 with its range.
    it.each([{ status: 206, headers: { 'content-range': 'bytes 0-4095/10000' } }])(
        'hands Chrome a $status response to a PDF, stops its download and keeps nothing of it ($headers)',
        async ({ status, headers }) => {
            const store = await recordingStore();
            const sendMessage = chromeRuntime();
            const range = new TextEncoder().encode(`%PDF-1.7\n${'0'.repeat(4086)}`);
            const served = servedBody(range, store.written);
            serve(served.body, { 'content-type': 'application/pdf', ...headers }, status);
            await runExtensionLaunch();
            expect(sendMessage).toHaveBeenCalledExactlyOnceWith({ type: expect.any(String), url: DOCUMENT_URL });
            expect(served.cancelled()).toBe(true);
            expect(history.state).toBeNull();
            expect(store.writes).toEqual([]);
            expect(await store.documents()).toEqual([]);
        },
    );

    it('consumes a prefetched HTTP response without issuing a second fetch and preserves magic-byte fallback', async () => {
        const store = await recordingStore();
        const sendMessage = chromeRuntime();
        const pdf = new TextEncoder().encode(`%PDF-1.7\n${'0123456789'.repeat(20_000)}\n%%EOF\n`);
        const served = servedBody(pdf, store.written);
        const fetchMock = vi.fn();
        vi.stubGlobal('fetch', fetchMock);

        const { session, ref } = await runExtensionLaunch({
            url: DOCUMENT_URL,
            controller: new AbortController(),
            response: Promise.resolve(
                new Response(served.body, {
                    headers: {
                        'content-type': 'application/pdf',
                        'content-disposition': 'inline; filename="prefetched.pdf"',
                    },
                    status: 200,
                }),
            ),
        });

        expect(fetchMock).not.toHaveBeenCalled();
        expect(sendMessage).not.toHaveBeenCalled();
        expect(ref).not.toBeNull();
        session.markOpened(ref!);
        const entry = await serviceState.store!.requireEntry(ref!);
        expect(entry).toMatchObject({ kind: 'source', fileName: 'prefetched.pdf', mimeType: 'application/pdf' });
        expect(sameBytes(await serviceState.store!.read(ref!, { maxBytes: pdf.byteLength }), pdf)).toBe(true);

        // A prefetched non-PDF HTML body is still sniffed, cancelled, and handed back to Chrome natively.
        history.replaceState(null, '');
        const htmlServed = servedBody(new TextEncoder().encode('<!doctype html><title>Sign in</title>'), store.written);
        await runExtensionLaunch({
            url: DOCUMENT_URL,
            controller: new AbortController(),
            response: Promise.resolve(
                new Response(htmlServed.body, {
                    headers: { 'content-type': 'application/pdf' },
                    status: 200,
                }),
            ),
        });
        expect(fetchMock).not.toHaveBeenCalled();
        expect(sendMessage).toHaveBeenCalledExactlyOnceWith({ type: expect.any(String), url: DOCUMENT_URL });
        expect(history.state).toBeNull();
    });

    it('supports explicit Open in Chrome hand-back and rejects the launch when Chrome refuses hand-back', async () => {
        const { createBrowserExtensionLaunchSession } = await import('@app/platform/browserExtensionLaunch');
        const { openBrowserExtensionDocument } = await import('@app/platform/browser-api/openBrowserExtensionDocument');
        await recordingStore();
        const sendMessage = chromeRuntime();
        const controller = new AbortController();
        const session = createBrowserExtensionLaunchSession({
            documentUrl: DOCUMENT_URL,
            rememberedRef: null,
            prefetched: {
                url: DOCUMENT_URL,
                controller,
                response: new Promise<Response>(() => {}),
            },
        });

        const runPromise = openBrowserExtensionDocument(session);
        const handedBack = await session.openInChrome();
        expect(handedBack).toBe(true);
        expect(controller.signal.aborted).toBe(true);
        expect(sendMessage).toHaveBeenCalledExactlyOnceWith({ type: expect.any(String), url: DOCUMENT_URL });
        expect(await session.document).toBeNull();
        expect(await runPromise).toBeNull();

        // When Chrome refuses hand-back after a download failure, the launch rejects so the tab reports failure.
        sendMessage.mockResolvedValueOnce(false);
        const failingPrefetch = Promise.reject(new TypeError('offline'));
        void failingPrefetch.catch(() => undefined);
        const failingSession = createBrowserExtensionLaunchSession({
            documentUrl: DOCUMENT_URL,
            rememberedRef: null,
            prefetched: {
                url: DOCUMENT_URL,
                controller: new AbortController(),
                response: failingPrefetch,
            },
        });
        await openBrowserExtensionDocument(failingSession);
        await expect(failingSession.document).rejects.toThrow('offline');
    });

    it('blocks automatic Chrome hand-back on download failure when another tab or dirty document is open (S4)', async () => {
        const { createBrowserExtensionLaunchSession, setBrowserExtensionAutoHandBackGuard } =
            await import('@app/platform/browserExtensionLaunch');
        const { openBrowserExtensionDocument } = await import('@app/platform/browser-api/openBrowserExtensionDocument');
        await recordingStore();
        const sendMessage = chromeRuntime();
        const cleanupGuard = setBrowserExtensionAutoHandBackGuard(() => false);
        try {
            const rejectedPrefetch = Promise.reject(new TypeError('server reset'));
            void rejectedPrefetch.catch(() => undefined);
            const session = createBrowserExtensionLaunchSession({
                documentUrl: DOCUMENT_URL,
                rememberedRef: null,
                prefetched: {
                    url: DOCUMENT_URL,
                    controller: new AbortController(),
                    response: rejectedPrefetch,
                },
            });
            await openBrowserExtensionDocument(session);
            expect(sendMessage).not.toHaveBeenCalled();
            await expect(session.document).rejects.toThrow('server reset');
        } finally {
            cleanupGuard();
        }
    });

    it('aborts an in-flight ReadableStream transfer cleanly on Cancel and Open in Chrome without leaving a stored copy', async () => {
        const { createBrowserExtensionLaunchSession } = await import('@app/platform/browserExtensionLaunch');
        const { openBrowserExtensionDocument } = await import('@app/platform/browser-api/openBrowserExtensionDocument');
        const store = await recordingStore();
        const sendMessage = chromeRuntime();
        const prefix = new TextEncoder().encode('%PDF-1.7\n');

        function createInFlightStream(signal: AbortSignal) {
            const firstPullStarted = Promise.withResolvers<void>();
            let streamCancelled = false;
            let pulledPrefix = false;
            const body = new ReadableStream<Uint8Array>({
                pull(controller) {
                    if (!pulledPrefix) {
                        pulledPrefix = true;
                        controller.enqueue(prefix);
                        firstPullStarted.resolve();
                        return;
                    }
                    return new Promise<void>((_resolve, reject) => {
                        if (signal.aborted) {
                            streamCancelled = true;
                            reject(new DOMException('aborted', 'AbortError'));
                            return;
                        }
                        signal.addEventListener(
                            'abort',
                            () => {
                                streamCancelled = true;
                                reject(new DOMException('aborted', 'AbortError'));
                            },
                            { once: true },
                        );
                    });
                },
                cancel() {
                    streamCancelled = true;
                },
            });
            return {
                body,
                firstPullStarted: firstPullStarted.promise,
                wasCancelled: () => streamCancelled,
            };
        }

        // Case 1: Cancel during active body stream pull.
        const cancelController = new AbortController();
        const cancelStream = createInFlightStream(cancelController.signal);
        const cancelSession = createBrowserExtensionLaunchSession({
            documentUrl: DOCUMENT_URL,
            rememberedRef: null,
            prefetched: {
                url: DOCUMENT_URL,
                controller: cancelController,
                response: Promise.resolve(
                    new Response(cancelStream.body, {
                        status: 200,
                        headers: {
                            'content-type': 'application/pdf',
                            'content-length': '65536',
                        },
                    }),
                ),
            },
        });
        const cancelRun = openBrowserExtensionDocument(cancelSession);
        await cancelStream.firstPullStarted;
        cancelSession.cancel();
        expect(await cancelRun).toBeNull();
        expect(await cancelSession.document).toBeNull();
        expect(cancelStream.wasCancelled()).toBe(true);
        expect(sendMessage).not.toHaveBeenCalled();
        expect(await store.documents()).toEqual([]);

        // Case 2: Explicit Open in Chrome during active body stream pull.
        const handBackController = new AbortController();
        const handBackStream = createInFlightStream(handBackController.signal);
        const handBackSession = createBrowserExtensionLaunchSession({
            documentUrl: DOCUMENT_URL,
            rememberedRef: null,
            prefetched: {
                url: DOCUMENT_URL,
                controller: handBackController,
                response: Promise.resolve(
                    new Response(handBackStream.body, {
                        status: 200,
                        headers: {
                            'content-type': 'application/pdf',
                            'content-length': '65536',
                        },
                    }),
                ),
            },
        });
        const handBackRun = openBrowserExtensionDocument(handBackSession);
        await handBackStream.firstPullStarted;
        expect(await handBackSession.openInChrome()).toBe(true);
        expect(await handBackRun).toBeNull();
        expect(await handBackSession.document).toBeNull();
        expect(handBackStream.wasCancelled()).toBe(true);
        expect(sendMessage).toHaveBeenCalledExactlyOnceWith({ type: expect.any(String), url: DOCUMENT_URL });
        expect(await store.documents()).toEqual([]);
    });

    it('enforces single-owner markOpened across recovery and removes settled unopened copies on discard/cancel', async () => {
        const {
            preserveBrowserExtensionLaunchForRecovery,
            readRememberedExtensionDocumentRef,
            startBrowserExtensionLaunch,
            takePendingBrowserExtensionLaunch,
        } = await import('@app/platform/browserExtensionLaunch');
        const { openBrowserExtensionDocument } = await import('@app/platform/browser-api/openBrowserExtensionDocument');
        const store = await recordingStore();
        const pdf = new TextEncoder().encode(`%PDF-1.7\n${'0123456789'.repeat(1_000)}\n%%EOF\n`);

        // 1. Revoked owner calling markOpened after recovery preservation must not write history state.
        serve(servedBody(pdf, store.written).body, { 'content-type': 'application/pdf' });
        const launchA = startBrowserExtensionLaunch()!;
        const oldOwner = Symbol('old-tab');
        const oldClaim = takePendingBrowserExtensionLaunch(oldOwner)!;
        const stagedA = preserveBrowserExtensionLaunchForRecovery()!;
        const refA = await openBrowserExtensionDocument(launchA);
        expect(refA).not.toBeNull();
        oldClaim.markOpened(refA!, oldOwner);
        expect(readRememberedExtensionDocumentRef()).toBeNull();
        // Discarding a settled preserved launch removes its unopened OPFS copy.
        stagedA.discard();
        await Promise.resolve();
        expect(await serviceState.store!.exists(refA!)).toBe(false);
        expect(stagedA.resume()).toBe(false);

        // 2. Cancelling a settled unopened launch also removes its OPFS copy, while an already-opened copy is preserved.
        serve(servedBody(pdf, store.written).body, { 'content-type': 'application/pdf' });
        const launchB = startBrowserExtensionLaunch()!;
        const refB = await openBrowserExtensionDocument(launchB);
        expect(refB).not.toBeNull();
        launchB.cancel();
        await Promise.resolve();
        expect(await serviceState.store!.exists(refB!)).toBe(false);

        serve(servedBody(pdf, store.written).body, { 'content-type': 'application/pdf' });
        const launchC = startBrowserExtensionLaunch()!;
        const ownerC = Symbol('owner-c');
        const claimC = takePendingBrowserExtensionLaunch(ownerC)!;
        const refC = await openBrowserExtensionDocument(launchC);
        expect(refC).not.toBeNull();
        claimC.markOpened(refC!, ownerC);
        expect(readRememberedExtensionDocumentRef()).toBe(refC);
        claimC.abort(ownerC);
        await Promise.resolve();
        expect(await serviceState.store!.exists(refC!)).toBe(true);
    });
});
