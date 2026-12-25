import { assertNever } from '@contracts/assertNever';
import type { TPdfViewerData } from '@contracts/pdfViewerData';
import type { IPageText } from '@pdf-core/pageText';
import { readPdfPageText, UnsupportedPdfPageTextError, type TPdfPageTextPurpose } from '@pdf-core/pdfPageText';

type TGeometry = Extract<TPdfViewerData, { kind: 'page' }>;

interface IRustPdfPageViewport {
    readonly width: number;
    readonly height: number;
    readonly transform: readonly [number, number, number, number, number, number];
}

function normalizeZero(value: number): number {
    return value === 0 ? 0 : value;
}

function computeLinearMatrix(quarterRotation: 0 | 90 | 180 | 270, totalScale: number): readonly [number, number, number, number] {
    switch (quarterRotation) {
        case 0:
            return [totalScale, 0, 0, -totalScale];
        case 90:
            return [0, totalScale, totalScale, 0];
        case 180:
            return [-totalScale, 0, 0, totalScale];
        case 270:
            return [0, -totalScale, -totalScale, 0];
        default:
            return assertNever(quarterRotation);
    }
}

function computeRustPdfPageViewport(
    view: readonly [number, number, number, number],
    rotation: 0 | 90 | 180 | 270,
    userUnit: number,
    scale: number,
): IRustPdfPageViewport {
    const [x0, y0, x1, y1] = view;
    const quarterRotation = rotation;
    const totalScale = scale * userUnit;
    const pageWidth = x1 - x0;
    const pageHeight = y1 - y0;
    const swapsAxes = quarterRotation === 90 || quarterRotation === 270;
    const width = normalizeZero((swapsAxes ? pageHeight : pageWidth) * totalScale);
    const height = normalizeZero((swapsAxes ? pageWidth : pageHeight) * totalScale);
    const [a, b, c, d] = computeLinearMatrix(quarterRotation, totalScale);
    const corner0X = a * x0 + c * y0;
    const corner0Y = b * x0 + d * y0;
    const corner1X = a * x1 + c * y1;
    const corner1Y = b * x1 + d * y1;
    const e = normalizeZero(-Math.min(corner0X, corner1X));
    const f = normalizeZero(-Math.min(corner0Y, corner1Y));
    return {
        width,
        height,
        transform: [normalizeZero(a), normalizeZero(b), normalizeZero(c), normalizeZero(d), e, f],
    };
}

/** One line of the engine's `text` output as the page that the PDF.js text projection reads. */
export function nativeTextPage(line: string) {
    const [geometry, text, structure]: [
        TGeometry,
        { content?: Extract<TPdfViewerData, { kind: 'text' }>['content']; error?: string },
        { tree?: unknown } | null,
    ] = JSON.parse(line);
    return {
        ...geometry,
        getViewport: ({ scale }: { scale: number }) =>
            computeRustPdfPageViewport(geometry.view, geometry.rotation, geometry.userUnit, scale),
        async getTextContent() {
            if (text.error) {
                throw new Error(text.error);
            }
            if (!text.content) {
                throw new UnsupportedPdfPageTextError(geometry.pageNumber);
            }
            return text.content;
        },
        async getStructTree() {
            return structure?.tree ?? null;
        },
    };
}

export async function readNativePageText(
    page: ReturnType<typeof nativeTextPage>,
    purpose: TPdfPageTextPurpose,
    { maxPageBytes, signal }: { maxPageBytes?: number | undefined; signal?: AbortSignal | undefined } = {},
): Promise<IPageText> {
    const { pageNumber } = page;
    const result = await readPdfPageText(page, { purpose, maxOutputBytes: maxPageBytes, ...(signal ? { signal } : {}) });
    if (result.status === 'available') {
        return { pageNumber, text: result.text, ...(result.incompleteText ? { incompleteText: true } : {}) };
    }
    if (result.reason === 'output-budget-exceeded') {
        return { pageNumber, text: '', overBudget: true };
    }
    if (result.reason === 'extraction-failed') {
        throw new Error(result.message);
    }
    return { pageNumber, text: '', textUnavailable: true };
}
