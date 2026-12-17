import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { effectScope, ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IPageIdentityDelta, TPageIdentityRangeOperation } from '@contracts/electronApiPageOps';
import type { IPageMoveRangeSegment, TPageMoveOperation, TPageSelection } from '@pdf-core/pdfPageSelection';
import {
    createAllPageSelection,
    createExplicitPageSelection,
    createPageNumberAfterPageMove,
    pageSelectionCount,
    requirePageNumber,
} from '@pdf-core/pdfPageSelection';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import { createDocumentViews, type IDocumentViewPort } from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { useWorkspaceViewerShellState } from '@app/modules/workspace-shell/composables/useWorkspaceViewerShellState';
import { usePageOpsHandlers } from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import { createPdfSourceJob, settlePdfSourceJob } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import { cast } from '@tests/helpers/cast';

type TPageOpsSpy = ReturnType<typeof vi.fn<(...args: unknown[]) => void>>;

interface IPageOpsHarnessControl {
    nextOutcome: 'succeed' | 'fail' | 'cancel' | 'stale';
    beforeCommit?: () => void;
    duringHistoryRead?: () => Promise<void> | void;
    deletePagesSpy: TPageOpsSpy;
    deletePageRangesSpy: TPageOpsSpy;
    insertPagesSpy: TPageOpsSpy;
    reorderPagesSpy: TPageOpsSpy;
    movePagesSpy: TPageOpsSpy;
    rotatePagesSpy: TPageOpsSpy;
}

const pageOpsControl = vi.hoisted((): { current: IPageOpsHarnessControl | null } => ({
    current: null,
}));

function buildDeleteDelta(deletedPages: readonly number[], previousPageCount: number): IPageIdentityDelta {
    const sortedDeleted = [...new Set(deletedPages)].filter((page) => page >= 1 && page <= previousPageCount).sort((a, b) => a - b);
    const ranges: TPageIdentityRangeOperation[] = [];
    let cursor = 1;
    let nextPage = 1;
    for (const page of sortedDeleted) {
        if (page > cursor) {
            const count = page - cursor;
            ranges.push({
                kind: 'retain',
                fromPageNumber: requirePageNumber(cursor),
                toPageNumber: requirePageNumber(nextPage),
                count,
            });
            nextPage += count;
        }
        ranges.push({
            kind: 'delete',
            fromPageNumber: requirePageNumber(page),
            count: 1,
        });
        cursor = page + 1;
    }
    if (cursor <= previousPageCount) {
        const count = previousPageCount - cursor + 1;
        ranges.push({
            kind: 'retain',
            fromPageNumber: requirePageNumber(cursor),
            toPageNumber: requirePageNumber(nextPage),
            count,
        });
        nextPage += count;
    }
    return {
        previousPageCount,
        nextPageCount: nextPage - 1,
        ranges,
    };
}

function buildDeleteRangesDelta(deleteRanges: readonly IPageMoveRangeSegment[], previousPageCount: number): IPageIdentityDelta {
    const sorted = [...deleteRanges].sort((a, b) => a.startPage - b.startPage);
    const ranges: TPageIdentityRangeOperation[] = [];
    let cursor = 1;
    let nextPage = 1;
    for (const range of sorted) {
        if (range.startPage > cursor) {
            const count = range.startPage - cursor;
            ranges.push({
                kind: 'retain',
                fromPageNumber: requirePageNumber(cursor),
                toPageNumber: requirePageNumber(nextPage),
                count,
            });
            nextPage += count;
        }
        ranges.push({
            kind: 'delete',
            fromPageNumber: requirePageNumber(range.startPage),
            count: range.endPage - range.startPage + 1,
        });
        cursor = range.endPage + 1;
    }
    if (cursor <= previousPageCount) {
        const count = previousPageCount - cursor + 1;
        ranges.push({
            kind: 'retain',
            fromPageNumber: requirePageNumber(cursor),
            toPageNumber: requirePageNumber(nextPage),
            count,
        });
        nextPage += count;
    }
    return {
        previousPageCount,
        nextPageCount: nextPage - 1,
        ranges,
    };
}

