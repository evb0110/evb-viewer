import type {IPdfAnnotation, IPdfPage, IPdfViewport} from '@app/types/pdfDocument';
import type {IPdfLinkService} from '@app/types/pdfLinkService';

/**
 * PDF ISO 32000-1 annotation type identifiers aligned with EVB's structural
 * annotation payload contract.
 */
export const PDF_ANNOTATION_TYPE = {
    TEXT: 1,
    LINK: 2,
    FREETEXT: 3,
    LINE: 4,
    SQUARE: 5,
    CIRCLE: 6,
    POLYGON: 7,
    POLYLINE: 8,
    HIGHLIGHT: 9,
    UNDERLINE: 10,
    SQUIGGLY: 11,
    STRIKEOUT: 12,
    STAMP: 13,
    CARET: 14,
    INK: 15,
    POPUP: 16,
    FILEATTACHMENT: 17,
    WIDGET: 20,
} as const;

/** PDF ISO 32000-1 Table 165 annotation flags (`/F`). */
export const PDF_ANNOTATION_FLAG = {
    INVISIBLE: 1 << 0,
    HIDDEN: 1 << 1,
    PRINT: 1 << 2,
    NOZOOM: 1 << 3,
    NOROTATE: 1 << 4,
    NOVIEW: 1 << 5,
    READONLY: 1 << 6,
    LOCKED: 1 << 7,
    TOGGLENOVIEW: 1 << 8,
    LOCKEDCONTENTS: 1 << 9,
} as const;

/** PDF ISO 32000-1 Table 166 border styles (`/BS /S`). */
export const PDF_ANNOTATION_BORDER_STYLE = {
    SOLID: 1,
    DASHED: 2,
    BEVELED: 3,
    INSET: 4,
    UNDERLINE: 5,
} as const;

/**
 * Only navigation-safe PDF named actions are dispatched to `linkService`.
 * Scripting, launch, and submission actions are intentionally excluded.
 */
export const SAFE_PDF_NAMED_ACTIONS: ReadonlySet<string> = new Set([
    'NextPage',
    'PrevPage',
    'FirstPage',
    'LastPage',
    'GoBack',
    'GoForward',
    'GoToPage',
]);

export type TAnnotationElementKind =
    | 'text'
    | 'link'
    | 'freetext'
    | 'line'
    | 'square'
    | 'circle'
    | 'polygon'
    | 'polyline'
    | 'highlight'
    | 'underline'
    | 'squiggly'
    | 'strikeout'
    | 'stamp'
    | 'caret'
    | 'ink'
    | 'popup'
    | 'fileattachment'
    | 'widget'
    | 'unknown';

export type TAnnotationColorValue = string | readonly number[] | ArrayLike<number> | {readonly [index: number]: number} | null | undefined;

export interface IPdfAnnotationBorderStyle {
    readonly width?: number | undefined;
    readonly rawWidth?: number | undefined;
    readonly style?: number | string | undefined;
    readonly dashArray?: readonly number[] | undefined;
    readonly horizontalCornerRadius?: number | undefined;
    readonly verticalCornerRadius?: number | undefined;
}

export interface IPdfAnnotationTextObject {
    readonly str?: string | undefined;
    readonly dir?: string | undefined;
}

export interface IPdfAnnotationChoiceOption {
    readonly exportValue?: string | undefined;
    readonly displayValue?: string | undefined;
}

export interface IPdfAnnotationDefaultAppearance {
    readonly fontSize?: number | undefined;
    readonly fontName?: string | undefined;
    readonly fontColor?: TAnnotationColorValue;
}

export interface IPdfAnnotationFileInfo {
    readonly filename?: string | undefined;
}

export interface IPdfAnnotationQuadBox {
    readonly left: number;
    readonly top: number;
    readonly width: number;
    readonly height: number;
}

export type TAnnotationQuadPointsInput =
    readonly number[] | ArrayLike<number> | readonly (readonly number[])[] | readonly IPdfAnnotationQuadBox[] | null | undefined;

export interface IPdfAnnotationOcgStateAction {
    readonly state?: readonly unknown[] | undefined;
    readonly preserveRB?: boolean | undefined;
}

