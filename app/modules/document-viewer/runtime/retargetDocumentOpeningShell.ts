import type { IRecentReadingView } from '@contracts/recentReadingView';

export type TDocumentOpenSurfacePresentation = 'idle' | 'page-shell' | 'committed' | 'failed';
export type TDocumentOpenSurfaceVisualPresentation = Exclude<TDocumentOpenSurfacePresentation, 'failed'>;

export interface IDocumentOpenSurfaceGeometry {
    readonly width: number;
    readonly height: number;
    readonly margin: number;
}

export interface IDocumentOpenSurfacePageFrame {
    readonly generation: number;
    readonly ownerId: string;
    readonly pageNumber: number;
    readonly intentKey: string;
    readonly style: Readonly<Record<string, string>>;
    /** Fit scale computed for this opening frame, avoiding reverse CSS-width inference. */
    readonly scale?: number | undefined;
    /** Target available row height when opened in continuous per-row Fit Height. */
    readonly targetRowHeight?: number | undefined;
    /** Modeled trailing virtual spacer height when full page geometry is available. */
    readonly trailingSpacerHeight?: number | undefined;
}

export interface IDocumentOpenSurfacePageGeometry {
    readonly documentId: string;
    readonly pageNumber: number;
    readonly pageCount: number;
    readonly width: number;
    readonly height: number;
    readonly rotation: number;
    /** Widest displayed page width, when the source reports its document-wide Fit Width. */
    readonly widestPageWidth?: number;
    /** Tallest displayed page height: the document-wide Fit Width of a quarter-turned view. */
    readonly tallestPageHeight?: number;
    readonly size?: number;
    readonly modifiedAt?: number;
    /** Where the reader left these bytes; the opening frame shows that view. */
    readonly readingView?: IRecentReadingView | null;
    /** Every page's exact shape, in order, when the open starts at a reader's place. */
    readonly pages?:
        | ReadonlyArray<{
              readonly widthPoints: number;
              readonly heightPoints: number;
              readonly rotation: number;
              readonly userUnit: number;
          }>
        | null
        | undefined;
}

export interface IDocumentOpenSurfaceVisualState {
    presentation: TDocumentOpenSurfaceVisualPresentation;
    geometry: IDocumentOpenSurfaceGeometry | null;
    openingPageGeometry: IDocumentOpenSurfacePageGeometry | null;
    openingPageFrame: IDocumentOpenSurfacePageFrame | null;
    committedViewportPosition: {
        readonly viewportIntentId: string;
        readonly left: number;
        readonly top: number;
    } | null;
}

export function retargetDocumentOpeningShell<TVisual extends IDocumentOpenSurfaceVisualState>(
    visual: TVisual,
    pageNumber: number,
): TVisual {
    return {
        ...visual,
        presentation: 'page-shell',
        openingPageGeometry:
            visual.openingPageGeometry === null
                ? null
                : Object.freeze({
                      ...visual.openingPageGeometry,
                      pageNumber,
                  }),
        openingPageFrame:
            visual.openingPageFrame === null
                ? null
                : Object.freeze({
                      ...visual.openingPageFrame,
                      pageNumber,
                  }),
        committedViewportPosition: null,
    };
}
