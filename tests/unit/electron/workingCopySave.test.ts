import { randomUUID } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IPdfValidationResult } from '@contracts/pdfConformance';

const loggerMock = vi.hoisted(() => ({
    warn: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    debug: vi.fn(),
}));

const VALID_PDF: IPdfValidationResult = {
    isValid: true,
    tool: 'native',
    errors: [],
    warnings: [],
};

vi.mock('electron', () => ({
    app: { getPath: vi.fn(() => tempRoot) },
    webContents: { fromId: vi.fn(() => undefined) },
}));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => loggerMock }));
vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    validatePdfFile: vi.fn(async () => VALID_PDF),
    validatePdfFileForSave: vi.fn(async () => VALID_PDF),
}));
vi.mock('@electron/features/documents/public/pdfSaveAsOptimization', () => ({
    optimizePdfForSaveAs: vi.fn(async () => null),
}));
vi.mock('@electron/features/documents/main/pdfSaveAsOptimization', () => ({
    optimizeLargePdfForOrdinarySave: vi.fn(async () => VALID_PDF),
    optimizePdfForSave: vi.fn(async () => VALID_PDF),
}));
vi.mock('@electron/pdf/pdfAppendBase', () => ({
    rewritePdfWithQpdf: vi.fn(async (sourcePath: string, outputPath: string) => {
        await copyFile(sourcePath, outputPath);
    }),
    normalizePdfAppendBase: vi.fn(async () => undefined),
    probePdfAppendAdmission: vi.fn(async () => ({ verdict: 'appendable', reason: null })),
}));
vi.mock('@electron/recentFiles', () => ({
    addRecentFile: vi.fn(async () => undefined),
}));
vi.mock('@electron/menu', () => ({
    updateRecentFilesMenu: vi.fn(),
}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPath: vi.fn(),
}));

const store = await import('@electron/file-access/documentStore');
const { handleFileSaveStructured } = await import('@electron/features/documents/main/workingCopySave');
const { saveDocxAs, savePdfAs } = await import('@electron/features/documents/main/documentSave.service');
const { addRecentFile } = await import('@electron/recentFiles');
const { getAppTempDirPath } = await import('@electron/utils/appTempDir');
const { resetPathValidatorCachesForTests } = await import('@electron/utils/pathValidator');

const ORIGINAL = new TextEncoder().encode('%PDF-1.7\noriginal bytes\n%%EOF\n');
const EDITED = new TextEncoder().encode('%PDF-1.7\nedited bytes\n%%EOF\n');

let tempRoot = '';
let testStoreRoot = '';

beforeEach(async () => {
    vi.clearAllMocks();
    tempRoot = await mkdtemp(join(tmpdir(), 'evb-working-copy-save-'));
    testStoreRoot = join(getAppTempDirPath(), `working-copy-save-${randomUUID()}`);
    await mkdir(testStoreRoot, { recursive: true });
    resetPathValidatorCachesForTests();
    await store.setDocumentStoreRootForTests(testStoreRoot);
});

afterEach(async () => {
    vi.restoreAllMocks();
    await store.setDocumentStoreRootForTests(null);
    resetPathValidatorCachesForTests();
    await rm(testStoreRoot, { recursive: true, force: true });
    await rm(tempRoot, { recursive: true, force: true });
});

