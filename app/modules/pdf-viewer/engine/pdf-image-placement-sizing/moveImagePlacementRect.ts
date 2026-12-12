import type { IPoint2D } from '@contracts/geometry';
import {
    getRectCenter,
    toRadians,
    toRectFromCenter,
    type IImagePlacementContainerRect,
    type IImagePlacementRectPx,
} from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/pdfImagePlacementGeometry';

interface IImagePlacementMoveOptions {
    originRectPx: IImagePlacementRectPx;
    containerRect: IImagePlacementContainerRect;
    deltaX: number;
    deltaY: number;
    rotationDegrees?: number;
}

function getRotatedBoundingSize(width: number, height: number, rotationDegrees: number) {
    const radians = toRadians(rotationDegrees);
    const absCos = Math.abs(Math.cos(radians));
    const absSin = Math.abs(Math.sin(radians));

    return {
        width: width * absCos + height * absSin,
        height: width * absSin + height * absCos,
    };
}

function clampCenterToContainer(
    center: IPoint2D,
    containerRect: IImagePlacementContainerRect,
    width: number,
    height: number,
    rotationDegrees: number,
) {
    const bounding = getRotatedBoundingSize(width, height, rotationDegrees);

    return {
        x: Math.min(Math.max(center.x, bounding.width / 2), containerRect.width - bounding.width / 2),
        y: Math.min(Math.max(center.y, bounding.height / 2), containerRect.height - bounding.height / 2),
    };
}

export function moveImagePlacementRect(options: IImagePlacementMoveOptions): IImagePlacementRectPx {
    const { originRectPx, containerRect, deltaX, deltaY, rotationDegrees = 0 } = options;
    const originCenter = getRectCenter(originRectPx);
    const nextCenter = clampCenterToContainer(
        {
            x: originCenter.x + deltaX,
            y: originCenter.y + deltaY,
        },
        containerRect,
        originRectPx.width,
        originRectPx.height,
        rotationDegrees,
    );

    return toRectFromCenter(nextCenter, originRectPx.width, originRectPx.height);
}
