import {randomUUID} from 'node:crypto';
import {mkdir, mkdtemp, readFile, rm, symlink, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {TOpenPath} from '@electron/file-access/openPathCapabilities';
import type {IDocumentsDialogContext} from '@electron/features/documents/documentsContexts';

const mocks = vi.hoisted(() => ({
    analyzePdfConformancePath: vi.fn(),
    isPdfFileEncrypted: vi.fn(),
    decryptWorkingCopyWithWriter: vi.fn(),
    normalizePdfAppendBase: vi.fn(),
    pdfNeedsAppendBaseRewrite: vi.fn(),
    loggerWarn: vi.fn(),
}));

vi.mock('electron', () => ({
    app: {getPath: vi.fn(() => tempRoot)},
    webContents: {fromId: vi.fn(() => undefined)},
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
    pdfNeedsAppendBaseRewrite: (...args: unknown[]) => mocks.pdfNeedsAppendBaseRewrite(...args),
    rewritePdfWithQpdf: vi.fn(async () => undefined),
}));
vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    validatePdfFile: vi.fn(async () => ({isValid: true, tool: 'qpdf', errors: [], warnings: []})),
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
const {openFileAsDocument} = await import('@electron/features/documents/main/documentWorkingCopyHandlers');
const {savePdfAs} = await import('@electron/features/documents/main/documentSave.service');
const {getAppTempDirPath} = await import('@electron/utils/appTempDir');
const {resetPathValidatorCachesForTests} = await import('@electron/utils/pathValidator');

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
        await mkdir(testStoreRoot, {recursive: true});
        resetPathValidatorCachesForTests();
        await store.setDocumentStoreRootForTests(testStoreRoot);
        mocks.isPdfFileEncrypted.mockResolvedValue(false);
        mocks.pdfNeedsAppendBaseRewrite.mockResolvedValue(false);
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
        await rm(testStoreRoot, {recursive: true, force: true});
        await rm(tempRoot, {recursive: true, force: true});
    });

    it('fails closed with requiresSaveAsOnFirstSave when the pre-rewrite signature probe is inconclusive', async () => {
        const pdfPath = join(tempRoot, 'inconclusive.pdf') as TOpenPath;
        await writeFile(pdfPath, SAMPLE_PDF);
        mocks.pdfNeedsAppendBaseRewrite.mockResolvedValueOnce(true);
        mocks.normalizePdfAppendBase.mockResolvedValueOnce(true);
        mocks.analyzePdfConformancePath.mockRejectedValueOnce(new Error('conformance reader failed'));

        const opened = await openFileAsDocument(pdfPath, 11);

        expect(opened.wasEncrypted).toBe(false);
        expect(opened.requiresSaveAsOnFirstSave).toBe(true);
        expect(mocks.analyzePdfConformancePath).toHaveBeenCalledWith(pdfPath, {markerEvidence: 'structural-only'});
        expect(mocks.loggerWarn).toHaveBeenCalledWith(
            'Pre-rewrite PDF signature probe was inconclusive; requiring Save As on first save',
            expect.objectContaining({error: 'conformance reader failed'}),
        );
    });

    it('does not probe or require Save As when neither decryption nor append-base normalization rewrites the PDF', async () => {
        const pdfPath = join(tempRoot, 'healthy-signed.pdf') as TOpenPath;
        await writeFile(pdfPath, SAMPLE_PDF);

        const opened = await openFileAsDocument(pdfPath, 11);

        expect(opened.wasEncrypted).toBe(false);
        expect(opened.requiresSaveAsOnFirstSave).toBe(false);
        expect(mocks.analyzePdfConformancePath).not.toHaveBeenCalled();
    });

    it('probes the decrypted file before append-base normalization for encrypted PDFs', async () => {
        const pdfPath = join(tempRoot, 'encrypted-signed.pdf') as TOpenPath;
        await writeFile(pdfPath, SAMPLE_PDF);
        const callOrder: string[] = [];
        mocks.isPdfFileEncrypted.mockResolvedValueOnce(true);
        mocks.decryptWorkingCopyWithWriter.mockImplementationOnce(async () => {
            callOrder.push('decrypt');
            return {outcome: 'decrypted', wasEncrypted: true, revision: 1};
        });
        mocks.analyzePdfConformancePath.mockImplementationOnce(async (targetPath: string) => {
            callOrder.push(`probe:${targetPath === pdfPath ? 'original' : 'staged'}`);
            return conformanceProfile(true);
        });
        mocks.normalizePdfAppendBase.mockImplementationOnce(async () => {
            callOrder.push('normalize');
            return false;
        });

        const opened = await openFileAsDocument(pdfPath, 11, {password: 'secret'});

        expect(opened.wasEncrypted).toBe(true);
        expect(opened.requiresSaveAsOnFirstSave).toBe(true);
        expect(callOrder).toEqual(['decrypt', 'probe:staged', 'normalize']);
    });

    it('propagates AbortError from the pre-rewrite signature probe instead of swallowing cancellation', async () => {
        const pdfPath = join(tempRoot, 'aborted.pdf') as TOpenPath;
        await writeFile(pdfPath, SAMPLE_PDF);
        const controller = new AbortController();
        mocks.pdfNeedsAppendBaseRewrite.mockResolvedValueOnce(true);
        mocks.analyzePdfConformancePath.mockImplementationOnce(async () => {
            controller.abort(new DOMException('canceled', 'AbortError'));
            throw controller.signal.reason;
        });

        await expect(openFileAsDocument(pdfPath, 11, {signal: controller.signal})).rejects.toMatchObject({
            name: 'AbortError',
        });
    });

    it('rejects Save As overwriting a protected signed original (directly or via symlink) and clears the guard after saving to a new path', async () => {
        const originalBytes = new TextEncoder().encode('%PDF-1.7\n% original signed bytes\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const rewrittenBytes = new TextEncoder().encode('%PDF-1.7\n% rewritten working copy\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const pdfPath = join(tempRoot, 'signed-original.pdf') as TOpenPath;
        const symlinkPath = join(tempRoot, 'signed-original-alias.pdf');
        const copyPath = join(tempRoot, 'signed-copy.pdf');
        await writeFile(pdfPath, originalBytes);
        await symlink(pdfPath, symlinkPath);

        mocks.pdfNeedsAppendBaseRewrite.mockResolvedValueOnce(true);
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
});