describe('workingCopySave publication facts', () => {
    it('preserves externalWriteCommitted=true, pendingPublish, and refresh-failed warning when final manifest acknowledgement fails', async () => {
        const pdfPath = join(tempRoot, 'paper.pdf');
        await writeFile(pdfPath, ORIGINAL);
        const entry = await store.openDocumentFromFile(pdfPath, { ownerWebContentsId: 42 });
        const editedPath = join(tempRoot, 'edited.pdf');
        await writeFile(editedPath, EDITED);
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedPath }, 'write');

        const docStore = store.getDocumentStore();
        const realWriteAtomic = docStore.port.writeAtomic.bind(docStore.port);
        let sawStagedPendingPublish = false;
        let injectedAckFailure = false;
        vi.spyOn(docStore.port, 'writeAtomic').mockImplementation(async (target, bytes) => {
            if (target.endsWith('manifest.json')) {
                const parsed = JSON.parse(new TextDecoder().decode(bytes)) as { pendingPublish?: { witness?: string } };
                if (parsed.pendingPublish?.witness !== undefined) {
                    sawStagedPendingPublish = true;
                } else if (sawStagedPendingPublish && !injectedAckFailure) {
                    injectedAckFailure = true;
                    throw new Error('ENOSPC: manifest acknowledgement failed');
                }
            }
            return realWriteAtomic(target, bytes);
        });

        const result = await handleFileSaveStructured({ senderId: 42 }, entry.ref, {
            expectedDocumentRevisionToken: store.documentRevisionToken(entry),
        });

        expect(injectedAckFailure).toBe(true);
        expect(result).toEqual({
            ok: true,
            externalWriteCommitted: true,
            workingCopyRefreshed: false,
            documentRevision: expect.objectContaining({ token: store.documentRevisionToken(entry) }),
            validation: VALID_PDF,
            warning: {
                reason: 'refresh-failed',
                message: 'ENOSPC: manifest acknowledgement failed',
            },
        });
        expect(await readFile(pdfPath)).toEqual(Buffer.from(EDITED));
        expect(entry.doc.snapshot().pendingPublish).toMatchObject({
            destination: pdfPath,
            witness: expect.any(String),
        });
    });

    it('reports externalWriteCommitted=null and preserves pendingPublish when publish fails after staging completes', async () => {
        const pdfPath = join(tempRoot, 'unverified.pdf');
        await writeFile(pdfPath, ORIGINAL);
        const entry = await store.openDocumentFromFile(pdfPath, { ownerWebContentsId: 42 });
        const editedPath = join(tempRoot, 'edited.pdf');
        await writeFile(editedPath, EDITED);
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedPath }, 'write');

        const docStore = store.getDocumentStore();
        vi.spyOn(docStore.publication, 'publish').mockImplementation(async (_destination, _source, _expected, stage) => {
            await stage('file-v2:staged-witness');
            throw new Error('EIO: destination rename outcome unknown');
        });

        const result = await handleFileSaveStructured({ senderId: 42 }, entry.ref, {
            expectedDocumentRevisionToken: store.documentRevisionToken(entry),
        });

        expect(result).toEqual({
            ok: false,
            reason: 'write-failed',
            message: 'EIO: destination rename outcome unknown',
            externalWriteCommitted: null,
            validation: null,
        });
        expect(entry.doc.snapshot().pendingPublish).toMatchObject({
            destination: pdfPath,
            witness: 'file-v2:staged-witness',
        });
    });

    it('preserves original-changed and keptFilePath when conflict manifest cleanup fails', async () => {
        const pdfPath = join(tempRoot, 'conflict-kept.pdf');
        const keptPath = join(tempRoot, 'conflict-kept (original).pdf');
        await writeFile(pdfPath, ORIGINAL);
        const entry = await store.openDocumentFromFile(pdfPath, { ownerWebContentsId: 42 });
        const editedPath = join(tempRoot, 'edited.pdf');
        await writeFile(editedPath, EDITED);
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedPath }, 'write');

        const docStore = store.getDocumentStore();
        const realWriteAtomic = docStore.port.writeAtomic.bind(docStore.port);
        let failCleanup = false;
        vi.spyOn(docStore.port, 'writeAtomic').mockImplementation(async (target, bytes) => {
            if (failCleanup && target.endsWith('manifest.json')) {
                failCleanup = false;
                throw new Error('ENOSPC: conflict cleanup failed');
            }
            return realWriteAtomic(target, bytes);
        });
        vi.spyOn(docStore.publication, 'publish').mockImplementation(async (_destination, _source, _expected, stage) => {
            await stage('file-v2:staged-conflict');
            failCleanup = true;
            return { status: 'conflict', keptOriginal: keptPath };
        });

        const result = await handleFileSaveStructured({ senderId: 42 }, entry.ref, {
            expectedDocumentRevisionToken: store.documentRevisionToken(entry),
        });

        expect(result).toEqual({
            ok: false,
            reason: 'original-changed',
            keptFilePath: keptPath,
            externalWriteCommitted: false,
            validation: null,
        });
        expect(entry.doc.snapshot().pendingPublish).toMatchObject({
            destination: pdfPath,
            witness: 'file-v2:staged-conflict',
        });
    });

    it('still returns the saved Save As destination when addRecentFile fails with ENOSPC after commit', async () => {
        const originalPath = join(tempRoot, 'recent-orig.pdf');
        const copyPath = join(tempRoot, 'recent-copy.pdf');
        await writeFile(originalPath, ORIGINAL);
        const entry = await store.openDocumentFromFile(originalPath, { ownerWebContentsId: 42 });
        const editedPath = join(tempRoot, 'recent-edited.pdf');
        await writeFile(editedPath, EDITED);
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedPath }, 'write');

        vi.mocked(addRecentFile).mockRejectedValueOnce(new Error('ENOSPC: recent files write failed'));

        const savedRef = await savePdfAs(
            { senderId: 42, sender: {} as never, parentWindow: null },
            entry.ref,
            undefined,
            async () => copyPath,
            { expectedDocumentRevisionToken: store.documentRevisionToken(entry) },
        );

        expect(savedRef).toBe(copyPath);
        expect(await readFile(copyPath)).toEqual(Buffer.from(EDITED));
        expect(entry.originalPath).toBe(copyPath);
        expect(loggerMock.warn).toHaveBeenCalledWith(
            'Save As succeeded, but updating recent files failed',
            expect.objectContaining({ targetPath: copyPath }),
        );
    });

    it('keeps the document on its file when Save As writes the copy but cannot acknowledge it', async () => {
        const originalPath = join(tempRoot, 'unadopted-orig.pdf');
        const copyPath = join(tempRoot, 'unadopted-copy.pdf');
        await writeFile(originalPath, ORIGINAL);
        const entry = await store.openDocumentFromFile(originalPath, { ownerWebContentsId: 42 });
        const editedPath = join(tempRoot, 'unadopted-edited.pdf');
        await writeFile(editedPath, EDITED);
        await store.commitDocumentMutation(entry, store.documentRevisionToken(entry), { kind: 'rewrite', source: editedPath }, 'write');

        const docStore = store.getDocumentStore();
        const realWriteAtomic = docStore.port.writeAtomic.bind(docStore.port);
        let staged = false;
        let failed = false;
        vi.spyOn(docStore.port, 'writeAtomic').mockImplementation(async (target, bytes) => {
            if (target.endsWith('manifest.json')) {
                const parsed = JSON.parse(new TextDecoder().decode(bytes)) as { pendingPublish?: { witness?: string } };
                if (parsed.pendingPublish?.witness !== undefined) {
                    staged = true;
                } else if (staged && !failed) {
                    failed = true;
                    throw new Error('ENOSPC: Save As acknowledgement failed');
                }
            }
            return realWriteAtomic(target, bytes);
        });

        await expect(
            savePdfAs({ senderId: 42, sender: {} as never, parentWindow: null }, entry.ref, undefined, async () => copyPath, {
                expectedDocumentRevisionToken: store.documentRevisionToken(entry),
            }),
        ).rejects.toThrow(/was written, but document adoption failed/u);

        expect(await readFile(copyPath)).toEqual(Buffer.from(EDITED));
        expect(entry.originalPath).toBe(originalPath);
        expect(store.findWorkingCopyPathByOriginalPath(copyPath, 42)).toBeNull();
        expect(store.findWorkingCopyPathByOriginalPath(originalPath, 42)).toBe(entry.ref);
        expect(addRecentFile).not.toHaveBeenCalled();

        // The next Save still goes to the file the document was opened from.
        vi.mocked(docStore.port.writeAtomic).mockRestore();
        expect(await store.saveOpenDocument(entry, store.documentRevisionToken(entry))).toMatchObject({ status: 'saved' });
        expect(await readFile(originalPath)).toEqual(Buffer.from(EDITED));
        expect(entry.originalPath).toBe(originalPath);
    });

    it('suggests the original document basename when exporting DOCX from a managed working copy', async () => {
        const originalPath = join(tempRoot, 'Annual Report 2026.pdf');
        await writeFile(originalPath, ORIGINAL);
        const entry = await store.openDocumentFromFile(originalPath, { ownerWebContentsId: 42 });
        const capturedOptions: Array<{ defaultPath: string }> = [];
        const showSaveDialog = vi.fn(async (_context: unknown, options: { defaultPath: string }) => {
            capturedOptions.push({ defaultPath: options.defaultPath });
            return join(tempRoot, options.defaultPath);
        });
        const makeSender = (id: number) =>
            ({
                id,
                isDestroyed: () => false,
                on: vi.fn(),
            }) as never;

        const outPath = await saveDocxAs({ senderId: 42, sender: makeSender(42), parentWindow: null }, entry.ref, showSaveDialog);
        expect(capturedOptions).toEqual([{ defaultPath: 'Annual Report 2026.docx' }]);
        expect(outPath).toBe(join(tempRoot, 'Annual Report 2026.docx'));

        // A different window does not inherit this window's original path mapping.
        await saveDocxAs({ senderId: 99, sender: makeSender(99), parentWindow: null }, entry.ref, showSaveDialog);
        expect(capturedOptions[1]).toEqual({ defaultPath: 'document.docx' });

        // Empty path keeps the ocrText fallback.
        await saveDocxAs({ senderId: 42, sender: makeSender(42), parentWindow: null }, '', showSaveDialog);
        expect(capturedOptions[2]).toEqual({ defaultPath: 'ocrText.docx' });

        // Surrounding spaces in the original stem are preserved rather than trimmed away.
        const spacedOriginalPath = join(tempRoot, ' Annual Report .pdf');
        await writeFile(spacedOriginalPath, ORIGINAL);
        const spacedEntry = await store.openDocumentFromFile(spacedOriginalPath, { ownerWebContentsId: 42 });
        await saveDocxAs({ senderId: 42, sender: makeSender(42), parentWindow: null }, spacedEntry.ref, showSaveDialog);
        expect(capturedOptions[3]).toEqual({ defaultPath: ' Annual Report .docx' });
    });
});
