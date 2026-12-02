import {randomUUID} from 'node:crypto';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {TOpenPath} from '@electron/file-access/openPathCapabilities';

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
}));

const store = await import('@electron/file-access/documentStore');
const {openFileAsDocument} = await import('@electron/features/documents/main/documentWorkingCopyHandlers');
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
});
