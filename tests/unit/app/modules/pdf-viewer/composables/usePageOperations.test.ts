import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionInfo } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const platformApi = createPlatformApiFixture();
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

function createHarness() {
    const workingCopyPath = ref<TDocumentRef | null>(DOCUMENT_REF);
    return usePageOperations({
        workingCopyPath,
        ensureHistoryBaselineForMutation: vi.fn(async () => true),
        reloadWorkingCopyIntoHistory: vi.fn(async () => true),
        resetSearchCache: vi.fn(),
    });
}

describe('usePageOperations selection normalization', () => {
    beforeEach(() => {
        vi.mocked(platformApi.pageOps.delete)
            .mockReset()
            .mockResolvedValue({ success: true, pageCount: 2, documentRevision: createRevision(2) });
        vi.mocked(platformApi.pageOps.deleteRanges)
            .mockReset()
            .mockResolvedValue({ success: true, pageCount: 1, documentRevision: createRevision(3) });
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
});
