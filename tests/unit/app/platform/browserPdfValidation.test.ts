import type * as TViMockOriginalModule from '@app/utils/yieldToBrowser';

import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { getPdfLosslessOptimizationSkipReason } from '@pdf-core/pdfConformanceHelpers';
import { createPdfConformanceFixture } from '@tests/helpers/createPdfConformanceFixture';
import type { IBrowserPdfConformanceFacts } from '@contracts/browserPageOpsWorker';

const browserDocumentStoreMock = vi.hoisted(() => ({
    ensureEntry: vi.fn(async () => null),
    requireEntry: vi.fn(async () => ({ fileName: 'User $& file.pdf' })),
    read: vi.fn(),
    readableBlob: vi.fn(),
    readableRevision: vi.fn(),
    getDocumentRevision: vi.fn(async () => ({ token: 'revision-1' })),
    assertDocumentRevisionCurrent: vi.fn(async (_path: string, _token: string, _options?: unknown) => undefined),
}));
const readableRevisionOfMocks = async (path: string) => ({
    blob: (await browserDocumentStoreMock.readableBlob(path)) as Blob,
    token: (await browserDocumentStoreMock.getDocumentRevision()).token,
});

vi.mock('@app/platform/browserDocumentStore', () => ({ browserDocumentStore: browserDocumentStoreMock }));
const pdfLoaderMock = vi.hoisted(() => ({
    loadBrowserPdfDocument: vi.fn(),
}));
vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: pdfLoaderMock.loadBrowserPdfDocument,
}));
vi.mock('@app/utils/yieldToBrowser', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    yieldToBrowser: vi.fn(async () => {}),
}));

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

function storeDocument(bytes: Uint8Array) {
    browserDocumentStoreMock.read.mockResolvedValue(bytes);
    browserDocumentStoreMock.readableBlob.mockResolvedValue(new Blob([bytes as BlobPart]));
}

function conformanceResult(overrides: Partial<IBrowserPdfConformanceFacts> = {}) {
    const facts: IBrowserPdfConformanceFacts = {
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        hasAcroForm: false,
        hasXfa: false,
        hasAcroFormFields: null,
        needsRendering: null,
        pdfaLevel: null,
        pdfaMetadataReason: 'absent',
        ...overrides,
    };
    return {
        output: null,
        report: {
            pageCount: 1,
            bytes: 0,
            appended: false,
            data: facts,
        },
    };
}