/**
 * The DOM layer accepts complete annotation queries and the smaller records
 * supplied by the annotation compiler.
 */
export interface IRenderablePdfAnnotation extends IPdfAnnotation {
    readonly rect?: readonly number[] | ArrayLike<number> | undefined;
    readonly quadPoints?: TAnnotationQuadPointsInput;
    readonly rotation?: number | undefined;
    readonly noRotate?: boolean | undefined;
    readonly noHTML?: boolean | undefined;
    readonly hidden?: boolean | undefined;
    readonly oc?: unknown;
    readonly color?: TAnnotationColorValue;
    readonly backgroundColor?: TAnnotationColorValue;
    readonly borderColor?: TAnnotationColorValue;
    readonly borderStyle?: IPdfAnnotationBorderStyle | null | undefined;
    readonly contents?: string | undefined;
    readonly contentsObj?: IPdfAnnotationTextObject | null | undefined;
    readonly titleObj?: IPdfAnnotationTextObject | null | undefined;
    readonly overlaidText?: string | undefined;
    readonly overlaidTextClipped?: boolean | undefined;
    readonly blockedUrlLabel?: string | undefined;
    readonly name?: string | undefined;
    // Link / action fields
    readonly url?: string | null | undefined;
    readonly newWindow?: boolean | undefined;
    readonly dest?: string | unknown[] | null | undefined;
    readonly action?: string | null | undefined;
    readonly setOCGState?: IPdfAnnotationOcgStateAction | null | undefined;
    readonly attachment?: unknown;
    // FileAttachment fields
    readonly file?: IPdfAnnotationFileInfo | null | undefined;
    // Widget / form fields
    readonly fieldType?: string | null | undefined;
    readonly fieldName?: string | null | undefined;
    readonly fieldValue?: string | readonly string[] | boolean | null | undefined;
    readonly defaultFieldValue?: string | readonly string[] | null | undefined;
    readonly alternativeText?: string | null | undefined;
    readonly fieldFlags?: number | undefined;
    readonly readOnly?: boolean | undefined;
    readonly required?: boolean | undefined;
    readonly multiLine?: boolean | undefined;
    readonly password?: boolean | undefined;
    readonly comb?: boolean | undefined;
    readonly maxLen?: number | undefined;
    readonly textAlignment?: number | null | undefined;
    readonly pushButton?: boolean | undefined;
    readonly checkBox?: boolean | undefined;
    readonly radioButton?: boolean | undefined;
    readonly buttonValue?: string | null | undefined;
    readonly exportValue?: string | null | undefined;
    readonly combo?: boolean | undefined;
    readonly multiSelect?: boolean | undefined;
    readonly options?: readonly IPdfAnnotationChoiceOption[] | null | undefined;
    readonly defaultAppearanceData?: IPdfAnnotationDefaultAppearance | null | undefined;
    readonly textContent?: readonly string[] | null | undefined;
}

export type TAnnotationCanvasMapEntry = HTMLCanvasElement | readonly HTMLCanvasElement[];
export type TAnnotationCanvasMap = ReadonlyMap<string, TAnnotationCanvasMapEntry>;

export interface IRenderPdfAnnotationLayerOptions {
    div: HTMLElement;
    page: IPdfPage;
    viewport: IPdfViewport;
    annotationCanvasMap?: TAnnotationCanvasMap | null | undefined;
    linkService: IPdfLinkService;
    annotations: readonly IRenderablePdfAnnotation[];
    renderForms?: boolean | undefined;
    imageResourcesPath?: string | undefined;
    /** When known by the caller, avoids a `getComputedStyle` check for `--total-scale-factor`. */
    inheritedTotalScale?: boolean | undefined;
}

export interface IPdfAnnotationLayerUpdateOptions {
    viewport: IPdfViewport;
}

export interface IPdfAnnotationLayer {
    readonly div: HTMLElement;
    update(options: IPdfAnnotationLayerUpdateOptions): void;
    destroy(): void;
}

export interface IAnnotationRenderContext {
    readonly doc: Document;
    readonly linkService: IPdfLinkService;
    readonly annotationCanvasMap: TAnnotationCanvasMap | null;
    readonly renderForms: boolean;
    readonly imageResourcesPath: string | null;
    readonly signal: AbortSignal;
    readonly pageBounds: IPageBounds;
    readonly dontFlip: boolean;
    readonly allocateClipPathId: () => string;
}

