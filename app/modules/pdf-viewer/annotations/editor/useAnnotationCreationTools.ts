import type {
    IPlacedImageEntity,
    INoteEntity,
    IShapeEntity,
    ITextBoxEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { IAnnotationEditorSurface } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import type { IAnnotationMarkerRect, TAnnotationTool, TDrawableShapeType } from '@app/types/annotations';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { requirePageIndex } from '@contracts/pageNumbers';
import type { TPenPressureResponse } from '@contracts/shared';
import { beginShapeDrawing, finishDrawingShape, type IShapeDrawing } from '@app/modules/pdf-viewer/tools/annotationShapeDrawing';
import { toCanonicalShapeEntity } from '@app/modules/pdf-viewer/annotations/annotationApplication';

interface IUseAnnotationCreationToolsOptions {
    surface: IAnnotationEditorSurface;
}

export interface IAnnotationCreationTools {
    create(
        tool: TAnnotationTool,
        pageIndex: number,
        rect: IAnnotationMarkerRect,
        stampImage?: IPlacedImageEntity['image'],
        rotation?: ITextBoxEntity['rotation'],
    ): ITextBoxEntity | INoteEntity | IPlacedImageEntity | null;
    beginShape(
        pageIndex: number,
        tool: TDrawableShapeType,
        point: {
            x: number;
            y: number;
        },
        pressure?: TPenPressureResponse,
    ): IShapeDrawing;
    finishShape(drawing: IShapeDrawing): IShapeEntity | null;
}

export const useAnnotationCreationTools = (options: IUseAnnotationCreationToolsOptions): IAnnotationCreationTools => {
    return {
        create(tool, pageIndex, rect, stampImage, rotation) {
            if (tool === 'text') {
                const entity =
                    rotation === undefined || rotation === 0
                        ? options.surface.createTextBoxAt(pageIndex, rect)
                        : options.surface.createTextBoxAt(pageIndex, rect, { rotation });
                options.surface.select([entity.identity.id]);
                return entity;
            }

            if (tool === 'note') {
                const entity = options.surface.createNoteAt(pageIndex, rect);
                options.surface.select([entity.identity.id]);
                return entity;
            }

            if (tool === 'stamp' && stampImage) {
                const entity = options.surface.createStampAt(pageIndex, rect, stampImage);
                options.surface.select([entity.identity.id]);
                return entity;
            }

            return null;
        },
        beginShape(pageIndex, tool, point, pressure) {
            const settings = options.surface.settings.value ?? DEFAULT_ANNOTATION_SETTINGS;
            return beginShapeDrawing(requirePageIndex(pageIndex), tool, point.x, point.y, settings, pressure);
        },
        finishShape(drawing) {
            const finished = finishDrawingShape(drawing.shape());
            return finished ? toCanonicalShapeEntity(finished, asAnnotationId(finished.id)) : null;
        },
    };
};
