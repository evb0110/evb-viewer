import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { TPdfViewMode } from '@contracts/shared';
import type {
    IAnnotationCommentSummary,
    IAnnotationInventoryCompleteness,
    TAnnotationCommentsStatus,
    TAnnotationTool,
} from '@app/types/annotations';
import type { IAnnotationNoteWindowViewModel } from '@app/types/annotationNoteWindow';
import type { IOcrPopupAgentExpose } from '@app/types/ocrPopupAgentExpose';
import type { IWorkspacePdfViewerAgentPort } from '@app/modules/workspace-shell/types/workspaceOrchestration.types';
import { createDocumentWorkspaceAgent } from '@app/modules/workspace-shell/agent/useDocumentWorkspaceAgent';
import type {
    IUseDocumentWorkspaceAgentOptions,
    TWorkspaceAgentFitMode,
} from '@app/modules/workspace-shell/agent/documentWorkspaceAgentTypes';
import { createDefaultWorkspaceViewerCapabilities } from '@app/types/workspaceExpose';

function createAgentOptions(overrides: Partial<IUseDocumentWorkspaceAgentOptions> = {}): IUseDocumentWorkspaceAgentOptions {
    const bookmarkItems = ref<IPdfBookmarkEntry[]>([]);
    const pageLabelRanges = ref([
        {
            startPage: 1,
            style: 'D' as const,
            prefix: '',
            startNumber: 1,
        },
    ]);
    const showSidebar = ref(false);
    const sidebarTab = ref<'annotations' | 'bookmarks' | 'thumbnails' | 'search'>('annotations');

    return {
        annotationComments: ref<IAnnotationCommentSummary[]>([]),
        annotationCommentsStatus: ref<TAnnotationCommentsStatus>('ready'),
        annotationInventory: ref<IAnnotationInventoryCompleteness | null>(null),
        annotationDirty: ref(false),
        annotationTool: ref<TAnnotationTool>('none'),
        bookmarkItems,
        bookmarksDirty: ref(false),
        canSave: ref(false),
        canUndo: ref(false),
        canRedo: ref(false),
        isMutationLocked: ref(false),
        closeAllDropdowns: vi.fn(),
        continuousScroll: ref(false),
        currentPage: ref(1),
        documentIdentity: ref<IDocumentRevisionInfo | null>(null),
        fitMode: ref<TWorkspaceAgentFitMode>('width'),
        handleActualSize: vi.fn(),
        handleAnnotationFocusComment: vi.fn(async () => undefined),
        handleAnnotationToolChange: vi.fn(),
        handleBookmarksChange: vi.fn(({ bookmarks }) => {
            bookmarkItems.value = bookmarks;
        }),
        getBookmarksRevision: () => 0,
        updateTextMarkupColorWithHistory: vi.fn(() => true),
        handleDeleteAnnotationComment: vi.fn(async () => true),
        handleDropdownOpen: vi.fn(),
        handleExportDocx: vi.fn(async () => undefined),
        handleExportImages: vi.fn(async () => undefined),
        handleExportMultiPageTiff: vi.fn(async () => undefined),
        handleFitMode: vi.fn(),
        handleGoToPage: vi.fn(),
        handleOpenAnnotationNote: vi.fn(),
        handleOpenFileFromUi: vi.fn(async () => undefined),
        handleRepairSave: vi.fn(async () => true),
        handleOptimizePdfForInteraction: vi.fn(async () => true),
        handleUndo: vi.fn(async () => undefined),
        handleRedo: vi.fn(async () => undefined),
        handlePageLabelRangesUpdate: vi.fn((ranges) => {
            pageLabelRanges.value = ranges;
        }),
        handlePageRotate: vi.fn(async () => true),
        handlePrint: vi.fn(),
        handlePrintCurrentPage: vi.fn(async () => undefined),
        handleQuickNoteAction: vi.fn(async () => undefined),
        handleSave: vi.fn(async () => true),
        handleSaveAs: vi.fn(async () => true),
        handleZoomIn: vi.fn(),
        handleZoomOut: vi.fn(),
        hasPdf: ref(true),
        isAnySaving: ref(false),
        isDjvuMode: ref(false),
        isSameAnnotationComment: (left, right) => left.stableKey === right.stableKey,
        persistAnnotationNote: vi.fn(() => true),
        ocrPopupOpen: ref(false),
        ocr: {
            runOcrForAgent: vi.fn(async () => ({ ok: true })),
            cancelOcrForAgent: vi.fn(async () => ({ ok: true })),
            getAgentOcrSnapshot: vi.fn(() => ({})),
        },
        openConvertDialog: vi.fn(),
        originalPath: ref<TDocumentRef | null>(null),
        pageLabelRanges,
        pageLabels: ref<string[] | null>(null),
        pageLabelsDirty: ref(false),
        pageOpsDelete: vi.fn(async () => true),
        pageOpsExtract: vi.fn(async () => true),
        pageOpsInsert: vi.fn(async () => true),
        handleCropPages: vi.fn(async () => true),
        handleRemoveCrop: vi.fn(async () => true),
        pdfViewerRef: ref<IWorkspacePdfViewerAgentPort | null>(null),
        selectedThumbnailPages: ref([]),
        showConvertDialog: ref(false),
        showSidebar,
        showTextReview: ref(false),
        sidebarTab,
        sortedAnnotationNoteWindows: ref<IAnnotationNoteWindowViewModel[]>([]),
        t: () => 'Untitled',
        tabId: 'tab-1',
        totalPages: ref(3),
        updateAnnotationNoteText: vi.fn(),
        viewMode: ref<TPdfViewMode>('single'),
        viewerCapabilities: ref(createDefaultWorkspaceViewerCapabilities()),
        waitForDocumentOpenSettled: vi.fn(async () => undefined),
        workingCopyPath: ref<TDocumentRef | null>(null),
        zoom: ref(1),
        ...overrides,
    };
}

