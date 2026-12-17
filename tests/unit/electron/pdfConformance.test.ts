import type { IPdfConformanceFactsWire } from '@contracts/pdfPageOpsWire.generated';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    runDesktopEngine: vi.fn(),
}));

vi.mock('electron', () => ({ app: { getPath: vi.fn(() => '/tmp') } }));
vi.mock('@electron/engine', () => ({
    runDesktopEngine: (...args: unknown[]) => mocks.runDesktopEngine(...args),
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        warn: vi.fn(),
        error: vi.fn(),
        debug: vi.fn(),
        info: vi.fn(),
    }),
}));

const { validatePdfFile, validatePdfFileForOpening, validatePdfFileForSave } =
    await import('@electron/features/documents/main/pdfConformance');
const { analyzePdfConformancePath } = await import('@electron/features/documents/main/pdfConformancePathAnalysis');

function createNativeStructuralFacts(
    options: {
        signed?: boolean;
        encrypted?: boolean;
        tagged?: boolean;
        acroForm?: boolean;
        xfa?: boolean;
        fields?: boolean | null;
        needsRendering?: boolean | null;
        pdfaLevel?: string | null;
        pdfaMetadataReason?: 'present' | 'absent' | 'no-claim' | 'too-large' | 'malformed';
    } = {},
): IPdfConformanceFactsWire {
    const pdfaLevel = options.pdfaLevel ?? null;
    const pdfaMetadataReason = options.pdfaMetadataReason ?? (pdfaLevel ? 'present' : 'absent');
    return {
        isSigned: options.signed ?? false,
        isEncrypted: options.encrypted ?? false,
        isTagged: options.tagged ?? false,
        hasAcroForm: options.acroForm ?? false,
        hasXfa: options.xfa ?? false,
        hasAcroFormFields: options.fields === undefined ? false : options.fields,
        needsRendering: options.needsRendering === undefined ? false : options.needsRendering,
        pdfaLevel,
        pdfaMetadataReason,
    };
}

describe('analyzePdfConformancePath', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.runDesktopEngine.mockResolvedValue({
            output: null,
            report: { pageCount: 1, bytes: 0, appended: false, data: createNativeStructuralFacts() },
        });
    });

    it('reads conformance facts directly from runDesktopEngine', async () => {
        const result = await analyzePdfConformancePath('/tmp/structural-only.pdf', {
            markerEvidence: 'structural-only',
        });

        expect(result).toMatchObject({
            isSigned: false,
            isEncrypted: false,
            pdfaLevel: null,
            canIncrementalSave: true,
        });
        expect(mocks.runDesktopEngine).toHaveBeenCalledWith(
            { kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 0 } },
            ['/tmp/structural-only.pdf'],
            { signal: undefined },
        );
    });

    it('retains tagged, AcroForm, XFA, /NeedsRendering, and save restriction semantics', async () => {
        mocks.runDesktopEngine.mockResolvedValueOnce({
            output: null,
            report: {
                pageCount: 1,
                bytes: 0,
                appended: false,
                data: createNativeStructuralFacts({
                    tagged: true,
                    acroForm: true,
                    xfa: true,
                    fields: true,
                    needsRendering: true,
                    pdfaLevel: null,
                }),
            },
        });

        const result = await analyzePdfConformancePath('/tmp/forms.pdf');

        expect(result).toEqual({
            isSigned: false,
            isEncrypted: false,
            isTagged: true,
            pdfaLevel: null,
            hasAcroForm: true,
            hasXfa: true,
            hasAcroFormFields: true,
            needsRendering: true,
            canIncrementalSave: false,
            saveRestrictions: [
                'xfa_forms_are_not_supported_for_rewrite',
                'tagged_pdf_requires_structure_preservation',
                'incremental_save_not_supported',
            ],
        });
    });

    it('recovers corrupt-xref through pdf-structure conformance-repair and re-runs native conformance', async () => {
        const corruptXrefError = Object.assign(new Error('corrupt xref table'), { code: 'corrupt-xref' });
        mocks.runDesktopEngine
            .mockRejectedValueOnce(corruptXrefError)
            .mockResolvedValueOnce({ output: '/tmp/repaired.pdf', report: { pageCount: 1, warnings: [] } })
            .mockResolvedValueOnce({
                output: null,
                report: {
                    pageCount: 1,
                    bytes: 0,
                    appended: false,
                    data: createNativeStructuralFacts({ signed: false, encrypted: false, pdfaLevel: 'PDF/A-2B' }),
                },
            });

        const result = await analyzePdfConformancePath('/tmp/corrupt-with-comment-markers.pdf');

        expect(result.isEncrypted).toBe(false);
        expect(result.pdfaLevel).toBe('PDF/A-2B');
        expect(mocks.runDesktopEngine).toHaveBeenCalledTimes(3);
        expect(mocks.runDesktopEngine).toHaveBeenNthCalledWith(
            2,
            { kind: 'pdf-structure', options: { kind: 'conformance-repair' } },
            ['/tmp/corrupt-with-comment-markers.pdf'],
            expect.objectContaining({ outputPath: expect.stringContaining('repaired.pdf') }),
        );
        expect(mocks.runDesktopEngine).toHaveBeenNthCalledWith(
            3,
            { kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 0 } },
            [expect.stringContaining('repaired.pdf')],
            expect.any(Object),
        );
    });
});

describe('validatePdfFile / validatePdfFileForOpening / validatePdfFileForSave', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('reports structural check failures cleanly', async () => {
        mocks.runDesktopEngine.mockRejectedValueOnce(new Error('bad xref'));

        const result = await validatePdfFile('/tmp/broken.pdf');

        expect(result).toEqual({
            isValid: false,
            tool: 'native',
            errors: ['bad xref'],
            warnings: [],
        });
    });

    it('refuses zero-page PDFs on opening with no-pages error', async () => {
        mocks.runDesktopEngine.mockResolvedValueOnce({
            output: null,
            report: { pageCount: 0, warnings: [] },
        });

        await expect(validatePdfFileForOpening('/tmp/empty.pdf')).rejects.toMatchObject({ code: 'no-pages' });
    });

    it('validates save files through pdf-structure page-count', async () => {
        mocks.runDesktopEngine.mockResolvedValueOnce({
            output: null,
            report: { pageCount: 3, warnings: [] },
        });

        await expect(validatePdfFileForSave('/tmp/ok.pdf')).resolves.toEqual({
            isValid: true,
            tool: 'native',
            errors: [],
            warnings: [],
        });
    });
});
