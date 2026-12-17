import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';
import type { IDocumentsDialogContext } from '@electron/features/documents/documentsContexts';

const mocks = vi.hoisted(() => ({
    analyzePdfConformancePath: vi.fn(),
    isPdfFileEncrypted: vi.fn(),
    decryptWorkingCopyWithWriter: vi.fn(),
    normalizePdfAppendBase: vi.fn(),
    probePdfAppendAdmission: vi.fn(),
    loggerWarn: vi.fn(),
}));

vi.mock('electron', () => ({
    app: { getPath: vi.fn(() => tempRoot) },
    webContents: { fromId: vi.fn(() => undefined) },
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: mocks.loggerWarn,
        error: vi.fn(),
    }),
}));
vi.mock('@electron/features/documents/main/pdfConformancePathAnalysis', () => ({
    analyzePdfConformancePath: (...args: unknown[]) => mocks.analyzePdfConformancePath(...args),
}));
vi.mock('@electron/file-access/isPdfFileEncrypted', () => ({
    isPdfFileEncrypted: (...args: unknown[]) => mocks.isPdfFileEncrypted(...args),
}));
vi.mock('@electron/file-access/workingCopyDecryption', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/file-access/workingCopyDecryption')>();
    return {
        ...actual,
        decryptWorkingCopyWithWriter: (...args: unknown[]) => mocks.decryptWorkingCopyWithWriter(...args),
    };
});
vi.mock('@electron/pdf/pdfAppendBase', () => ({
    normalizePdfAppendBase: (...args: unknown[]) => mocks.normalizePdfAppendBase(...args),
    probePdfAppendAdmission: (...args: unknown[]) => mocks.probePdfAppendAdmission(...args),
    rewritePdfWithQpdf: vi.fn(async () => undefined),
}));
vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    validatePdfFile: vi.fn(async () => ({ isValid: true, tool: 'native', errors: [], warnings: [] })),
}));
vi.mock('@electron/features/documents/public/pdfSaveAsOptimization', () => ({
    optimizePdfForSaveAs: vi.fn(async () => null),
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
const { openFileAsDocument } = await import('@electron/features/documents/main/documentWorkingCopyHandlers');
const { savePdfAs } = await import('@electron/features/documents/main/documentSave.service');
const { getAppTempDirPath } = await import('@electron/utils/appTempDir');
const { resetPathValidatorCachesForTests } = await import('@electron/utils/pathValidator');

const SAMPLE_PDF = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');

let tempRoot = '';
let testStoreRoot = '';

function conformanceProfile(isSigned: boolean) {
    return {
        isSigned,
        isEncrypted: false,
        isTagged: false,
        pdfaLevel: null,
        hasAcroForm: isSigned,
        hasXfa: false,
        canIncrementalSave: true,
        saveRestrictions: isSigned ? ['signed_original_requires_save_as'] : [],
    };
}

describe('desktop openFileAsDocument signed-original provenance (WS-08a)', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ws08a-unit-'));
        testStoreRoot = join(getAppTempDirPath(), `ws08a-unit-${randomUUID()}`);
        await mkdir(testStoreRoot, { recursive: true });
        resetPathValidatorCachesForTests();
        await store.setDocumentStoreRootForTests(testStoreRoot);
        mocks.isPdfFileEncrypted.mockResolvedValue(false);
        mocks.probePdfAppendAdmission.mockResolvedValue({ verdict: 'appendable', reason: null });
        mocks.normalizePdfAppendBase.mockResolvedValue(false);
        mocks.decryptWorkingCopyWithWriter.mockResolvedValue({
            outcome: 'plain',
            wasEncrypted: false,
            revision: null,
        });
        mocks.analyzePdfConformancePath.mockResolvedValue(conformanceProfile(false));
    });

    afterEach(async () => {
        await store.setDocumentStoreRootForTests(null);
        resetPathValidatorCachesForTests();
        await rm(testStoreRoot, { recursive: true, force: true });
        await rm(tempRoot, { recursive: true, force: true });
    });

    it('fails closed with requiresSaveAsOnFirstSave when the pre-rewrite signature probe is inconclusive', async () => {
        const pdfPath = join(tempRoot, 'inconclusive.pdf') as TOpenPath;
        await writeFile(pdfPath, SAMPLE_PDF);
        const repairableAdmission = { verdict: 'repairable' as const, repairKind: 'xref' as const, reason: 'damaged xref' };
        mocks.probePdfAppendAdmission.mockResolvedValueOnce(repairableAdmission);
        mocks.normalizePdfAppendBase.mockResolvedValueOnce(true);
        mocks.analyzePdfConformancePath.mockRejectedValueOnce(new Error('conformance reader failed'));

        const opened = await openFileAsDocument(pdfPath, 11);

        expect(opened.wasEncrypted).toBe(false);
        expect(opened.requiresSaveAsOnFirstSave).toBe(true);
        expect(mocks.probePdfAppendAdmission).toHaveBeenCalledTimes(1);
        expect(mocks.normalizePdfAppendBase).toHaveBeenCalledWith(
            expect.any(String),
            expect.any(String),
            expect.objectContaining({ initialAdmission: repairableAdmission }),
        );
        expect(mocks.analyzePdfConformancePath).toHaveBeenCalledWith(pdfPath, { markerEvidence: 'structural-only' });
        expect(mocks.loggerWarn).toHaveBeenCalledWith(
            'Pre-rewrite PDF signature probe was inconclusive; requiring Save As on first save',
            expect.objectContaining({ error: 'conformance reader failed' }),
        );
    });

    it('never reuses pre-decrypt append admission after decrypting an encrypted PDF', async () => {
        const pdfPath = join(tempRoot, 'encrypted-source.pdf') as TOpenPath;
        await writeFile(pdfPath, SAMPLE_PDF);
        mocks.isPdfFileEncrypted.mockResolvedValueOnce(true);
        mocks.decryptWorkingCopyWithWriter.mockResolvedValueOnce({
            outcome: 'decrypted',
            wasEncrypted: true,
            revision: null,
        });
        mocks.normalizePdfAppendBase.mockResolvedValueOnce(false);

        const opened = await openFileAsDocument(pdfPath, 11);

        expect(opened.wasEncrypted).toBe(true);
        expect(mocks.probePdfAppendAdmission).not.toHaveBeenCalled();
        const normalizeOptions = mocks.normalizePdfAppendBase.mock.calls[0]?.[2] as Record<string, unknown> | undefined;
        expect(normalizeOptions?.initialAdmission).toBeUndefined();
    });

    it('rejects Save As overwriting a protected signed original (directly or via symlink) and clears the guard after saving to a new path', async () => {
        const originalBytes = new TextEncoder().encode('%PDF-1.7\n% original signed bytes\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const rewrittenBytes = new TextEncoder().encode('%PDF-1.7\n% rewritten working copy\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const pdfPath = join(tempRoot, 'signed-original.pdf') as TOpenPath;
        const symlinkPath = join(tempRoot, 'signed-original-alias.pdf');
        const copyPath = join(tempRoot, 'signed-copy.pdf');
        await writeFile(pdfPath, originalBytes);
        await symlink(pdfPath, symlinkPath);

        mocks.probePdfAppendAdmission.mockResolvedValueOnce({
            verdict: 'repairable',
            repairKind: 'xref',
            reason: 'damaged xref',
        });
        mocks.analyzePdfConformancePath.mockResolvedValueOnce(conformanceProfile(true));
        mocks.normalizePdfAppendBase.mockImplementationOnce(async (_src: string, dest: string) => {
            await writeFile(dest, rewrittenBytes);
            return true;
        });

        const opened = await openFileAsDocument(pdfPath, 11);
        expect(opened.requiresSaveAsOnFirstSave).toBe(true);
        const initialRevisionToken = store.documentRevisionToken(opened.entry);

        const dialogContext = {
            sender: {} as IDocumentsDialogContext['sender'],
            senderId: 11,
            parentWindow: null,
        } satisfies IDocumentsDialogContext;

        // Choosing the original signed path in Save As must fail without modifying the original bytes.
        await expect(
            savePdfAs(dialogContext, opened.entry.ref, undefined, async () => pdfPath, {
                expectedDocumentRevisionToken: initialRevisionToken,
            }),
        ).rejects.toThrow('Cannot overwrite the signed original PDF');
        expect(new Uint8Array(await readFile(pdfPath))).toEqual(originalBytes);

        // Choosing a symlink resolving to the original signed path must also be rejected.
        await expect(
            savePdfAs(dialogContext, opened.entry.ref, undefined, async () => symlinkPath, {
                expectedDocumentRevisionToken: initialRevisionToken,
            }),
        ).rejects.toThrow('Cannot overwrite the signed original PDF');
        expect(new Uint8Array(await readFile(pdfPath))).toEqual(originalBytes);

        // Choosing a different path succeeds, preserves the signed original, and clears the guard for the new copy.
        const savedCopyRef = await savePdfAs(dialogContext, opened.entry.ref, undefined, async () => copyPath, {
            expectedDocumentRevisionToken: initialRevisionToken,
        });
        expect(savedCopyRef).toBe(copyPath);
        expect(new Uint8Array(await readFile(pdfPath))).toEqual(originalBytes);
        expect(new Uint8Array(await readFile(copyPath))).toEqual(rewrittenBytes);

        // Subsequent Save As onto the newly adopted copy path is allowed once the guard has been cleared.
        const adoptedRevisionToken = store.documentRevisionToken(opened.entry);
        const resavedCopyRef = await savePdfAs(dialogContext, opened.entry.ref, undefined, async () => copyPath, {
            expectedDocumentRevisionToken: adoptedRevisionToken,
        });
        expect(resavedCopyRef).toBe(copyPath);
        expect(new Uint8Array(await readFile(pdfPath))).toEqual(originalBytes);
    });

    it('does not reuse initialAdmission when source bytes are rewritten in place with preserved length and restored mtime before staging', async () => {
        const { utimes } = await import('node:fs/promises');
        const initialBytes = new TextEncoder().encode('%PDF-1.7\n% DAMAGED-V1\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const modifiedBytes = new TextEncoder().encode('%PDF-1.7\n% CHANGED-V2\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        expect(modifiedBytes.byteLength).toBe(initialBytes.byteLength);

        const pdfPath = join(tempRoot, 'inplace-rewrite.pdf') as TOpenPath;
        const fixedTime = new Date(1_700_000_000_000);
        await writeFile(pdfPath, initialBytes);
        await utimes(pdfPath, fixedTime, fixedTime);

        mocks.probePdfAppendAdmission.mockImplementationOnce(async () => {
            // Mutate source in place preserving exact size and nanosecond mtime right after probing.
            await writeFile(pdfPath, modifiedBytes);
            await utimes(pdfPath, fixedTime, fixedTime);
            return {
                verdict: 'repairable',
                repairKind: 'xref',
                reason: 'damaged xref',
            };
        });
        mocks.analyzePdfConformancePath.mockResolvedValueOnce(conformanceProfile(false));
        mocks.normalizePdfAppendBase.mockResolvedValueOnce(true);

        await openFileAsDocument(pdfPath, 11);

        const normalizeOptions = mocks.normalizePdfAppendBase.mock.calls[0]?.[2] as Record<string, unknown> | undefined;
        expect(normalizeOptions?.initialAdmission).toBeUndefined();
    });

    it('refuses a 0-byte PDF as empty-pdf without running encryption, admission, signature, or rewrite probes', async () => {
        const emptyPath = join(tempRoot, 'empty.pdf') as TOpenPath;
        await writeFile(emptyPath, new Uint8Array());

        await expect(openFileAsDocument(emptyPath, 11)).rejects.toMatchObject({
            name: 'DocumentOpenRefusalError',
            code: 'empty-pdf',
        });

        expect(mocks.isPdfFileEncrypted).not.toHaveBeenCalled();
        expect(mocks.probePdfAppendAdmission).not.toHaveBeenCalled();
        expect(mocks.analyzePdfConformancePath).not.toHaveBeenCalled();
        expect(mocks.normalizePdfAppendBase).not.toHaveBeenCalled();
        expect(mocks.loggerWarn).not.toHaveBeenCalled();
        expect(store.openDocuments.size).toBe(0);
    });

    it('skips the pre-rewrite signature probe when an unencrypted damaged PDF is refused during rewrite', async () => {
        const damagedPath = join(tempRoot, 'damaged.pdf') as TOpenPath;
        await writeFile(damagedPath, new TextEncoder().encode('not a pdf header'));
        mocks.probePdfAppendAdmission.mockResolvedValueOnce({
            verdict: 'repairable',
            repairKind: 'xref',
            reason: 'missing startxref',
        });
        mocks.normalizePdfAppendBase.mockRejectedValueOnce(
            new DocumentOpenRefusalError('invalid-pdf', 'PDF rewrite failed: qpdf(rewrite) exited with code 2'),
        );

        await expect(openFileAsDocument(damagedPath, 11)).rejects.toMatchObject({
            name: 'DocumentOpenRefusalError',
            code: 'invalid-pdf',
        });

        expect(mocks.normalizePdfAppendBase).toHaveBeenCalledTimes(1);
        expect(mocks.analyzePdfConformancePath).not.toHaveBeenCalled();
        expect(mocks.loggerWarn).not.toHaveBeenCalled();
        expect(store.openDocuments.size).toBe(0);
    });
});
