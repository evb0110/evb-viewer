import { createCanvas, loadImage } from '@napi-rs/canvas';

interface ISearchHighlightPaintViewportRect {
    bottom: number;
    left: number;
    right: number;
    top: number;
}

interface ISearchHighlightPaintViewportSize {
    height: number;
    width: number;
}

function isWarmHighlightPixel(red: number, green: number, blue: number, alpha: number) {
    return alpha > 0 && red > 175 && green > 95 && red - blue > 45 && green - blue > 20;
}

export async function countWarmHighlightPixels(
    screenshot: Uint8Array,
    viewportRect: ISearchHighlightPaintViewportRect,
    viewportSize: ISearchHighlightPaintViewportSize,
    orangeOnly = false,
) {
    const image = await loadImage(Buffer.from(screenshot));
    const canvas = createCanvas(image.width, image.height);
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);

    const scaleX = image.width / viewportSize.width;
    const scaleY = image.height / viewportSize.height;
    const startX = Math.max(0, Math.floor(viewportRect.left * scaleX));
    const endX = Math.min(image.width, Math.ceil(viewportRect.right * scaleX));
    const startY = Math.max(0, Math.floor(viewportRect.top * scaleY));
    const endY = Math.min(image.height, Math.ceil(viewportRect.bottom * scaleY));
    if (endX <= startX || endY <= startY) {
        return 0;
    }

    const pixels = context.getImageData(startX, startY, endX - startX, endY - startY).data;
    let count = 0;
    for (let index = 0; index < pixels.length; index += 4) {
        if (
            isWarmHighlightPixel(pixels[index] ?? 0, pixels[index + 1] ?? 0, pixels[index + 2] ?? 0, pixels[index + 3] ?? 0) &&
            (!orangeOnly || (pixels[index] ?? 0) - (pixels[index + 1] ?? 0) > 25)
        ) {
            count += 1;
        }
    }
    return count;
}