function buildInsertDelta(previousPageCount: number, afterPage: number, insertedCount = 1): IPageIdentityDelta {
    const ranges: TPageIdentityRangeOperation[] = [];
    if (afterPage > 0) {
        ranges.push({
            kind: 'retain',
            fromPageNumber: requirePageNumber(1),
            toPageNumber: requirePageNumber(1),
            count: afterPage,
        });
    }
    ranges.push({
        kind: 'insert',
        toPageNumber: requirePageNumber(afterPage + 1),
        count: insertedCount,
        identitySeed: 'test-insert',
    });
    if (afterPage < previousPageCount) {
        ranges.push({
            kind: 'retain',
            fromPageNumber: requirePageNumber(afterPage + 1),
            toPageNumber: requirePageNumber(afterPage + 1 + insertedCount),
            count: previousPageCount - afterPage,
        });
    }
    return {
        previousPageCount,
        nextPageCount: previousPageCount + insertedCount,
        ranges,
    };
}

function buildMoveDelta(move: TPageMoveOperation): IPageIdentityDelta {
    const mapAfter = createPageNumberAfterPageMove(move);
    const pages = new Array<{ fromPageNumber: ReturnType<typeof requirePageNumber> }>(move.pageCount);
    for (let oldPage = 1; oldPage <= move.pageCount; oldPage += 1) {
        pages[mapAfter(oldPage) - 1] = { fromPageNumber: requirePageNumber(oldPage) };
    }
    return {
        previousPageCount: move.pageCount,
        pages,
    };
}

vi.mock('@app/modules/pdf-viewer/public/viewerState', () => ({
    usePageOperations: (options: {
        reloadWorkingCopyIntoHistory: (opts?: { pageIdentityDelta?: IPageIdentityDelta }) => Promise<boolean>;
    }) => {
        async function commit(delta: IPageIdentityDelta) {
            const control = pageOpsControl.current;
            if (!control || control.nextOutcome === 'fail' || control.nextOutcome === 'cancel') {
                return false;
            }
            control.beforeCommit?.();
            return options.reloadWorkingCopyIntoHistory({ pageIdentityDelta: delta });
        }
        return {
            isOperationInProgress: ref(false),
            batchProgress: ref(null),
            lastOutcome: ref(null),
            cancelState: ref('idle'),
            canCancelOperation: ref(false),
            cancelActiveOperation: vi.fn(),
            deletePages: (pages: number[] | TPageSelection, expectedTotalPages: number, onCommitted?: unknown) => {
                pageOpsControl.current?.deletePagesSpy(pages, expectedTotalPages, onCommitted);
                const list = Array.isArray(pages) ? pages : [];
                if (list.length === 0 || list.length >= expectedTotalPages) {
                    return Promise.resolve(false);
                }
                return commit(buildDeleteDelta(list, expectedTotalPages));
            },
            deletePageRanges: (ranges: IPageMoveRangeSegment[], expectedTotalPages: number, onCommitted?: unknown) => {
                pageOpsControl.current?.deletePageRangesSpy(ranges, expectedTotalPages, onCommitted);
                const deletedCount = ranges.reduce((sum, range) => sum + range.endPage - range.startPage + 1, 0);
                if (deletedCount === 0 || deletedCount >= expectedTotalPages) {
                    return Promise.resolve(false);
                }
                return commit(buildDeleteRangesDelta(ranges, expectedTotalPages));
            },
            extractPages: vi.fn(async () => true),
            rotatePages: (pages: number[] | TPageSelection, expectedTotalPages: number, angle: number) => {
                pageOpsControl.current?.rotatePagesSpy(pages, expectedTotalPages, angle);
                return commit({
                    previousPageCount: expectedTotalPages,
                    nextPageCount: expectedTotalPages,
                    ranges: [
                        {
                            kind: 'retain',
                            fromPageNumber: requirePageNumber(1),
                            toPageNumber: requirePageNumber(1),
                            count: expectedTotalPages,
                        },
                        {
                            kind: 'touch',
                            toPageNumber: requirePageNumber(1),
                            count: 1,
                            reason: 'rotate',
                        },
                    ],
                });
            },
            insertPages: (expectedTotalPages: number, afterPage: number) => {
                pageOpsControl.current?.insertPagesSpy(expectedTotalPages, afterPage);
                return commit(buildInsertDelta(expectedTotalPages, afterPage));
            },
            insertFile: vi.fn(async () => true),
            reorderPages: (newOrder: number[]) => {
                pageOpsControl.current?.reorderPagesSpy(newOrder);
                return commit({
                    previousPageCount: newOrder.length,
                    pages: newOrder.map((page) => ({ fromPageNumber: requirePageNumber(page) })),
                });
            },
            movePages: (move: TPageMoveOperation) => {
                pageOpsControl.current?.movePagesSpy(move);
                return commit(buildMoveDelta(move));
            },
            cropPages: vi.fn(async () => true),
            removeCrop: vi.fn(async () => true),
        };
    },
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentWorkingCopyCapability: () => ({}),
}));

