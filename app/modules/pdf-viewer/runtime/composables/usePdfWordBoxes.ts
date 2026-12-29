import type { IPdfViewport } from '@app/types/pdfDocument';
import type { IOcrWord } from '@contracts/shared';
import type { TOcrIndexRotation } from '@contracts/ocrIndex';
import { createWordBoxOverlays } from '@app/modules/pdf-viewer/engine/ocr/pdf-word-box-geometry/createWordBoxOverlays';
import { transformWordBox } from '@app/modules/pdf-viewer/engine/ocr/pdf-word-box-geometry/transformWordBox';
import { BrowserLogger } from '@app/utils/browserLogger';

export const usePdfWordBoxes = () => {
    const viewportByPageContainer = new WeakMap<HTMLElement, IPdfViewport>();

    function clearWordBoxes(container: HTMLElement) {
        const boxes = container.querySelectorAll('.pdf-word-box');
        boxes.forEach((box) => box.remove());
    }

    function renderPageWordBoxes(
        pageContainer: HTMLElement,
        words: readonly IOcrWord[],
        pdfPageWidth: number | undefined,
        pdfPageHeight: number | undefined,
        currentMatchWords?: Set<string>,
        rotation: TOcrIndexRotation = 0,
        viewport?: IPdfViewport,
    ) {
        const canvas = pageContainer.querySelector<HTMLCanvasElement>('canvas');
        if (!canvas) {
            return;
        }

        const renderedPageWidth = canvas.offsetWidth;
        const renderedPageHeight = canvas.offsetHeight;
        if (viewport) {
            viewportByPageContainer.set(pageContainer, viewport);
        }

        const pageViewport = viewport ?? viewportByPageContainer.get(pageContainer);
        if (words && words.length > 0 && pdfPageWidth && pdfPageHeight) {
            const scaleX = renderedPageWidth / (pageViewport?.width ?? pdfPageWidth);
            const scaleY = renderedPageHeight / (pageViewport?.height ?? pdfPageHeight);
            const diff = Math.abs(scaleX - scaleY);
            if (diff >= 0.01) {
                BrowserLogger.warn('word-boxes', 'Coordinate space mismatch', {
                    pdfPageDimensions: {
                        width: pdfPageWidth,
                        height: pdfPageHeight,
                    },
                    canvasDimensions: {
                        offsetWidth: renderedPageWidth,
                        offsetHeight: renderedPageHeight,
                    },
                    calculatedScaleFactors: {
                        scaleX: scaleX.toFixed(3),
                        scaleY: scaleY.toFixed(3),
                    },
                    diff: diff.toFixed(3),
                    firstWord: {
                        text: words[0]?.text,
                        originalY: words[0]?.y,
                        scaledY: words[0] ? words[0].y * scaleY : 0,
                    },
                });
            }
        }

        clearWordBoxes(pageContainer);

        const boxes = createWordBoxOverlays(
            [...words],
            pdfPageWidth,
            pdfPageHeight,
            renderedPageWidth,
            renderedPageHeight,
            currentMatchWords,
            rotation,
            pageViewport,
        );

        let boxContainer = pageContainer.querySelector<HTMLElement>('.pdf-word-boxes-layer');
        if (!boxContainer) {
            boxContainer = document.createElement('div');
            boxContainer.className = 'pdf-word-boxes-layer';
            boxContainer.style.cssText = `
                position: absolute;
                inset: 0;
                pointer-events: none;
            `;
            // A discrete zoom transforms the page contents to the previous
            // frame. The boxes move with the word they mark.
            (pageContainer.querySelector<HTMLElement>('.page_presentation') ?? pageContainer).appendChild(boxContainer);
        }

        boxes.forEach((box) => boxContainer.appendChild(box));
    }

    return {
        transformWordBox,
        createWordBoxOverlays,
        clearWordBoxes,
        renderPageWordBoxes,
    };
};
