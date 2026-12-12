// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPdfTextLayer } from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';

// Surplus EMC operators must never allow spans to escape this page's text
// layer or leave its render promise pending.
const FONT_NAME = 'g_d0_f1';

const TEXT_CONTENT_STYLES = {
    [FONT_NAME]: {
        ascent: 0.8,
        descent: -0.2,
        fontFamily: 'sans-serif',
        vertical: false,
    },
};

const VIEWPORT = {
    rawDims: {
        pageHeight: 100,
        pageWidth: 100,
        pageX: 0,
        pageY: 0,
    },
    rotation: 0,
    scale: 1,
};

function markedContentItem(type: string) {
    return {
        str: undefined,
        type,
    };
}

function textItem(str: string) {
    return {
        dir: 'ltr',
        fontName: FONT_NAME,
        hasEOL: false,
        height: 10,
        str,
        transform: [10, 0, 0, 10, 0, 0],
        width: 10,
    };
}

/**
 * `createPdfTextLayer` measures glyphs on a real 2D context to lay text out.
 * happy-dom has no canvas, so the layout numbers come from this stub while the
 * assertions below verify DOM structure.
 */
function stubCanvasMeasurement() {
    const canvas = document.createElement('canvas');
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(
        () =>
            ({
                canvas,
                font: '',
                measureText: (text: string) => ({
                    fontBoundingBoxAscent: 8,
                    fontBoundingBoxDescent: 2,
                    width: text.length * 5,
                }),
            }) as never,
    );
}

describe('PDF text layer marked content guard', () => {
    afterEach(() => {
        vi.restoreAllMocks();
        document.body.innerHTML = '';
    });

    it('keeps rendering into its own container when marked content is unbalanced', async () => {
        stubCanvasMeasurement();
        const container = document.createElement('div');
        document.body.append(container);

        const textLayer = createPdfTextLayer({
            container,
            textContentSource: {
                items: [
                    markedContentItem('beginMarkedContent'),
                    markedContentItem('endMarkedContent'),
                    markedContentItem('endMarkedContent'),
                    markedContentItem('endMarkedContent'),
                    markedContentItem('beginMarkedContent'),
                    textItem('page text'),
                ],
                styles: TEXT_CONTENT_STYLES,
            },
            viewport: VIEWPORT,
        } as never);

        await expect(textLayer.render()).resolves.toBeUndefined();
        expect(container.textContent).toContain('page text');
        expect(document.body.textContent).toBe(container.textContent);
    });

    it('rejects the render promise instead of leaving it pending when the stream fails', async () => {
        stubCanvasMeasurement();
        const container = document.createElement('div');
        document.body.append(container);

        const textLayer = createPdfTextLayer({
            container,
            textContentSource: {
                items: [{ str: 'unreadable' }],
                styles: {},
            },
            viewport: VIEWPORT,
        } as never);

        await expect(textLayer.render()).rejects.toBeInstanceOf(Error);
    });
});
