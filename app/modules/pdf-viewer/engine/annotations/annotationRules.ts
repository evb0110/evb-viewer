import {
    DRAWABLE_SHAPE_TOOLS,
    type IAnnotationCommentSummary,
    type TAnnotationTool,
    type TDrawableShapeType,
} from '@app/types/annotations';
import { isOneOf } from '@contracts/runtimeGuards';

export function isAuthoringAnnotationTool(tool: TAnnotationTool) {
    return tool !== 'none' && tool !== 'select';
}

export function isSelectionInteractionTool(tool: TAnnotationTool) {
    return tool === 'select';
}

export function isSelectionMarkupTool(tool: TAnnotationTool) {
    return tool === 'highlight' || tool === 'underline' || tool === 'strikethrough' || tool === 'squiggly';
}

export function isShapeTool(tool: TAnnotationTool): tool is TDrawableShapeType {
    return isOneOf(DRAWABLE_SHAPE_TOOLS, tool);
}

/** Tools that place a new annotation by clicking the page surface. */
export function isPlacementTool(tool: TAnnotationTool) {
    return tool === 'text' || tool === 'note' || isShapeTool(tool);
}

export function isNoteEligible(
    subtype: string | null | undefined,
    hasNote?: boolean,
    source?: IAnnotationCommentSummary['source'],
    text?: string,
) {
    if (hasNote === true) {
        return true;
    }

    const normalized = (subtype ?? '').trim().toLowerCase();
    if (
        normalized === 'text' ||
        normalized === 'note-linked' ||
        normalized === 'freetext' ||
        normalized === 'typewriter' ||
        normalized === 'note-inline' ||
        normalized.includes('popup') ||
        normalized.includes('note')
    ) {
        return true;
    }

    if (
        normalized === 'highlight' ||
        normalized === 'underline' ||
        normalized === 'strikeout' ||
        normalized === 'strikethrough' ||
        normalized === 'squiggly'
    ) {
        return true;
    }

    return source === 'editor' && typeof text === 'string' && text.trim().length > 0;
}

export function isNoteEligibleComment(comment: IAnnotationCommentSummary | null | undefined) {
    if (!comment) {
        return false;
    }
    if (comment.annotationKind) {
        return comment.annotationKind === 'note' || comment.annotationKind === 'text-markup';
    }
    return isNoteEligible(comment.subtype, comment.hasNote, comment.source, comment.text);
}
