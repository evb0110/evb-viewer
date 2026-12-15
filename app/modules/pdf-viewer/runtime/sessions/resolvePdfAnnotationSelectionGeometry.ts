import { rotateAnnotationRect } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';
import { BrowserLogger } from '@app/utils/browserLogger';
import { PDF_SELECTABLE_TEXT_OPTIONS } from '@pdf-core/pdfPageText';
import { normalizePageRotation } from '@app/modules/pdf-viewer/engine/annotation-geometry/annotationGeometryPrimitives';
import { getTextLayerTextMapping } from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightDom';
import { buildTextLineBoxesFromTextContent } from '@app/modules/pdf-viewer/engine/annotation-highlight-geometry/buildTextLineBoxesFromTextContent';
import { mergeLineBoxesOnBaseline } from '@app/modules/pdf-viewer/engine/annotation-highlight-geometry/mergeLineBoxesOnBaseline';
import {
    buildHighlightQuadsFromSelection,
    type IHighlightSelectionPage,
    type IHighlightPageGeometry,
} from '@app/modules/pdf-viewer/engine/annotation-highlight-geometry/buildHighlightQuadsFromSelection';
import type { IPdfTextPreviewItem } from '@app/modules/pdf-viewer/engine/annotations/pdf-annotation-preview-text/pdfAnnotationPreviewTextTypes';
import type { TPdfDocumentView } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import { requirePageNumber } from '@contracts/pageNumbers';

export type TSelectionGeometryResolution =
    | {
          status: 'ready';
          pages: IHighlightPageGeometry[];
      }
    | {
          status: 'failed';
          reason: 'selection-not-in-text-layer';
      }
    | { status: 'stale' };

interface ISelectionPageCandidate extends IHighlightSelectionPage {
    readonly textLayer: HTMLElement;
}

export interface IResolvePdfAnnotationSelectionGeometryOptions {
    readonly documentSession: TPdfDocumentView;
    readonly viewerContainer: HTMLElement | null;
    readonly range: Range;
    readonly getViewRotation?: () => number;
}

function selectionPageCandidates(range: Range, viewerContainer: HTMLElement | null): ISelectionPageCandidate[] {
    if (!viewerContainer) {
        return [];
    }
    return Array.from(viewerContainer.querySelectorAll<HTMLElement>('.page_container[data-page]')).flatMap(
        (pageContainer): ISelectionPageCandidate[] => {
            const textLayer = pageContainer.querySelector<HTMLElement>('.text-layer, .textLayer');
            const pageNumber = Number(pageContainer.dataset.page);
            if (!textLayer || !Number.isSafeInteger(pageNumber) || pageNumber < 1) {
                return [];
            }
            try {
                if (!range.intersectsNode(textLayer)) {
                    return [];
                }
            } catch {
                return [];
            }
            return [
                {
                    pageNumber,
                    pageContainer,
                    textLayer,
                    lineBoxes: [],
                },
            ];
        },
    );
}

export async function resolvePdfAnnotationSelectionGeometry(
    options: IResolvePdfAnnotationSelectionGeometryOptions,
): Promise<TSelectionGeometryResolution> {
    const { documentSession, range } = options;
    const fence = documentSession.captureFence();
    const viewRotation = options.getViewRotation?.() ?? 0;
    const isCurrent = () => documentSession.isCurrent(fence) && (options.getViewRotation?.() ?? 0) === viewRotation;
    const candidates = selectionPageCandidates(range, options.viewerContainer);
    if (candidates.length === 0) {
        return {
            status: 'failed',
            reason: 'selection-not-in-text-layer',
        };
    }

    const pages: IHighlightSelectionPage[] = [];
    const previewTextByPage = new Map<number, NonNullable<IHighlightPageGeometry['previewText']>>();
    for (const candidate of candidates) {
        const textMapping = getTextLayerTextMapping(candidate.textLayer);
        if (!textMapping) {
            continue;
        }

        let lease: Awaited<ReturnType<TPdfDocumentView['leasePage']>> | null = null;
        try {
            lease = await documentSession.leasePage(requirePageNumber(candidate.pageNumber));
            if (!isCurrent()) {
                return { status: 'stale' };
            }
            const rawTextContent = await lease.page.getTextContent(PDF_SELECTABLE_TEXT_OPTIONS);
            if (!isCurrent()) {
                return { status: 'stale' };
            }
            const textContent = textMapping.textContent ?? rawTextContent;
            const lineBoxes = mergeLineBoxesOnBaseline(
                buildTextLineBoxesFromTextContent({
                    textContent,
                    textMapping,
                    pageView: [...lease.page.view],
                    pageRotation: normalizePageRotation(lease.page.rotate + viewRotation),
                }),
            );
            if (lineBoxes.length === 0) {
                continue;
            }
            const pageViewport = lease.page.getViewport({ scale: 1 });
            previewTextByPage.set(candidate.pageNumber, {
                textItems: rawTextContent.items as IPdfTextPreviewItem[],
                viewport: {
                    transform: [...pageViewport.transform],
                    width: pageViewport.width,
                    height: pageViewport.height,
                    scale: pageViewport.scale,
                },
            });
            pages.push({
                pageNumber: candidate.pageNumber,
                pageContainer: candidate.pageContainer,
                lineBoxes,
            });
        } catch (error) {
            if (!isCurrent()) {
                return { status: 'stale' };
            }
            BrowserLogger.debug('annotations', 'Failed to resolve selected text geometry', { pageNumber: candidate.pageNumber, error });
            continue;
        } finally {
            lease?.release();
        }
    }

    if (!isCurrent()) {
        return { status: 'stale' };
    }
    const geometry = buildHighlightQuadsFromSelection(range, pages).map((page) => {
        const previewText = previewTextByPage.get(page.pageNumber);
        return {
            ...page,
            quadPoints: page.quadPoints.map((rect) => rotateAnnotationRect(rect, -viewRotation)),
            ...(previewText ? { previewText } : {}),
        };
    });
    return geometry.length > 0
        ? {
              status: 'ready',
              pages: geometry,
          }
        : {
              status: 'failed',
              reason: 'selection-not-in-text-layer',
          };
}