describe('createDocumentWorkspaceAgent', () => {
    it('passes OCR quality profile through the OCR start action', async () => {
        const runOcrForAgent = vi.fn<IOcrPopupAgentExpose['runOcrForAgent']>(async () => ({ ok: true }));
        const handleDropdownOpen = vi.fn();
        const ocr = {
            runOcrForAgent,
            cancelOcrForAgent: vi.fn(async () => ({ ok: true })),
            getAgentOcrSnapshot: vi.fn(() => ({})),
        };
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                handleDropdownOpen,
                ocr,
            }),
        );

        await expect(
            agent.runAgentAction('ocr.start', {
                pageRange: 'all',
                languages: ['rus', 'eng', 'ell', 'heb'],
                qualityProfile: 'poor-scan',
                preprocessingMode: 'clean',
                pageSegmentationMode: 11,
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'ocr.start',
            tabId: 'tab-1',
        });

        expect(handleDropdownOpen).toHaveBeenCalledWith('ocr', true);
        expect(runOcrForAgent.mock.lastCall?.[0]).toEqual({
            pageRange: 'all',
            languages: ['rus', 'eng', 'ell', 'heb'],
            qualityProfile: 'poor-scan',
            preprocessingMode: 'clean',
            pageSegmentationMode: 11,
            supersessionPolicy: 'replace-all',
            replaceAllAcknowledged: true,
            open: true,
        });
    });

    it('drops invalid OCR tuning inputs before invoking the popup', async () => {
        const runOcrForAgent = vi.fn<IOcrPopupAgentExpose['runOcrForAgent']>(async () => ({ ok: true }));
        const ocr = {
            runOcrForAgent,
            cancelOcrForAgent: vi.fn(async () => ({ ok: true })),
            getAgentOcrSnapshot: vi.fn(() => ({})),
        };
        const agent = createDocumentWorkspaceAgent(createAgentOptions({ ocr }));

        await agent.runAgentAction('ocr.start', {
            qualityProfile: 'stock',
            preprocessingMode: 'maybe',
            selectedLanguages: ['rus'],
        });

        expect(runOcrForAgent.mock.lastCall?.[0]).toEqual({ open: true });
    });

    it.each([
        { input: { languages: [] }, reason: 'Choose an OCR language to recognize' },
        { input: { languages: ['hebx'] }, reason: 'Unsupported OCR language: hebx' },
        { input: { languages: ['hebx', 'eng'] }, reason: 'Unsupported OCR language: hebx' },
        { input: { languages: ['eng', 'eng'] }, reason: 'Duplicate OCR language: eng' },
        {
            input: { languages: ['eng', 'rus', 'ell', 'heb', 'deu'] },
            reason: 'OCR recognition accepts at most 4 languages per request',
        },
        { input: { pageSegmentationMode: 42 }, reason: 'pageSegmentationMode must be one of the output-capable Tesseract modes' },
        { input: { supersessionPolicy: 'replace-all' }, reason: 'replace-all OCR requires replaceAllAcknowledged=true' },
    ])('refuses an OCR request desktop and browser OCR would refuse: $reason', async ({ input, reason }) => {
        const runOcrForAgent = vi.fn<IOcrPopupAgentExpose['runOcrForAgent']>(async () => ({ ok: true }));
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                ocr: {
                    runOcrForAgent,
                    cancelOcrForAgent: vi.fn(async () => ({ ok: true })),
                    getAgentOcrSnapshot: vi.fn(() => ({})),
                },
            }),
        );

        await expect(agent.runAgentAction('ocr.start', input)).rejects.toThrow(reason);
        expect(runOcrForAgent).not.toHaveBeenCalled();
    });

    it('allows export.docx to cancel an in-flight DOCX export while refusing it when another job holds the lock', async () => {
        const isMutationLocked = ref(true);
        const isExportingDocx = ref(false);
        const handleExportDocx = vi.fn(async () => undefined);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                isMutationLocked,
                isExportingDocx,
                handleExportDocx,
            }),
        );

        await expect(agent.runAgentAction('export.docx', {})).resolves.toMatchObject({
            ok: false,
            blocked: true,
            reason: 'document-busy',
            retryable: true,
        });
        expect(handleExportDocx).not.toHaveBeenCalled();

        isExportingDocx.value = true;
        await expect(agent.runAgentAction('export.docx', {})).resolves.toMatchObject({
            ok: true,
            actionId: 'export.docx',
        });
        expect(handleExportDocx).toHaveBeenCalledTimes(1);
    });

    it('rechecks isMutationLocked after whenPageLabelsSettled before mutating page label ranges', async () => {
        const isMutationLocked = ref(false);
        const settled = Promise.withResolvers<void>();
        const handlePageLabelRangesUpdate = vi.fn();
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                isMutationLocked,
                whenPageLabelsSettled: () => settled.promise,
                handlePageLabelRangesUpdate,
            }),
        );

        const pending = agent.runAgentAction('page_labels.set_ranges', {
            ranges: [{ startPage: 1, style: 'r', prefix: '', startNumber: 1 }],
        });

        isMutationLocked.value = true;
        settled.resolve();

        await expect(pending).resolves.toMatchObject({
            ok: false,
            blocked: true,
            reason: 'document-busy',
            retryable: true,
        });
        expect(handlePageLabelRangesUpdate).not.toHaveBeenCalled();
    });
});
