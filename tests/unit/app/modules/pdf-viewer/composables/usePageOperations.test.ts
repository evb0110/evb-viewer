import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionInfo } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const platformApi = createPlatformApiFixture();
const presentNoticeToast = vi.fn();
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentOpenCapability: () => platformApi.documentOpen,
    getPageOpsCapability: () => platformApi.pageOps,
}));
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({ t: (key: string) => key }),
}));
vi.mock('@app/composables/useRuntimeErrorReports', () => ({
    useRuntimeErrorReports: () => ({ reportRuntimeError: vi.fn() }),
}));
vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({ presentNoticeToast, presentFailureToast: vi.fn() }),
}));

const { usePageOperations } = await import('@app/modules/pdf-viewer/runtime/composables/pdf/usePageOperations');

const DOCUMENT_REF = 'doc://working' as TDocumentRef;

function createRevision(contentRevision: number): IDocumentRevisionInfo {
    return {
        version: 1,
        documentRef: DOCUMENT_REF,
        authority: 'electron-working-copy',
        contentRevision,
        mintedAt: requireEpochMs(1),
        token: requireDocumentRevisionToken(`rev-${contentRevision}`),
    };
}

function createHarness(overrides?: {
    ensureWorkingCopyFreshForRead?: () => Promise<boolean>;
    confirmUnencryptedExtract?: () => Promise<boolean>;
}) {
    const workingCopyPath = ref<TDocumentRef | null>(DOCUMENT_REF);
    return usePageOperations({
        workingCopyPath,
        ensureHistoryBaselineForMutation: vi.fn(async () => true),
        reloadWorkingCopyIntoHistory: vi.fn(async () => true),
        resetSearchCache: vi.fn(),
        ...overrides,
    });
}

describe('usePageOperations selection normalization', () => {
    beforeEach(() => {
        presentNoticeToast.mockReset();
        vi.mocked(platformApi.pageOps.delete)
            .mockReset()
            .mockResolvedValue({ success: true, pageCount: 2, documentRevision: createRevision(2) });
        vi.mocked(platformApi.pageOps.deleteRanges)
            .mockReset()
            .mockResolvedValue({ success: true, pageCount: 1, documentRevision: createRevision(3) });
        vi.mocked(platformApi.pageOps.extract)
            .mockReset()
            .mockResolvedValue({ success: true, destPath: 'doc://extracted' as TDocumentRef });
    });

    it('deduplicates and clamps page arrays in deletePages before checking delete-all', async () => {
        const ops = createHarness();
        const ok = await ops.deletePages([1, 1, 99], 2);

        expect(ok).toBe(true);
        expect(platformApi.pageOps.delete).toHaveBeenCalledWith(DOCUMENT_REF, [1], 2, undefined);
    });

    it('merges overlapping ranges in deletePageRanges before checking delete-all', async () => {
        const ops = createHarness();
        const ok = await ops.deletePageRanges(
            [
                { startPage: 1, endPage: 2 },
                { startPage: 2, endPage: 3 },
            ],
            4,
        );

        expect(ok).toBe(true);
        expect(platformApi.pageOps.deleteRanges).toHaveBeenCalledWith(DOCUMENT_REF, [{ startPage: 1, endPage: 3 }], 4, undefined);
    });

    it('asks confirmUnencryptedExtract before preparing or extracting pages, and writes nothing on cancel', async () => {
        const order: string[] = [];
        let allowExtract = false;
        const confirmUnencryptedExtract = vi.fn(async () => {
            order.push('confirm');
            return allowExtract;
        });
        const ensureWorkingCopyFreshForRead = vi.fn(async () => {
            order.push('fresh');
            return true;
        });
        vi.mocked(platformApi.pageOps.extract).mockImplementation(async () => {
            order.push('extract');
            return { success: true, destPath: 'doc://extracted' as TDocumentRef };
        });
        const onExtracted = vi.fn(() => {
            order.push('opened');
        });
        const ops = createHarness({ confirmUnencryptedExtract, ensureWorkingCopyFreshForRead });

        expect(await ops.extractPages([1], onExtracted)).toBe(false);
        expect(order).toEqual(['confirm']);
        expect(ensureWorkingCopyFreshForRead).not.toHaveBeenCalled();
        expect(platformApi.pageOps.extract).not.toHaveBeenCalled();
        expect(onExtracted).not.toHaveBeenCalled();

        order.length = 0;
        allowExtract = true;
        expect(await ops.extractPages([1], onExtracted)).toBe(true);
        expect(order).toEqual(['confirm', 'fresh', 'extract', 'opened']);
        expect(onExtracted).toHaveBeenCalledWith('doc://extracted');
    });

    it('surfaces page-structure loss warnings through the notice toast', async () => {
        vi.mocked(platformApi.pageOps.extract).mockResolvedValueOnce({
            success: true,
            destPath: 'doc://extracted' as TDocumentRef,
            losses: ['pageOps.signatureRemoved', 'pageOps.attachmentsDamaged'],
        });
        vi.mocked(platformApi.pageOps.delete).mockResolvedValueOnce({
            success: true,
            pageCount: 1,
            documentRevision: createRevision(4),
            losses: ['pageOps.signatureRemoved'],
        });
        const ops = createHarness();

        expect(await ops.extractPages([1])).toBe(true);
        expect(presentNoticeToast).toHaveBeenNthCalledWith(1, {
            tone: 'warning',
            title: 'pageOps.rewrittenSignatures',
            description: 'pageOps.attachmentsDamaged',
        });

        expect(await ops.deletePages([1], 2)).toBe(true);
        expect(presentNoticeToast).toHaveBeenNthCalledWith(2, {
            tone: 'warning',
            title: 'pageOps.signatureRemoved',
        });
    });
});
