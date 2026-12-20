import type { IPdfDocument } from '@app/types/pdfDocument';
import type { IAnnotationContextMenuPayload } from '@app/modules/pdf-viewer/engine/annotationContextMenuPayload';
import type { IAnnotationCreationFailureReport } from '@app/modules/pdf-viewer/engine/annotations/annotationCreationOutcome';
import type {
    IAnnotationCommentSummary,
    IAnnotationEditorState,
    IAnnotationModifiedPayload,
    IAnnotationSettings,
    TAnnotationSettingChange,
    TAnnotationTool,
} from '@app/types/annotations';
import type { IZoomStateAccess, TPenPressureResponse, TPdfViewRotation, TPdfViewMode } from '@contracts/shared';
import type { IPdfPageMatches, IPdfSearchMatch, TPdfSource } from '@app/types/pdfUi';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfRasterDisplayProfile } from '@app/types/pdfRasterDisplayProfile';

export interface IPdfViewerProps {
    src: TPdfSource | null;
    sourcePdfData?: Uint8Array | null | undefined;
    rasterDisplayProfile?: TPdfRasterDisplayProfile | null | undefined;
    isAnySaving?: boolean | undefined;
    /** The view's zoom owner, read and written directly. */
    zoom?: IZoomStateAccess | undefined;
    dragMode?: boolean | undefined;
    viewMode?: TPdfViewMode | undefined;
    viewRotation?: TPdfViewRotation | undefined;
    equalizePageWidths?: boolean | undefined;
    continuousScroll?: boolean | undefined;
    isActive?: boolean | undefined;
    isInteractionActive?: boolean | undefined;
    /** Keep the document session alive without mounting the reader presentation. */
    mountPresentation?: boolean | undefined;
    isResizing?: boolean | undefined;
    annotationTool?: TAnnotationTool | undefined;
    annotationCursorMode?: boolean | undefined;
    annotationKeepActive?: boolean | undefined;
    annotationSettings?: IAnnotationSettings | null | undefined;
    searchPageMatches?: Map<number, IPdfPageMatches> | undefined;
    currentSearchMatch?: IPdfSearchMatch | null | undefined;
    currentSearchMatchNavigationId?: number | undefined;
    workingCopyPath?: string | null | undefined;
    originalPath?: string | null | undefined;
    documentRevisionToken?: TDocumentRevisionToken | null | undefined;
    authorName?: string | null | undefined;
    /** Pen tablet mode: the pen uses the active tool and the mouse selects. */
    penTabletMode?: boolean | undefined;
    penPressure?: TPenPressureResponse | undefined;
}

export interface IPdfViewerEmit {
    (e: 'update:totalPages', total: number): void;
    (e: 'update:document', document: IPdfDocument | null): void;
    (e: 'load-error', error: unknown): void;
    (e: 'annotation-state', state: IAnnotationEditorState): void;
    (e: 'annotation-modified', payload?: IAnnotationModifiedPayload): void;
    (e: 'annotation-open-note', comment: IAnnotationCommentSummary): void;
    (e: 'annotation-context-menu', payload: IAnnotationContextMenuPayload): void;
    (e: 'annotation-tool-auto-reset'): void;
    (e: 'annotation-setting', payload: TAnnotationSettingChange): void;
    (e: 'annotation-comment-click', comment: IAnnotationCommentSummary): void;
    (e: 'annotation-tool-cancel'): void;
    (e: 'annotation-failure', failure: IAnnotationCreationFailureReport): void;
    (
        e: 'shape-context-menu',
        payload: {
            shapeId: string;
            clientX: number;
            clientY: number;
        },
    ): void;
    (e: 'initial-visual-ready', payload: { pageNumber: number }): void;
}
