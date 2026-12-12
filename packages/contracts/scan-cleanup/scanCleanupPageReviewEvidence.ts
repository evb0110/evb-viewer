import type { TScanCleanupLayoutDecisionBasis } from '@contracts/scan-cleanup/domain';
import type { IScanCleanupDetectionResult } from '@contracts/scan-cleanup/ipc';

/** A layout verdict below this confidence leaves the page's layout an open question. */
export const SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE = 0.6;

/**
 * The detection evidence behind a page's open questions, compact enough to
 * keep for every page of a long document after its full result has left the
 * renderer's bounded window. Whether the page still needs review also depends
 * on the user's edits, which the renderer applies through
 * {@link resolveScanCleanupPageReviewReasons}.
 *
 * Every field but the page and its confidence is optional: evidence recorded
 * before a field existed simply does not carry that question.
 */
export type IScanCleanupPageReviewEvidence = Pick<IScanCleanupDetectionResult, 'pageNumber' | 'confidence' | 'textAxis'> &
    Partial<Pick<IScanCleanupDetectionResult, 'classification' | 'cohortConflict' | 'suggestedKeepHalf'>> & {
        decisionBasis?: TScanCleanupLayoutDecisionBasis;
    };

/**
 * Why a page needs review:
 * - `low-confidence-layout`: the layout verdict stayed below
 *   {@link SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE};
 * - `layout-fallback`: detection kept the whole sheet because it could verify
 *   neither a spread nor a single page;
 * - `cohort-conflict`: a strong cohort of same-size sheets expects a spread
 *   no cut could be verified for;
 * - `sideways-text`: the text runs sideways on an unturned page.
 *
 * A chosen layout answers the first three, a rotation the last.
 */
export type TScanCleanupPageReviewReason = 'low-confidence-layout' | 'layout-fallback' | 'cohort-conflict' | 'sideways-text';

export interface IScanCleanupPageReviewAnswers {
    /** The page follows an explicit layout rather than detection. */
    layoutChosen: boolean;
    /** The page is turned. */
    rotated: boolean;
}

/** The questions the evidence leaves open once the page's own edits answer theirs. */
export function resolveScanCleanupPageReviewReasons(
    evidence: Pick<IScanCleanupPageReviewEvidence, 'confidence' | 'textAxis' | 'decisionBasis' | 'cohortConflict'>,
    answers: IScanCleanupPageReviewAnswers = { layoutChosen: false, rotated: false },
): TScanCleanupPageReviewReason[] {
    const reasons: TScanCleanupPageReviewReason[] = [];
    if (!answers.layoutChosen) {
        if (evidence.confidence < SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE) {
            reasons.push('low-confidence-layout');
        }
        if (evidence.decisionBasis === 'abstention-fallback') {
            reasons.push('layout-fallback');
        }
        if (evidence.cohortConflict !== undefined) {
            reasons.push('cohort-conflict');
        }
    }
    if (!answers.rotated && evidence.textAxis?.sideways === true) {
        reasons.push('sideways-text');
    }
    return reasons;
}

/** The result's review evidence, or null when detection left nothing to ask about the page. */
export function selectScanCleanupPageReviewEvidence(
    result: Pick<IScanCleanupDetectionResult, 'pageNumber' | 'confidence' | 'textAxis'> &
        Partial<Pick<IScanCleanupDetectionResult, 'classification' | 'layoutDecisionBasis' | 'cohortConflict' | 'suggestedKeepHalf'>> & {
            decisionBasis?: TScanCleanupLayoutDecisionBasis;
        },
): IScanCleanupPageReviewEvidence | null {
    const decisionBasis = result.decisionBasis ?? result.layoutDecisionBasis;
    const evidence: IScanCleanupPageReviewEvidence = {
        pageNumber: result.pageNumber,
        confidence: result.confidence,
        ...(result.textAxis === undefined ? {} : { textAxis: result.textAxis }),
        ...(result.classification === undefined ? {} : { classification: result.classification }),
        ...(decisionBasis === undefined ? {} : { decisionBasis }),
        ...(result.cohortConflict === undefined ? {} : { cohortConflict: result.cohortConflict }),
        ...(result.suggestedKeepHalf === undefined ? {} : { suggestedKeepHalf: result.suggestedKeepHalf }),
    };
    return resolveScanCleanupPageReviewReasons(evidence).length === 0 ? null : evidence;
}