function createHandlers(leftSelected: number[] | TPageSelection, totalPageCount: number, siblingSelected: number[] | TPageSelection = []) {
    const scope = effectScope();
    onTestFinished(() => scope.stop());

    const control: IPageOpsHarnessControl = {
        nextOutcome: 'succeed',
        deletePagesSpy: vi.fn(),
        deletePageRangesSpy: vi.fn(),
        insertPagesSpy: vi.fn(),
        reorderPagesSpy: vi.fn(),
        movePagesSpy: vi.fn(),
        rotatePagesSpy: vi.fn(),
    };
    pageOpsControl.current = control;

    const controller = createWorkspaceDocumentController({ tabId: 'left' });
    controller.addView('right');
    const views = scope.run(() => createDocumentViews(controller))!;
    const pageCount = ref(totalPageCount);

    const mountShell = (tabId: string, initial: number[] | TPageSelection) => {
        const surface = createDocumentOpenSurfaceSession();
        const shell = scope.run(() => useWorkspaceViewerShellState(null, surface))!;
        shell.djvuViewerRef.value = {
            getViewerContainer: () => null,
            scrollToPage: () => undefined,
            getPageCount: () => pageCount.value,
        };
        if (Array.isArray(initial)) {
            shell.setSelectedThumbnailPages(initial);
        } else {
            shell.setSelectedPageSelection(initial);
        }
        const closePageContextMenu = vi.fn();
        const detach = views.attachView(
            cast<IDocumentViewPort>({
                tabId,
                isActive: ref(tabId === 'left'),
                openSurface: surface,
                view: shell,
                search: {
                    resetSearchCache: vi.fn(),
                    closeSearch: vi.fn(),
                    adoptPageRotation: vi.fn(),
                },
                pageContextMenu: { closePageContextMenu },
                closeAnnotationContextMenu: vi.fn(),
                annotationTool: ref('none'),
            }),
        );
        onTestFinished(detach);
        return { shell, closePageContextMenu };
    };

    const left = mountShell('left', leftSelected);
    const right = mountShell('right', siblingSelected);

    const handlers = scope.run(() =>
        usePageOpsHandlers({
            workingCopyPath: ref<TDocumentRef | null>(null),
            pageLabels: ref<string[] | null>(null),
            bookmarkItems: ref([]),
            views,
            totalPages: views.reportedPageCount,
            commitPdfEditors: vi.fn(async () => undefined),
            beginPageRotationPreview: vi.fn(async () => undefined),
            invalidateThumbnailPages: vi.fn(),
            onExportPages: vi.fn(),
            ensureHistoryBaselineForMutation: vi.fn(async () => true),
            saveAnnotationsForPageMutation: vi.fn(async () => true),
            reloadWorkingCopyIntoHistory: async (opts) => {
                await control.duringHistoryRead?.();
                if (control.nextOutcome === 'stale') {
                    return null;
                }
                const afterPageIdentityMap = opts?.beforePageIdentityMap?.();
                if (opts?.pageIdentityDelta) {
                    views.mapPageIdentity(opts.pageIdentityDelta);
                    const nextCount = opts.pageIdentityDelta.nextPageCount ?? opts.pageIdentityDelta.pages?.length;
                    if (nextCount !== undefined) {
                        pageCount.value = nextCount;
                    }
                }
                afterPageIdentityMap?.();
                const job = createPdfSourceJob('reload', {});
                settlePdfSourceJob(job, { status: 'presented' });
                return job;
            },
            clearOcrCache: vi.fn(),
            resetSearchCache: vi.fn(),
        }),
    )!;

    const leftContextMenu = ref<{
        visible: boolean;
        clickedPage?: number | null;
        pages: number[];
        selection?: TPageSelection | null;
    }>({
        visible: false,
        pages: [],
    });

    const leftHandlers = handlers.forView({
        selectedThumbnailPages: left.shell.selectedThumbnailPages,
        selectedPageSelection: left.shell.selectedPageSelection,
        setSelectedPageSelection: left.shell.setSelectedPageSelection,
        clearCommittedSelection: left.shell.clearCommittedSelection,
        pageContextMenu: leftContextMenu,
        closePageContextMenu: left.closePageContextMenu,
        emitOpenInNewTab: vi.fn(),
    });

    return {
        control,
        pageCount,
        leftShell: left.shell,
        rightShell: right.shell,
        leftContextMenu,
        leftHandlers,
    };
}

