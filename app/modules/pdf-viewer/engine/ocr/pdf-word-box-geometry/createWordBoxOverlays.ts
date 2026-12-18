import type { IOcrWord } from '@contracts/shared';
import type { TOcrIndexRotation } from '@contracts/ocrIndex';
import type { IPdfViewport } from '@app/types/pdfDocument';
import { buildOcrWordKey } from '@contracts/ocrText';
import { transformWordBox } from '@app/modules/pdf-viewer/engine/ocr/pdf-word-box-geometry/transformWordBox';
import { transformOcrWordToViewport } from '@app/modules/pdf-viewer/engine/ocr/pdf-word-box-geometry/transformOcrWordToViewport';

export function createWordBoxOverlays(
    words: IOcrWord[],
    pdfPageWidth: number | undefined,
    pdfPageHeight: number | undefined,
    renderedPageWidth: number,
    renderedPageHeight: number,
    currentMatchWords?: Set<string>,
    rotation: TOcrIndexRotation = 0,
    viewport?: IPdfViewport,
): HTMLElement[] {
    if (words.length === 0) {
        return [];
    }

    const boxes: HTMLElement[] = [];
    const rawDims = viewport?.rawDims as
        | {
              pageWidth?: unknown;
              pageHeight?: unknown;
          }
        | undefined;
    const viewportPageWidth = typeof rawDims?.pageWidth === 'number' && rawDims.pageWidth > 0 ? rawDims.pageWidth : (pdfPageWidth ?? 0);
    const viewportPageHeight =
        typeof rawDims?.pageHeight === 'number' && rawDims.pageHeight > 0 ? rawDims.pageHeight : (pdfPageHeight ?? 0);

    // Fractions of the page box follow any later layout of the page,
    // including a discrete zoom that still shows the previous frame.
    const pageBoxWidth = viewport?.width ?? renderedPageWidth;
    const pageBoxHeight = viewport?.height ?? renderedPageHeight;

    for (const word of words) {
        const box = viewport
            ? transformOcrWordToViewport(
                  word,
                  {
                      render: {
                          imagePx: {
                              w: pdfPageWidth ?? 0,
                              h: pdfPageHeight ?? 0,
                          },
                      },
                  },
                  viewportPageWidth,
                  viewportPageHeight,
                  viewport,
              )
            : transformWordBox(word, pdfPageWidth, pdfPageHeight, renderedPageWidth, renderedPageHeight, rotation);

        if (!box || box.width === 0 || box.height === 0) {
            continue;
        }

        const boxDiv = document.createElement('div');
        boxDiv.className = 'pdf-word-box';
        boxDiv.setAttribute('data-word', word.text);
        boxDiv.style.cssText = `
            position: absolute;
            left: ${(box.x / pageBoxWidth) * 100}%;
            top: ${(box.y / pageBoxHeight) * 100}%;
            width: ${(box.width / pageBoxWidth) * 100}%;
            height: ${(box.height / pageBoxHeight) * 100}%;
            background: var(--app-pdf-search-highlight-bg);
            pointer-events: none;
            box-sizing: border-box;
        `;

        if (currentMatchWords?.has(buildOcrWordKey(word))) {
            boxDiv.classList.add('pdf-word-box--current');
            boxDiv.style.backgroundColor = 'var(--app-pdf-search-highlight-current-bg)';
        }

        boxes.push(boxDiv);
    }

    return boxes;
}
