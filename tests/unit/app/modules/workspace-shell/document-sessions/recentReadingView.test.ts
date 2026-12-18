import { beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IPdfSemanticAnchor, IRecentReadingView } from '@contracts/recentReadingView';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

const recent = vi.hoisted(() => ({ readingView: vi.fn<(source: string) => Promise<IRecentReadingView | null>>() }));
const files = vi.hoisted(() => ({ readPdfOpeningPage: vi.fn<(source: string) => Promise<number | null>>() }));
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentRecentFilesCapability: () => ({ recentFiles: recent }),
    getDocumentFilesCapability: () => files,
}));

const { followOpeningReader, finishOpeningReader, seedOpeningSource } =
    await import('@app/modules/workspace-shell/document-sessions/recentReadingView');

const source = requireDocumentRef('/tmp/working.pdf');
const remembered: IRecentReadingView = {
    currentPage: 27,
    pageCount: 40,
    zoom: 1.85,
    zoomMode: 'custom',
    viewMode: 'single',
    continuousScroll: true,
    viewRotation: 0,
};
const anchor: IPdfSemanticAnchor = {
    page: 27,
    pageXFraction: 0.5,
    pageYFraction: 0.3,
    viewportXFraction: 0.5,
    viewportYFraction: 0.5,
    affinity: 'center',
};

// An opening view: its open surface, claimed at page 1 as an open claims it,
// and the view settings a workspace shows for it.
function createOpeningView(readerMoved = () => false) {
    const openSurface = createDocumentOpenSurfaceSession();
    openSurface.begin(
        {
            documentId: '/documents/remembered.pdf',
            documentRevision: 'open-intent:test',
            provisional: true,
        },
        null,
        1,
    );
    const view = {
        zoom: 1,
        zoomMode: 'fit-width' as string,
        viewMode: 'facing' as string,
        seededSource: null as string | null,
    };
    const workspace: Pick<IWorkspaceExpose, 'followReader'> = {
        followReader: () => ({
            moved: readerMoved,
            seed: (state, seededSource) => {
                view.zoom = state.zoom ?? view.zoom;
                view.zoomMode = state.zoomMode ?? view.zoomMode;
                view.viewMode = state.viewMode ?? view.viewMode;
                view.seededSource = seededSource;
            },
            finish: () => {},
        }),
    };
    const controller = createWorkspaceDocumentController({ tabId: 'tab-a' });
    return {
        openSurface,
        view,
        controller,
        opening: followOpeningReader(controller, openSurface, workspace)!,
        readTarget: () => ({
            source: openSurface.navigationTicket.value?.request.source,
            target: openSurface.navigationTicket.value?.request.target,
        }),
    };
}

const openingPageOne = {
    source: 'restore',
    target: {
        kind: 'page',
        page: 1,
    },
};

describe('seeding a normal open from its reading view', () => {
    beforeEach(() => {
        recent.readingView.mockReset();
        recent.readingView.mockResolvedValue(remembered);
        files.readPdfOpeningPage.mockReset();
        files.readPdfOpeningPage.mockResolvedValue(null);
    });

    it("opens at the remembered page and view, as the opening's own restore", async () => {
        const opening = createOpeningView();

        await seedOpeningSource(opening.controller, source, () => Promise.resolve(40), false);

        expect(opening.readTarget()).toEqual({
            source: 'restore',
            target: {
                kind: 'page',
                page: 27,
            },
        });
        expect(opening.view).toMatchObject({
            zoom: 1.85,
            zoomMode: 'custom',
            viewMode: 'single',
            seededSource: source,
        });
    });

    it('keeps the defaults when the admitted source has another page count', async () => {
        const opening = createOpeningView();

        await seedOpeningSource(opening.controller, source, () => Promise.resolve(41), false);

        expect(opening.readTarget()).toEqual(openingPageOne);
        expect(opening.view.zoomMode).toBe('fit-width');
    });

    it('keeps the view of a reader who moved it while the open ran', async () => {
        const opening = createOpeningView(() => true);

        await seedOpeningSource(opening.controller, source, () => Promise.resolve(40), false);

        expect(opening.readTarget()).toEqual(openingPageOne);
        expect(opening.view.zoomMode).toBe('fit-width');
    });

    it("places a remembered anchor with the opening's restore navigation, not after the page is shown", async () => {
        recent.readingView.mockResolvedValue({
            ...remembered,
            anchor,
        });
        const opening = createOpeningView();
        await seedOpeningSource(opening.controller, source, () => Promise.resolve(40), false);
        finishOpeningReader(opening.controller, opening.opening);

        expect(opening.readTarget()).toEqual({
            source: 'restore',
            target: {
                kind: 'page',
                page: 27,
                anchor,
            },
        });
    });

    it('opens at the PDF /OpenAction opening page when no remembered reading view exists', async () => {
        recent.readingView.mockResolvedValue(null);
        files.readPdfOpeningPage.mockResolvedValue(2);
        const opening = createOpeningView();

        await seedOpeningSource(opening.controller, source, () => Promise.resolve(40), false);

        expect(files.readPdfOpeningPage).toHaveBeenCalledWith(source);
        expect(opening.readTarget()).toEqual({
            source: 'restore',
            target: {
                kind: 'page',
                page: 2,
            },
        });
    });

    it('prefers a remembered reading view over the PDF /OpenAction opening page', async () => {
        files.readPdfOpeningPage.mockResolvedValue(2);
        const opening = createOpeningView();

        await seedOpeningSource(opening.controller, source, () => Promise.resolve(40), false);

        expect(files.readPdfOpeningPage).not.toHaveBeenCalled();
        expect(opening.readTarget()).toEqual({
            source: 'restore',
            target: {
                kind: 'page',
                page: 27,
            },
        });
    });

    it('ignores an out-of-range PDF opening page or when the reader already moved', async () => {
        recent.readingView.mockResolvedValue(null);
        files.readPdfOpeningPage.mockResolvedValue(99);
        const outOfRange = createOpeningView();
        await seedOpeningSource(outOfRange.controller, source, () => Promise.resolve(40), false);
        expect(outOfRange.readTarget()).toEqual(openingPageOne);

        files.readPdfOpeningPage.mockResolvedValue(2);
        const moved = createOpeningView(() => true);
        await seedOpeningSource(moved.controller, source, () => Promise.resolve(40), false);
        expect(moved.readTarget()).toEqual(openingPageOne);
    });
});
