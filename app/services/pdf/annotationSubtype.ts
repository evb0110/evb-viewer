import type { TTranslationKey } from '@i18n-app';

type TAnnotationLabelKey = Extract<
    TTranslationKey,
    | 'annotations.annotationLabel'
    | 'annotations.highlightLabel'
    | 'annotations.underlineLabel'
    | 'annotations.squiggleLabel'
    | 'annotations.strikeOutLabel'
    | 'annotations.popUpNoteLabel'
    | 'annotations.text'
    | 'annotations.freehandLineLabel'
    | 'annotations.line'
    | 'annotations.arrow'
    | 'annotations.rectangleLabel'
    | 'annotations.circle'
    | 'annotations.polygonLabel'
    | 'annotations.stamp'
    | 'annotations.imageLabel'
>;

export interface IAnnotationKindLabelDescriptor {
    key: TAnnotationLabelKey;
    fallback: string;
}

function createAnnotationKindLabelDescriptor(key: TAnnotationLabelKey, fallback: string): IAnnotationKindLabelDescriptor {
    return {
        key,
        fallback,
    };
}

function normalizeAnnotationSubtype(subtype: string | null | undefined) {
    return (subtype ?? '').trim().toLowerCase();
}

const annotationKindLabelBySubtype = new Map<string, IAnnotationKindLabelDescriptor>([
    ['highlight', createAnnotationKindLabelDescriptor('annotations.highlightLabel', 'Highlight')],
    ['underline', createAnnotationKindLabelDescriptor('annotations.underlineLabel', 'Underline')],
    ['squiggly', createAnnotationKindLabelDescriptor('annotations.squiggleLabel', 'Squiggle')],
    ['strikeout', createAnnotationKindLabelDescriptor('annotations.strikeOutLabel', 'Strike Out')],
    ['text', createAnnotationKindLabelDescriptor('annotations.popUpNoteLabel', 'Note')],
    ['note-linked', createAnnotationKindLabelDescriptor('annotations.popUpNoteLabel', 'Note')],
    ['freetext', createAnnotationKindLabelDescriptor('annotations.text', 'Text Box')],
    ['typewriter', createAnnotationKindLabelDescriptor('annotations.text', 'Text Box')],
    ['note-inline', createAnnotationKindLabelDescriptor('annotations.text', 'Text Box')],
    ['ink', createAnnotationKindLabelDescriptor('annotations.freehandLineLabel', 'Freehand Line')],
    ['line', createAnnotationKindLabelDescriptor('annotations.line', 'Line')],
    ['arrow', createAnnotationKindLabelDescriptor('annotations.arrow', 'Arrow')],
    ['straight-line', createAnnotationKindLabelDescriptor('annotations.line', 'Line')],
    ['square', createAnnotationKindLabelDescriptor('annotations.rectangleLabel', 'Rectangle')],
    ['geomsquare', createAnnotationKindLabelDescriptor('annotations.rectangleLabel', 'Rectangle')],
    ['rectangle', createAnnotationKindLabelDescriptor('annotations.rectangleLabel', 'Rectangle')],
    ['circle', createAnnotationKindLabelDescriptor('annotations.circle', 'Circle')],
    ['geomcircle', createAnnotationKindLabelDescriptor('annotations.circle', 'Circle')],
    ['ellipse', createAnnotationKindLabelDescriptor('annotations.circle', 'Circle')],
    ['polygon', createAnnotationKindLabelDescriptor('annotations.polygonLabel', 'Polygon')],
    ['polyline', createAnnotationKindLabelDescriptor('annotations.freehandLineLabel', 'Freehand Line')],
    ['stamp', createAnnotationKindLabelDescriptor('annotations.imageLabel', 'Image')],
]);

const fallbackAnnotationKindLabel = createAnnotationKindLabelDescriptor('annotations.annotationLabel', 'Annotation');

const textMarkupSubtypes = new Set(['highlight', 'underline', 'squiggly', 'strikeout']);

export function annotationKindLabelFromSubtype(subtype: string | null | undefined): IAnnotationKindLabelDescriptor {
    return annotationKindLabelBySubtype.get(normalizeAnnotationSubtype(subtype)) ?? fallbackAnnotationKindLabel;
}

export function isTextMarkupSubtype(subtype: string | null | undefined) {
    return textMarkupSubtypes.has(normalizeAnnotationSubtype(subtype));
}