describe('usePageOpsHandlers committed page identity selection remap', () => {
    it('removes deleted pages and shifts remaining pages accurately for unsorted deletion lists across both linked views', async () => {
        const { control, leftShell, rightShell, leftHandlers } = createHandlers([1, 2, 4, 5, 8, 10], 10, [4, 9]);

        const didDelete = await leftHandlers.pageOpsDelete([7, 2, 5], 10);

        expect(didDelete).toBe(true);
        expect(control.deletePagesSpy).toHaveBeenCalledWith([7, 2, 5], 10, undefined);
        // 1 -> 1 (0 deleted < 1), 2 -> deleted, 4 -> 3 (1 deleted < 4), 5 -> deleted,
        // 8 -> 5 (3 deleted < 8), 10 -> 7 (3 deleted < 10)
        expect(leftShell.selectedThumbnailPages.value).toEqual([1, 3, 5, 7]);
        // Sibling: 4 -> 3, 9 -> 6
        expect(rightShell.selectedThumbnailPages.value).toEqual([3, 6]);
    });

    it('deselects the initiating pane on select-all keep-first delete while keeping a sibling leaf-1 selection and honoring mid-prep changes', async () => {
        const { leftShell, rightShell, leftHandlers } = createHandlers(createAllPageSelection(6), 6, [1, 4]);

        const didDelete = await leftHandlers.pageOpsDelete(leftShell.selectedPageSelection.value!, 6);
        expect(didDelete).toBe(true);
        expect(leftShell.selectedThumbnailPages.value).toEqual([]);
        expect(pageSelectionCount(leftShell.selectedPageSelection.value!)).toBe(0);
        // Sibling selected surviving leaf 1 -> remains selected at row 1.
        expect(rightShell.selectedThumbnailPages.value).toEqual([1]);

        // Refuses delete-all on a one-page document.
        leftShell.setSelectedPageSelection(createAllPageSelection(1));
        expect(await leftHandlers.pageOpsDelete(leftShell.selectedPageSelection.value!, 1)).toBe(false);
        expect(leftShell.selectedThumbnailPages.value).toEqual([1]);

        // If the initiating user changes selection during preparation before commit, their newer selection survives.
        const second = createHandlers(createAllPageSelection(6), 6, [1]);
        second.control.beforeCommit = () => {
            second.leftShell.setSelectedPageSelection(createExplicitPageSelection(6, [1]));
        };
        expect(await second.leftHandlers.pageOpsDelete(createAllPageSelection(6), 6)).toBe(true);
        expect(second.leftShell.selectedThumbnailPages.value).toEqual([1]);

        // If the initiating user selects only leaf 1 during the async working-copy read/lookup before history commit,
        // the synchronous history commit check keeps leaf 1 instead of clearing it with a stale pre-await decision.
        const third = createHandlers(createAllPageSelection(6), 6, [1]);
        third.control.duringHistoryRead = async () => {
            await Promise.resolve();
            third.leftShell.setSelectedPageSelection(createExplicitPageSelection(6, [1]));
        };
        expect(await third.leftHandlers.pageOpsDelete(third.leftShell.selectedPageSelection.value!, 6)).toBe(true);
        expect(third.leftShell.selectedThumbnailPages.value).toEqual([1]);
    });

    it('leaves selections untouched on failed, canceled, or stale edits and preserves identity on rotate', async () => {
        const { control, leftShell, rightShell, leftHandlers } = createHandlers([2, 4], 6, [4]);
        const leftBefore = leftShell.selectedPageSelection.value;
        const rightBefore = rightShell.selectedPageSelection.value;

        for (const outcome of ['fail', 'cancel', 'stale'] as const) {
            control.nextOutcome = outcome;
            expect(await leftHandlers.pageOpsDelete([1], 6)).toBe(false);
            expect(leftShell.selectedPageSelection.value).toBe(leftBefore);
            expect(rightShell.selectedPageSelection.value).toBe(rightBefore);
        }

        control.nextOutcome = 'succeed';
        expect(await leftHandlers.handlePageRotate([1], 90)).toBe(true);
        expect(leftShell.selectedPageSelection.value).toBe(leftBefore);
        expect(rightShell.selectedPageSelection.value).toBe(rightBefore);
    });
});