export interface IPageBounds {
    readonly pageX: number;
    readonly pageY: number;
    readonly pageWidth: number;
    readonly pageHeight: number;
}

export type TQuarterRotation = 0 | 90 | 180 | 270;

const TYPE_CODE_TO_KIND: ReadonlyMap<number, TAnnotationElementKind> = new Map([
    [PDF_ANNOTATION_TYPE.TEXT, 'text'],
    [PDF_ANNOTATION_TYPE.LINK, 'link'],
    [PDF_ANNOTATION_TYPE.FREETEXT, 'freetext'],
    [PDF_ANNOTATION_TYPE.LINE, 'line'],
    [PDF_ANNOTATION_TYPE.SQUARE, 'square'],
    [PDF_ANNOTATION_TYPE.CIRCLE, 'circle'],
    [PDF_ANNOTATION_TYPE.POLYGON, 'polygon'],
    [PDF_ANNOTATION_TYPE.POLYLINE, 'polyline'],
    [PDF_ANNOTATION_TYPE.HIGHLIGHT, 'highlight'],
    [PDF_ANNOTATION_TYPE.UNDERLINE, 'underline'],
    [PDF_ANNOTATION_TYPE.SQUIGGLY, 'squiggly'],
    [PDF_ANNOTATION_TYPE.STRIKEOUT, 'strikeout'],
    [PDF_ANNOTATION_TYPE.STAMP, 'stamp'],
    [PDF_ANNOTATION_TYPE.CARET, 'caret'],
    [PDF_ANNOTATION_TYPE.INK, 'ink'],
    [PDF_ANNOTATION_TYPE.POPUP, 'popup'],
    [PDF_ANNOTATION_TYPE.FILEATTACHMENT, 'fileattachment'],
    [PDF_ANNOTATION_TYPE.WIDGET, 'widget'],
]);

const SUBTYPE_TO_KIND: ReadonlyMap<string, TAnnotationElementKind> = new Map([
    ['text', 'text'],
    ['link', 'link'],
    ['freetext', 'freetext'],
    ['line', 'line'],
    ['square', 'square'],
    ['circle', 'circle'],
    ['polygon', 'polygon'],
    ['polyline', 'polyline'],
    ['highlight', 'highlight'],
    ['underline', 'underline'],
    ['squiggly', 'squiggly'],
    ['strikeout', 'strikeout'],
    ['stamp', 'stamp'],
    ['caret', 'caret'],
    ['ink', 'ink'],
    ['popup', 'popup'],
    ['fileattachment', 'fileattachment'],
    ['widget', 'widget'],
]);

export function resolveAnnotationKind(annotation: IRenderablePdfAnnotation): TAnnotationElementKind {
    if (typeof annotation.annotationType === 'number') {
        const byCode = TYPE_CODE_TO_KIND.get(annotation.annotationType);
        if (byCode) {
            return byCode;
        }
    }
    if (typeof annotation.subtype === 'string') {
        const bySubtype = SUBTYPE_TO_KIND.get(annotation.subtype.trim().toLowerCase());
        if (bySubtype) {
            return bySubtype;
        }
    }
    return 'unknown';
}

/** Keep partial words available in raw annotation data, out of tooltips and accessible names. */
export function resolveLinkCaption(annotation: IRenderablePdfAnnotation): string | null {
    if (annotation.overlaidTextClipped || typeof annotation.overlaidText !== 'string') {
        return null;
    }
    return annotation.overlaidText.trim() || null;
}

export function resolveAnnotationContents(annotation: IRenderablePdfAnnotation): string | null {
    const raw = typeof annotation.contentsObj?.str === 'string' ? annotation.contentsObj.str : annotation.contents;
    if (typeof raw !== 'string') {
        return null;
    }
    const trimmed = raw.trim();
    return trimmed.length > 0 ? trimmed : null;
}

export function resolveAnnotationId(annotation: IRenderablePdfAnnotation): string | undefined {
    return typeof annotation.id === 'string' && annotation.id.length > 0 ? annotation.id : undefined;
}
