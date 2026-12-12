import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    MAX_BROWSER_DJVU_CANVAS_EDGE,
    MAX_BROWSER_DJVU_CANVAS_PIXELS,
    canAllocateDjvuCanvas,
    drawDjvuImageDataScaled,
    toOwnedArrayBuffer,
} from '@app/platform/browser-api/browserDjvuCanvas';

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('toOwnedArrayBuffer', () => {
    it('copies when the view is a window into a larger buffer', () => {
        const backing = new Uint8Array([1, 2, 3, 4, 5]);
        const view = backing.subarray(1, 4);
        const owned = toOwnedArrayBuffer(view);
        expect(owned).not.toBe(backing.buffer);
        expect([...new Uint8Array(owned)]).toEqual([2, 3, 4]);
        // The copy must be detached from the source buffer.
        backing[2] = 99;
        expect([...new Uint8Array(owned)]).toEqual([2, 3, 4]);
    });
});

describe('canAllocateDjvuCanvas and drawDjvuImageDataScaled', () => {
    it('evaluates >4,096 px dimensions statically without allocating or reading back a probe canvas', () => {
        const constructed = vi.fn();
        const getImageData = vi.fn();
        class SpyOffscreenCanvas {
            public width: number;
            public height: number;

            public constructor(width: number, height: number) {
                this.width = width;
                this.height = height;
                constructed(width, height);
            }
            public getContext() {
                return {
                    fillStyle: '',
                    fillRect: vi.fn(),
                    getImageData,
                };
            }
        }
        vi.stubGlobal('OffscreenCanvas', SpyOffscreenCanvas);

        expect(canAllocateDjvuCanvas(5_000, 5_000)).toBe(true);
        expect(canAllocateDjvuCanvas(16_384, 16_384)).toBe(true);
        expect(canAllocateDjvuCanvas(33_000, 64)).toBe(true);
        const firefoxUa = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:132.0) Gecko/20100101 Firefox/132.0';
        expect(canAllocateDjvuCanvas(32_767, 1_000, { userAgent: firefoxUa })).toBe(true);
        expect(canAllocateDjvuCanvas(32_768, 1_000, { userAgent: firefoxUa })).toBe(false);
        expect(canAllocateDjvuCanvas(20_000, 14_000)).toBe(false);
        expect(canAllocateDjvuCanvas(MAX_BROWSER_DJVU_CANVAS_EDGE + 1, 10)).toBe(false);
        expect(canAllocateDjvuCanvas(0, 100)).toBe(false);
        expect(16_384 * 16_384).toBe(MAX_BROWSER_DJVU_CANVAS_PIXELS);
        expect(constructed).not.toHaveBeenCalled();
        expect(getImageData).not.toHaveBeenCalled();
    });

    it('tiles >4,096 px images during scaled drawing instead of allocating a full-size source canvas', () => {
        const allocatedSizes: Array<{ width: number; height: number }> = [];
        class TileSpyCanvas {
            private _width: number;
            private _height: number;
            public constructor(width: number, height: number) {
                this._width = width;
                this._height = height;
                allocatedSizes.push({ width, height });
            }
            public get width() {
                return this._width;
            }
            public set width(value: number) {
                this._width = value;
                if (value > 0 && this._height > 0) {
                    allocatedSizes.push({ width: this._width, height: this._height });
                }
            }
            public get height() {
                return this._height;
            }
            public set height(value: number) {
                this._height = value;
                if (this._width > 0 && value > 0) {
                    allocatedSizes.push({ width: this._width, height: this._height });
                }
            }
            public getContext() {
                return {
                    putImageData: vi.fn(),
                };
            }
        }
        vi.stubGlobal('OffscreenCanvas', TileSpyCanvas);

        const drawImage = vi.fn();
        const targetContext = {
            imageSmoothingEnabled: false,
            imageSmoothingQuality: 'low',
            save: vi.fn(),
            beginPath: vi.fn(),
            rect: vi.fn(),
            clip: vi.fn(),
            drawImage,
            restore: vi.fn(),
        } as unknown as OffscreenCanvasRenderingContext2D;

        drawDjvuImageDataScaled(
            targetContext,
            { width: 5_000, height: 1_000, data: new Uint8ClampedArray(0) } as unknown as ImageData,
            2_500,
            500,
        );

        expect(drawImage).toHaveBeenCalledTimes(2);
        expect(allocatedSizes.every((size) => size.width <= 4_100 && size.height <= 4_100)).toBe(true);
    });

    it('enforces iOS WebKit 8,192^2 canvas bounds and classifies canvas allocation/encoding errors', async () => {
        const { DjvuCanvasAllocationError, encodeDjvuCanvas } = await import('@app/platform/browser-api/browserDjvuCanvas');
        const iosUa =
            'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';
        const ipadDesktopUa =
            'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15';

        expect(canAllocateDjvuCanvas(9_000, 9_000, { userAgent: iosUa })).toBe(false);
        expect(canAllocateDjvuCanvas(9_000, 9_000, { userAgent: ipadDesktopUa, maxTouchPoints: 5 })).toBe(false);
        expect(canAllocateDjvuCanvas(8_192, 8_192, { userAgent: iosUa })).toBe(true);
        expect(canAllocateDjvuCanvas(9_000, 9_000, { userAgent: ipadDesktopUa, maxTouchPoints: 0 })).toBe(true);

        class FailingEncodeCanvas {
            public width = 100;
            public height = 100;
            public async convertToBlob() {
                throw new DOMException('PNG encoding failed', 'EncodingError');
            }
        }
        vi.stubGlobal('OffscreenCanvas', FailingEncodeCanvas);
        const failingCanvas = new FailingEncodeCanvas() as unknown as OffscreenCanvas;
        await expect(encodeDjvuCanvas(failingCanvas, 'image/png')).rejects.toBeInstanceOf(DjvuCanvasAllocationError);
    });
});
