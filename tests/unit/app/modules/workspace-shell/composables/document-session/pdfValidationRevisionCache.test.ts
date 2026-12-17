import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
    clearPdfValidationRevisionCacheForTests,
    validatePdfRevision,
    type IPdfValidationSourceRevision,
} from '@app/modules/workspace-shell/composables/document-session/pdfValidationRevisionCache';

function createRevision(overrides: Partial<IPdfValidationSourceRevision> = {}): IPdfValidationSourceRevision {
    return {
        documentInstance: 'electron-working-copy:/tmp/wc-1.pdf:drt1:doc-1:r1',
        backingIdentity: '/documents/dictionary.pdf:170496793:1724000000000',
        byteRevision: '1:drt1:doc-1:r1',
        ...overrides,
    };
}

const validResult = {
    isValid: true,
    tool: 'native' as const,
    errors: [],
    warnings: [],
};

describe('PDF validation revision cache', () => {
    beforeEach(() => clearPdfValidationRevisionCacheForTests());

    it('hits unchanged instance/backing/byteRevision identity and misses on same-path replacement or byte change', async () => {
        const validate = vi.fn(async () => validResult);
        const revision = createRevision();

        await expect(validatePdfRevision(revision, validate)).resolves.toMatchObject({ cacheResult: 'miss' });
        await expect(validatePdfRevision(revision, validate)).resolves.toMatchObject({ cacheResult: 'hit' });
        // Same path, same size, same mtime (identical backingIdentity), but different admitted document instance.
        await expect(
            validatePdfRevision(createRevision({ documentInstance: 'electron-working-copy:/tmp/wc-2.pdf:drt1:doc-2:r1' }), validate),
        ).resolves.toMatchObject({ cacheResult: 'miss' });
        // Same document instance & backing, but newer byteRevision.
        await expect(validatePdfRevision(createRevision({ byteRevision: '2:drt1:doc-1:r2' }), validate)).resolves.toMatchObject({
            cacheResult: 'miss',
        });
        // Different backing mtime/size.
        await expect(
            validatePdfRevision(createRevision({ backingIdentity: '/documents/dictionary.pdf:170496793:1724000000001' }), validate),
        ).resolves.toMatchObject({ cacheResult: 'miss' });
        // Distinct nonblank strings that differ only by whitespace must NOT collide.
        await expect(validatePdfRevision(createRevision({ byteRevision: `${revision.byteRevision} ` }), validate)).resolves.toMatchObject({
            cacheResult: 'miss',
        });

        expect(validate).toHaveBeenCalledTimes(5);
    });

    it('does not reuse opening validation as save or full validation', async () => {
        const validateOpening = vi.fn(async () => validResult);
        const validateSave = vi.fn(async () => validResult);
        const validateFull = vi.fn(async () => validResult);
        const revision = createRevision();

        await expect(validatePdfRevision(revision, validateOpening, 'opening')).resolves.toMatchObject({ cacheResult: 'miss' });
        await expect(validatePdfRevision(revision, validateOpening, 'opening')).resolves.toMatchObject({ cacheResult: 'hit' });
        await expect(validatePdfRevision(revision, validateSave, 'save')).resolves.toMatchObject({ cacheResult: 'miss' });
        await expect(validatePdfRevision(revision, validateFull, 'full')).resolves.toMatchObject({ cacheResult: 'miss' });

        expect(validateOpening).toHaveBeenCalledOnce();
        expect(validateSave).toHaveBeenCalledOnce();
        expect(validateFull).toHaveBeenCalledOnce();
    });

    it('does not cache a failed validation', async () => {
        const invalidResult = {
            isValid: false,
            tool: 'native' as const,
            errors: ['damaged xref table'],
            warnings: [],
        };
        const validate = vi.fn(async () => invalidResult);
        const revision = createRevision({
            documentInstance: 'electron-working-copy:/tmp/corrupt.pdf:drt1:corrupt:r1',
            backingIdentity: '/documents/corrupt.pdf:1024:1724000000000',
            byteRevision: '1:drt1:corrupt:r1',
        });

        await expect(validatePdfRevision(revision, validate)).resolves.toMatchObject({ cacheResult: 'miss' });
        await expect(validatePdfRevision(revision, validate)).resolves.toMatchObject({ cacheResult: 'miss' });
        expect(validate).toHaveBeenCalledTimes(2);
    });
});