describe('browserPdfValidation', () => {
    beforeEach(() => {
        vi.resetModules();
        engineRun.mockReset();
        engineRun.mockResolvedValue({ report: { pageCount: 1, warnings: [] }, output: null });
        vi.unstubAllGlobals();
        browserDocumentStoreMock.read.mockReset();
        browserDocumentStoreMock.readableBlob.mockReset();
        browserDocumentStoreMock.readableRevision.mockReset();
        browserDocumentStoreMock.readableRevision.mockImplementation(readableRevisionOfMocks);
        browserDocumentStoreMock.read.mockResolvedValue(new Uint8Array([0x25, 0x50, 0x44, 0x46]));
    });

    it.each<{
        label: string;
        facts: Partial<IBrowserPdfConformanceFacts>;
        expected: Record<string, unknown>;
    }>([
        {
            label: 'xfa',
            facts: { hasAcroForm: true, hasXfa: true },
            expected: {
                hasAcroForm: true,
                hasXfa: true,
                canIncrementalSave: false,
                saveRestrictions: ['xfa_forms_are_not_supported_for_rewrite', 'incremental_save_not_supported'],
            },
        },
        {
            label: 'signed',
            facts: { isSigned: true, hasAcroForm: true },
            expected: {
                isSigned: true,
                hasAcroForm: true,
                canIncrementalSave: true,
                saveRestrictions: ['signed_original_requires_save_as'],
            },
        },
        {
            label: 'pdfa',
            facts: { pdfaLevel: 'PDF/A-2B', pdfaMetadataReason: 'present' },
            expected: {
                pdfaLevel: 'PDF/A-2B',
                isEncrypted: false,
            },
        },
    ])('reports conformance profile for $label facts from evb-engine', async ({ facts, expected }) => {
        storeDocument(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        engineRun.mockResolvedValue(conformanceResult(facts));

        const { analyzeBrowserPdfConformance } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).resolves.toMatchObject(expected);
        expect(engineRun).toHaveBeenCalledWith(
            { kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 0 } },
            [expect.any(Blob)],
            undefined,
        );
    });

    it('reads an unsigned signature field as unsigned for Save and Optimize alike', async () => {
        const bytes = new TextEncoder().encode('%PDF-1.7\n%%EOF\n');
        storeDocument(bytes);
        engineRun.mockResolvedValue(conformanceResult({ isSigned: false, hasAcroForm: true }));

        const { analyzeBrowserPdfConformance, analyzeBrowserPdfConformanceData } =
            await import('@app/platform/browser-api/browserPdfValidation');
        const unsigned = {
            isSigned: false,
            hasAcroForm: true,
            canIncrementalSave: true,
            saveRestrictions: [],
        };
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).resolves.toMatchObject(unsigned);
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', { purpose: 'save-restrictions' })).resolves.toMatchObject(unsigned);
        expect(getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformanceData(bytes))).toBeNull();
    });

    it('rejects a document whose structure cannot be read instead of guessing its facts', async () => {
        storeDocument(new TextEncoder().encode('%PDF-1.7\n/ByteRange [0 1 2 3]\nnot a PDF body\n%%EOF\n'));
        engineRun.mockRejectedValue(Object.assign(new Error('Invalid PDF xref'), { code: 'corrupt-xref' }));

        const { analyzeBrowserPdfConformance } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', { purpose: 'save-restrictions' })).rejects.toThrow();
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).rejects.toThrow();
    });

    it('accepts warnings and preserves caller bytes and display names', async () => {
        const data = Uint8Array.of(1, 2, 3);
        engineRun.mockResolvedValue({ report: { pageCount: 1, warnings: ['information', 'warning /work/output.pdf'] } });
        const { validateBrowserPdfData } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfData(data, { fileName: 'My $& file.pdf' })).resolves.toEqual({
            isValid: true,
            tool: 'native',
            errors: [],
            warnings: ['information', 'warning My $& file.pdf'],
        });
        expect(data).toEqual(Uint8Array.of(1, 2, 3));
    });

    it('refuses a 0-page PDF with a typed no-pages open refusal and distinct save error', async () => {
        storeDocument(Uint8Array.of(1));
        engineRun.mockResolvedValue({ report: { pageCount: 0, warnings: [] } });
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'opening' })).rejects.toMatchObject({
            code: 'no-pages',
        });
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'save' })).resolves.toMatchObject({
            isValid: false,
            errors: ['PDF has no pages'],
            warnings: [],
        });
    });

    it('checks the page tree on open and surfaces warnings', async () => {
        storeDocument(Uint8Array.of(1));
        engineRun.mockResolvedValue({ report: { pageCount: 2, warnings: ['warning /work/input.pdf'] } });
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'opening' })).resolves.toMatchObject({
            isValid: true,
            warnings: ['warning User $& file.pdf'],
        });
        expect(engineRun).toHaveBeenCalledWith(
            { kind: 'pdf-structure', options: { kind: 'page-count' } },
            [expect.any(Blob)],
            expect.any(Object),
        );
        expect(new Uint8Array(await (engineRun.mock.calls[0]![1][0] as Blob).arrayBuffer())).toEqual(Uint8Array.of(1));
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
    });

    it('refuses damage without a structural fallback', async () => {
        engineRun.mockRejectedValue(new Error('damaged'));
        const { validateBrowserPdfData } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfData(Uint8Array.of(1))).resolves.toMatchObject({
            isValid: false,
            errors: ['damaged'],
            warnings: [],
        });
    });

    it('reports no result for a stored revision that changed while its full check failed', async () => {
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        storeDocument(Uint8Array.of(1, 2, 3));
        const stale = Object.assign(new Error('The document changed'), { code: 'stale-revision' });
        const current = browserDocumentStoreMock.assertDocumentRevisionCurrent.getMockImplementation()!;
        onTestFinished(() => void browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(current));
        engineRun.mockImplementationOnce(async () => {
            storeDocument(await createPdfConformanceFixture('plain'));
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValue(stale);
            throw new Error('damaged');
        });
        await expect(validateBrowserPdfPath('browser://documents/input')).rejects.toBe(stale);
        expect(browserDocumentStoreMock.readableBlob).toHaveBeenCalledOnce();
        expect(new Uint8Array(await engineRun.mock.calls[0]![1][0].arrayBuffer())).toEqual(Uint8Array.of(1, 2, 3));
    });

    it('reports no result for an edit validated while the document was undone to the revision before it', async () => {
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        const revisions = { A: Uint8Array.of(1, 2, 3), B: await createPdfConformanceFixture('plain') };
        let current: keyof typeof revisions = 'A';
        const stale = Object.assign(new Error('The document changed'), { code: 'stale-revision' });
        storeDocument(revisions.A);
        browserDocumentStoreMock.getDocumentRevision.mockImplementation(async () => ({ token: current }));
        browserDocumentStoreMock.readableBlob.mockImplementation(async () => {
            current = 'B';
            return new Blob([revisions[current] as BlobPart]);
        });
        browserDocumentStoreMock.readableRevision.mockImplementation(async () => {
            current = 'B';
            return { blob: new Blob([revisions[current] as BlobPart]), token: current };
        });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(async (_path, token) => {
            if (token !== current) {
                throw stale;
            }
        });
        onTestFinished(() => {
            browserDocumentStoreMock.getDocumentRevision.mockImplementation(async () => ({ token: 'revision-1' }));
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(async () => undefined);
        });
        engineRun.mockImplementationOnce(async (_job, [input]: [Blob]) => {
            const sound = new Uint8Array(await input.arrayBuffer()).byteLength === revisions.B.byteLength;
            current = 'A';
            if (!sound) {
                throw new Error('damaged');
            }
            return { report: { pageCount: 1, warnings: [] } };
        });

        await expect(validateBrowserPdfPath('browser://documents/input')).rejects.toBe(stale);
        expect(engineRun).toHaveBeenCalledOnce();
    });

    it('keeps the above-cap range route with an explicit diagnostic and refuses data before copying', async () => {
        const { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } = await import('@contracts/browserPageOpsLimits');
        const large = Object.defineProperty(new Blob(), 'size', { value: BROWSER_PAGE_OPS_MAX_REQUEST_BYTES + 1 });
        browserDocumentStoreMock.readableBlob.mockResolvedValue(large);
        const destroy = vi.fn(async () => {});
        pdfLoaderMock.loadBrowserPdfDocument.mockResolvedValue({ numPages: 1, loadingTask: { destroy } });
        const { validateBrowserPdfPath, validateBrowserPdfData } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/large')).resolves.toMatchObject({
            isValid: true,
            tool: 'browser',
            warnings: [expect.stringContaining(`${Math.round(BROWSER_PAGE_OPS_MAX_REQUEST_BYTES / (1024 * 1024))} MiB`)],
        });
        const data = Uint8Array.of(1);
        Object.defineProperty(data, 'byteLength', { value: BROWSER_PAGE_OPS_MAX_REQUEST_BYTES + 1 });
        await expect(validateBrowserPdfData(data)).rejects.toMatchObject({ code: 'browser-byte-limit' });
        expect(pdfLoaderMock.loadBrowserPdfDocument).toHaveBeenCalledExactlyOnceWith(large);
        expect(destroy).toHaveBeenCalledTimes(1);
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
        expect(engineRun).not.toHaveBeenCalled();
    });

    it('refreshes a stale OPFS File once on NotReadableError during save validation and conformance analysis', async () => {
        const plain = await createPdfConformanceFixture('plain');
        const staleBlob = new Blob([plain as BlobPart]);
        const freshBlob = new Blob([plain as BlobPart]);
        const instance = Symbol('rev-instance');
        browserDocumentStoreMock.readableRevision
            .mockResolvedValueOnce({ blob: staleBlob, token: 'revision-1', byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token: 'revision-1', byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: staleBlob, token: 'revision-1', byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token: 'revision-1', byteRevision: 1, instance });
        engineRun
            .mockRejectedValueOnce(new DOMException('OPFS file handle expired', 'NotReadableError'))
            .mockResolvedValueOnce({ report: { pageCount: 1, warnings: [] } })
            .mockRejectedValueOnce(new DOMException('OPFS file handle expired', 'NotReadableError'))
            .mockResolvedValueOnce(conformanceResult());

        const { analyzeBrowserPdfConformance, validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'save' })).resolves.toMatchObject({
            isValid: true,
            errors: [],
        });
        expect(engineRun).toHaveBeenCalledTimes(2);
        expect(engineRun.mock.calls[0]![1][0]).toBe(staleBlob);
        expect(engineRun.mock.calls[1]![1][0]).toBe(freshBlob);

        await expect(analyzeBrowserPdfConformance('browser://documents/input')).resolves.toMatchObject({
            isSigned: false,
            isEncrypted: false,
        });
        expect(engineRun).toHaveBeenCalledTimes(4);
        expect(engineRun.mock.calls[2]![1][0]).toBe(staleBlob);
        expect(engineRun.mock.calls[3]![1][0]).toBe(freshBlob);
    });

    it('preserves signed-original Save As restrictions after rewrite and caches clean unsigned copies', async () => {
        const {
            isBrowserWorkingCopyKnownUnsigned,
            registerBrowserProtectedSignedOriginal,
            resetInMemoryBrowserProtectedSignedOriginalsForTests,
        } = await import('@app/platform/browser/browserSignedOriginalProtection');
        resetInMemoryBrowserProtectedSignedOriginalsForTests();
        onTestFinished(() => resetInMemoryBrowserProtectedSignedOriginalsForTests());

        storeDocument(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const { analyzeBrowserPdfConformance } = await import('@app/platform/browser-api/browserPdfValidation');

        // Clean unsigned PDF is cached unsigned for later page edits.
        engineRun.mockResolvedValueOnce(conformanceResult({ isSigned: false }));
        await expect(analyzeBrowserPdfConformance('browser://documents/unsigned')).resolves.toMatchObject({
            isSigned: false,
            canIncrementalSave: true,
        });
        expect(isBrowserWorkingCopyKnownUnsigned('browser://documents/unsigned')).toBe(true);

        // Clean signed PDF stays incrementally savable (notes keep signature) and is NOT cached unsigned.
        engineRun.mockResolvedValueOnce(conformanceResult({ isSigned: true }));
        await expect(analyzeBrowserPdfConformance('browser://documents/clean-signed')).resolves.toMatchObject({
            isSigned: true,
            canIncrementalSave: true,
            saveRestrictions: ['signed_original_requires_save_as'],
        });
        expect(isBrowserWorkingCopyKnownUnsigned('browser://documents/clean-signed')).toBe(false);

        // Protected rewritten signed PDF keeps isSigned: true and canIncrementalSave: false even after the signature page was deleted.
        await registerBrowserProtectedSignedOriginal('browser://documents/rewritten-signed');
        engineRun.mockResolvedValueOnce(conformanceResult({ isSigned: false }));
        await expect(analyzeBrowserPdfConformance('browser://documents/rewritten-signed')).resolves.toMatchObject({
            isSigned: true,
            canIncrementalSave: false,
            saveRestrictions: ['signed_original_requires_save_as', 'incremental_save_not_supported'],
        });
    });
});
