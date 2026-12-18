import type { IRecentReadingView } from '@contracts/recentReadingView';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import { createPageNavigationRequest } from '@app/modules/document-viewer/public/navigation';
import type { IDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import type {
    IWorkspaceDocumentController,
    IWorkspaceDocumentIdentity,
    IWorkspaceDocumentView,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { IWorkspaceViewerLifecycleHooks } from '@app/modules/workspace-shell/viewers/workspaceViewerAdapterTypes';
import { getDocumentFilesCapability, getDocumentRecentFilesCapability } from '@app/utils/platformDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';

/** The reader followed from an open's start, so their moves outrank a restored place. */
type TOpeningViewSeed = Parameters<IWorkspaceExpose['restoreViewState']>[0];

export interface IWorkspaceReaderFollow {
    moved(): boolean;
    /** Sets the open's admitted reading seed, which stands in for that source's defaults while the open runs. */
    seed(state: TOpeningViewSeed, source: TDocumentRef | null): void;
    /** Stops following the reader and withdraws the open's unused view seed. */
    finish(): void;
}

// Main proves which bytes a view belongs to from what the renderer holds: a
// PDF's working copy, or the DjVu source its open was granted.
function readSourceRef(identity: IWorkspaceDocumentIdentity) {
    return identity.isDjvu ? identity.originalPath : identity.workingCopyPath;
}

// A mounted view reads its live toolbar; an unmounted one its retained state.
function captureReadingView(view: IWorkspaceDocumentView): IRecentReadingView | null {
    const toolbar = view.toolbarSnapshot.value;
    const workspace = view.mountedWorkspace.value;
    const place = workspace
        ? toolbar
        : {
              ...toolbar,
              ...view.viewState.value,
          };
    if (toolbar.totalPages < 1) {
        return null;
    }
    const currentPage = Math.min(Math.max(1, Math.trunc(place.currentPage ?? 1)), toolbar.totalPages);
    const anchor = workspace?.captureReadingAnchor?.() ?? null;
    return {
        currentPage,
        pageCount: toolbar.totalPages,
        zoom: place.zoom,
        zoomMode: place.zoomMode,
        viewMode: place.viewMode,
        continuousScroll: place.continuousScroll,
        viewRotation: place.viewRotation ?? 0,
        // An anchor on another page than the toolbar's is not the place the reader sees.
        ...(anchor?.page === currentPage ? { anchor } : {}),
    };
}

/**
 * Remembers where the reader left the document with its Recent entry, from
 * the view `tabId` names, mounted or not. Callers await it before the source
 * it proves is released. A failed write is reported, never taken as remembered.
 */
export async function rememberReadingView(controller: IWorkspaceDocumentController | null, tabId: string) {
    const identity = controller?.snapshot.value.identity;
    const view = controller?.views.value.get(tabId);
    const sourceRef = identity ? readSourceRef(identity) : null;
    const reading = view && sourceRef ? captureReadingView(view) : null;
    if (!reading || !sourceRef) {
        return;
    }
    try {
        await getDocumentRecentFilesCapability().recentFiles.rememberReadingView(sourceRef, reading);
    } catch (error) {
        BrowserLogger.error('recent-files', 'The reading view was not remembered', error, { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' });
    }
}

/**
 * The file lifecycle seeds a normal open when its source is admitted. (An open that
 * replaces the document remembers it before it claims the view, while the
 * view still shows the old place.)
 */
export function createReadingViewLifecycleHooks(controller: IWorkspaceDocumentController): IWorkspaceViewerLifecycleHooks {
    return { beforeSourcePresented: (source, pageCount, isDjvu) => seedOpeningSource(controller, source, pageCount, isDjvu) };
}

type TOpeningSurface = Pick<IDocumentOpenSurfaceSession, 'navigate'>;
type TOpeningWorkspace = Pick<IWorkspaceExpose, 'followReader'>;

interface IOpeningReader {
    openSurface: TOpeningSurface;
    reader: IWorkspaceReaderFollow;
    workspace: TOpeningWorkspace;
}

// A document's normal open, with the surface of the view it began in and that
// view's reader, followed from the open's start. Its source admission seeds
// that view, whichever view of the document is in use by then.
const openingReaders = new WeakMap<IWorkspaceDocumentController, IOpeningReader>();

/** A normal open starts following its view's reader; a newer open replaces it. */
export function followOpeningReader(controller: IWorkspaceDocumentController, openSurface: TOpeningSurface, workspace: TOpeningWorkspace) {
    const reader = workspace.followReader?.();
    const opening = reader
        ? {
              openSurface,
              reader,
              workspace,
          }
        : null;
    if (opening) {
        openingReaders.set(controller, opening);
    }
    return opening;
}

/**
 * Seeds a normal open, before its source exists, from where main found its
 * reader left these bytes; its admission checks it against the admitted
 * source. A reader who moved first keeps their view.
 */
export function seedOpeningPreflight(controller: IWorkspaceDocumentController, view: IRecentReadingView) {
    seedOpeningView(
        controller,
        {
            ...view,
            currentPage: null,
        },
        null,
    );
}

/**
 * Seeds a normal open's view for `source` (null: the next source shown); the
 * open's end withdraws it unless shown. A reader who moved first keeps their view.
 */
export function seedOpeningView(controller: IWorkspaceDocumentController, view: TOpeningViewSeed, source: TDocumentRef | null) {
    const opening = openingReaders.get(controller);
    if (opening && !opening.reader.moved()) {
        opening.reader.seed(view, source);
    }
}

/**
 * Seeds the normal open of `sourceRef` once its source is admitted and before
 * its pages are drawn: main admits the bytes as those the reader left, the
 * admitted source itself has the page count the view was left at, and neither
 * the reader nor a newer open has moved the view since the open began.
 * The page goes out as the opening's own restore navigation, so the first page
 * drawn is the reader's.
 */
export async function seedOpeningSource(
    controller: IWorkspaceDocumentController,
    sourceRef: TDocumentRef,
    sourcePageCount: () => Promise<number | null>,
    isDjvu: boolean,
) {
    const opening = openingReaders.get(controller);
    if (!opening) {
        return;
    }
    let reading: IRecentReadingView | null = null;
    try {
        reading = await getDocumentRecentFilesCapability().recentFiles.readingView(sourceRef);
    } catch (error) {
        BrowserLogger.warn('recent-files', 'The reading view could not be read', error);
    }
    if (!reading) {
        // The open commits its DjVu identity after this admission, so the caller says what it admits.
        if (isDjvu) {
            return;
        }
        const readOpeningPage = getDocumentFilesCapability().readPdfOpeningPage;
        if (typeof readOpeningPage !== 'function') {
            return;
        }
        let openingPage: number | null = null;
        try {
            openingPage = await readOpeningPage(sourceRef);
        } catch (error) {
            BrowserLogger.debug('opening-page', 'PDF opening page could not be read', error);
        }
        if (openingPage === null || openingPage < 2) {
            return;
        }
        const pageCount = await sourcePageCount();
        if (pageCount === null || openingPage > pageCount || opening.reader.moved() || openingReaders.get(controller) !== opening) {
            return;
        }
        opening.openSurface.navigate(createPageNavigationRequest(openingPage, 'restore'));
        return;
    }
    const pageCount = await sourcePageCount();
    if (reading.pageCount !== pageCount || opening.reader.moved() || openingReaders.get(controller) !== opening) {
        return;
    }
    opening.reader.seed(
        {
            ...reading,
            currentPage: null,
        },
        sourceRef,
    );
    opening.openSurface.navigate(createPageNavigationRequest(reading.anchor?.page ?? reading.currentPage, 'restore', reading.anchor));
}

/** Ends the open's following. */
export function finishOpeningReader(controller: IWorkspaceDocumentController, opening: IOpeningReader) {
    if (openingReaders.get(controller) === opening) {
        openingReaders.delete(controller);
    }
    opening.reader.finish();
}
