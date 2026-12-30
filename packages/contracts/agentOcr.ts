export const AGENT_OCR_PAGE_SEGMENTATION_MODES = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13] as const;

export type TOcrPageSegmentationMode = (typeof AGENT_OCR_PAGE_SEGMENTATION_MODES)[number];

export function isSupportedPageSegmentationMode(value: unknown): value is TOcrPageSegmentationMode {
    return typeof value === 'number' && AGENT_OCR_PAGE_SEGMENTATION_MODES.some((mode) => mode === value);
}

/** Why a page segmentation mode is refused, after the field name. */
export const UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM = `must be one of the output-capable Tesseract modes: ${AGENT_OCR_PAGE_SEGMENTATION_MODES.join(', ')}`;
