import type { IAnnotationMarkerRect } from '@app/types/annotations';

export interface IAnnotationNotePosition {
    x: number;
    y: number;
    /**
     * The size the reader gave the window. A smaller pane displays it clamped
     * without changing it, so the window regains this size when the pane does.
     */
    width?: number;
    height?: number;
}

export interface IAnnotationNoteWindowState {
    annotationId: string;
    draftText: string;
    minimized: boolean;
    position: IAnnotationNotePosition;
    /** The view whose editor shows the open note; the others show its marker only. */
    ownerViewId?: string | null;
}

/** UI-only projection; semantic annotation data remains in AnnotationStore. */
export interface IAnnotationNoteWindowViewModel extends IAnnotationNoteWindowState {
    pageIndex: number;
    pageNumber: number;
    author: string | null;
    color?: string | null;
    createdAt: number | null;
    modifiedAt: number | null;
    markerRect: IAnnotationMarkerRect | null;
    subtype: string | null;
    source: 'pdf' | 'editor' | 'shape';
    hasNote: boolean;
    dirty: boolean;
    saving: boolean;
    error: string | null;
    order: number;
    pendingEmbeddedSave: boolean;
    isMinimized: boolean;
}
