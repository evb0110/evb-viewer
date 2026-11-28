import type {IScanCleanupDetectionResult} from '@contracts/scan-cleanup/ipc';

/** A layout verdict below this confidence leaves the page's layout an open question. */
export const SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE = 0.6;

/**
 * The detection evidence behind a page's open questions: an unsure layout
 * verdict or text that runs sideways. Whether the page still needs review also
 * depends on the user's edits, which the renderer applies.
 */
export type IScanCleanupPageReviewEvidence = Pick<IScanCleanupDetectionResult, 'pageNumber' | 'confidence' | 'textAxis'>;

/** The result's review evidence, or null when detection left nothing to ask about the page. */
export function selectScanCleanupPageReviewEvidence(
    result: Pick<IScanCleanupDetectionResult, 'pageNumber' | 'confidence' | 'textAxis'>,
): IScanCleanupPageReviewEvidence | null {
    if (result.confidence >= SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE && result.textAxis?.sideways !== true) {
        return null;
    }
    return {
        pageNumber: result.pageNumber,
        confidence: result.confidence,
        ...(result.textAxis === undefined ? {} : {textAxis: result.textAxis}),
    };
}
