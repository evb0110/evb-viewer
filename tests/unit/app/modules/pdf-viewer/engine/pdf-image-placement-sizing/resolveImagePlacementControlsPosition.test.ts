import { describe, expect, it } from 'vitest';
import {
    resolveImagePlacementControlsPosition,
    type IImagePlacementClientBox,
} from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/resolveImagePlacementControlsPosition';

const visible: IImagePlacementClientBox = {
    left: 100,
    top: 50,
    right: 900,
    bottom: 650,
};
const controlsWidth = 220;
const controlsHeight = 34;
const gapPx = 10;

function box(left: number, top: number, width: number, height: number): IImagePlacementClientBox {
    return {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
}

/** A small image with its rotate handle 47 px above, as an unrotated placement draws it. */
function resolveAt(left: number, top: number) {
    const frame = box(left, top, 80, 60);
    const position = resolveImagePlacementControlsPosition({
        frame,
        occupied: { ...frame, top: frame.top - 47 },
        visible,
        controlsWidth,
        controlsHeight,
        gapPx,
    });
    if (!position) {
        throw new Error('Expected a clamped controls position');
    }
    const client = box(frame.left + position.left, frame.top + position.top, controlsWidth, controlsHeight);
    return { position, client };
}

function expectInside(client: IImagePlacementClientBox) {
    expect(client.left).toBeGreaterThanOrEqual(visible.left + gapPx);
    expect(client.right).toBeLessThanOrEqual(visible.right - gapPx);
    expect(client.top).toBeGreaterThanOrEqual(visible.top + gapPx);
    expect(client.bottom).toBeLessThanOrEqual(visible.bottom - gapPx);
}

describe('resolveImagePlacementControlsPosition', () => {
    it('keeps the bar below and start-aligned when it fits', () => {
        const { position } = resolveAt(300, 200);
        expect(position).toEqual({
            left: 0,
            top: 60 + gapPx,
            side: 'below',
        });
    });

    it.each([
        ['top-left', 100, 50],
        ['top-right', 820, 50],
        ['bottom-left', 100, 590],
        ['bottom-right', 820, 590],
    ])('keeps Apply inside the viewport for an image at the %s page edge', (_edge, left, top) => {
        const { client } = resolveAt(left, top);
        expectInside(client);
    });

    it('flips above the image and its rotate handle when below would leave the viewport', () => {
        const { position, client } = resolveAt(820, 590);
        expect(position.side).toBe('above');
        expect(client.bottom).toBe(590 - 47 - gapPx);
    });

    it('leaves the bar beside an image scrolled fully out of view', () => {
        const frame = box(300, 700, 80, 60);
        expect(
            resolveImagePlacementControlsPosition({
                frame,
                occupied: frame,
                visible,
                controlsWidth,
                controlsHeight,
                gapPx,
            }),
        ).toBeNull();
    });
});
