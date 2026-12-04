import {describe, expect, it} from 'vitest';
import {formatTranslationLeaf, type TTranslationLeaf} from '@i18n-core';
import type {TTranslateFn} from '@i18n-app';
import EN_MESSAGES from '@i18n-app/messages/en';
import {estimateScanCleanupOutputPages} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {projectScanCleanupDetectionStateForRenderer} from '@contracts/scan-cleanup/projectScanCleanupDetectionStateForRenderer';
import {selectScanCleanupPageReviewEvidence} from '@contracts/scan-cleanup/scanCleanupPageReviewEvidence';
import type {IScanCleanupMatchedSizeReviewEntry} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import type {TScanCleanupDetectionJobState} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requireJobId} from '@contracts/shared';
import {requireEpochMs} from '@contracts/timestamps';
import {
    resolveScanCleanupPageFindingEvidence,
    resolveScanCleanupSizeReviewJump,
    scanCleanupLayoutFindingAnswers,
    scanCleanupPageAttentionHints,
    scanCleanupPageFindings,
    scanCleanupSizeReviewJumpText,
} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';

// The English catalogue itself, so these sentences are the ones users read.
const t = ((key: string, params?: Record<string, string | number>) => {
    const leaf = key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], EN_MESSAGES);
    return formatTranslationLeaf(leaf as TTranslationLeaf, params);
}) as TTranslateFn;

function sizeEntry(
    pageNumber: number,
    role: IScanCleanupMatchedSizeReviewEntry['role'],
    axes: IScanCleanupMatchedSizeReviewEntry['axes'] = 'width',
): IScanCleanupMatchedSizeReviewEntry {
    return {
        pageNumber: requirePageNumber(pageNumber),
        half: 'whole',
        axes,
        role,
        widthPoints: 890,
        heightPoints: 686,
    };
}

const auto = createScanCleanupPageOverride();
const cohortConflict = {
    expectedClassification: 'spread' as const,
    supportCount: 68,
    consideredCount: 72,
    reason: 'no-safe-cutter' as const,
};

describe('scan cleanup detection results', () => {
    it('produces an exact estimate with detected layouts, overrides, and exclusions', () => {
        const classifications = new Map([
            [1, 'two-page-spread' as const],
            [2, 'single-uncut-page' as const],
            [3, 'single-uncut-page' as const],
            [4, 'two-page-spread' as const],
        ]);

        expect(
            estimateScanCleanupOutputPages(
                4,
                {
                    layoutMode: 'auto',
                    pageOverrides: {
                        '2': {
                            rotationDegrees: 0,
                            layoutOverride: 'spread',
                            excluded: false,
                            manualSplit: null,
                        },
                        '4': {
                            rotationDegrees: 0,
                            layoutOverride: 'auto',
                            excluded: true,
                            manualSplit: null,
                        },
                    },
                },
                classifications,
            ),
        ).toEqual({
            exact: true,
            outputPages: 5,
        });
    });
});

describe('scan cleanup page findings', () => {
    it('raises abstention fallback and cohort conflict as one layout finding until a layout is chosen', () => {
        const facts = {
            classification: 'single-uncut-page' as const,
            layoutConfidence: 0.95,
            textAxis: undefined,
            decisionBasis: 'abstention-fallback' as const,
            cohortConflict,
            override: auto,
        };
        expect(scanCleanupPageFindings(facts)).toEqual(['cohort-conflict']);
        expect(scanCleanupPageFindings({...facts, cohortConflict: undefined})).toEqual(['layout-fallback']);
        expect(scanCleanupPageAttentionHints(t, facts).map((hint) => hint.text)).toEqual([
            'Kept as one page, while most sheets of this size are two-page spreads.',
        ]);
        for (const layoutOverride of ['single', 'spread', 'keep-left', 'keep-right'] as const) {
            expect(scanCleanupPageFindings({...facts, override: createScanCleanupPageOverride({layoutOverride})})).toEqual([]);
        }
    });

    it('counts a page with a layout question and a size effect once, and explains the cause instead of a confidence', () => {
        const facts = {
            classification: 'single-uncut-page' as const,
            layoutConfidence: 0.42,
            textAxis: {sideways: true, confidence: 0.97},
            override: auto,
            sizeReview: sizeEntry(72, 'sets-size'),
        };
        expect(scanCleanupPageFindings(facts)).toEqual(['low-confidence-layout', 'sideways-text']);
        const [layout] = scanCleanupPageAttentionHints(t, facts);
        expect(layout?.text).toBe("Detected as a single page. This page's crop sets the matched width.");
        expect(layout?.text).not.toContain('%');
    });

    it('explains every matched-size role in plain language', () => {
        const hint = (sizeReview: IScanCleanupMatchedSizeReviewEntry, override = auto) =>
            scanCleanupPageAttentionHints(t, {
                classification: 'single-uncut-page',
                layoutConfidence: 0.99,
                textAxis: undefined,
                override,
                sizeReview,
            })[0]?.text;
        expect(hint(sizeEntry(72, 'sets-size'))).toBe("Detected as a single page. This page's crop sets the matched width.");
        expect(hint(sizeEntry(50, 'oversized-peer'))).toBe('Detected as a single page. This page is wider than similar pages.');
        expect(hint(sizeEntry(9, 'fitted-to-canvas', 'both'))).toBe(
            'Detected as a single page. This page was scaled down to fit the matched page size.',
        );
        // A chosen layout leaves only the size, calmly, with no layout claim.
        const single = createScanCleanupPageOverride({layoutOverride: 'single'});
        expect(hint(sizeEntry(72, 'sets-size', 'height'), single)).toBe("This page's crop sets the matched height.");
    });

    it('treats an automatic spread leaf that only affects size as a size finding, and masks it while excluded', () => {
        const facts = {
            classification: 'two-page-spread' as const,
            layoutConfidence: 0.99,
            textAxis: undefined,
            override: auto,
            sizeReview: sizeEntry(30, 'oversized-peer'),
        };
        expect(scanCleanupPageFindings(facts)).toEqual(['matched-size']);
        expect(scanCleanupPageFindings({...facts, override: createScanCleanupPageOverride({excluded: true})})).toEqual([]);
        expect(scanCleanupPageFindings({...facts, classification: 'single-uncut-page'})).toEqual(['layout-size']);
        expect(scanCleanupPageFindings({...facts, sizeReview: undefined})).toEqual([]);
    });

    it('reads the layout from the size entry when an evicted page has no verdict in the renderer', () => {
        const facts = {classification: undefined, layoutConfidence: undefined, textAxis: undefined, override: auto};
        expect(scanCleanupPageFindings({...facts, sizeReview: {...sizeEntry(300, 'sets-size'), half: 'left'}})).toEqual(['matched-size']);
        const whole = {...facts, sizeReview: sizeEntry(301, 'fitted-to-canvas')};
        expect(scanCleanupPageFindings(whole)).toEqual(['layout-size']);
        expect(scanCleanupPageAttentionHints(t, whole)[0]?.text).toBe(
            'Detected as a single page. This page was scaled down to fit the matched width.',
        );
    });

    it('offers layout answers that match the automatic verdict and the conservative keep-half evidence', () => {
        expect(scanCleanupLayoutFindingAnswers({classification: 'single-uncut-page', suggestedKeepHalf: undefined})).toEqual([
            'spread',
            'single',
        ]);
        expect(
            scanCleanupLayoutFindingAnswers({classification: 'single-uncut-page', suggestedKeepHalf: {side: 'left', cutterRatio: 0.55}}),
        ).toEqual(['spread', 'keep-left', 'single']);
        expect(
            scanCleanupLayoutFindingAnswers({classification: 'page-with-offcut', suggestedKeepHalf: {side: 'right', cutterRatio: 0.45}}),
        ).toEqual(['spread', 'keep-right', 'single']);
        expect(scanCleanupLayoutFindingAnswers({classification: 'two-page-spread', suggestedKeepHalf: undefined})).toEqual([
            'spread',
            'single',
        ]);
    });

    it("keeps an evicted page's verdict and layout evidence from its review evidence", () => {
        const evidence = selectScanCleanupPageReviewEvidence({
            pageNumber: requirePageNumber(3),
            confidence: 0.91,
            classification: 'single-uncut-page',
            layoutDecisionBasis: 'abstention-fallback',
            suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
        });
        expect(evidence).not.toBeNull();
        const resolved = resolveScanCleanupPageFindingEvidence(3, new Map(), new Map(), new Map([[3, evidence!]]));
        expect(resolved).toMatchObject({
            classification: 'single-uncut-page',
            decisionBasis: 'abstention-fallback',
            suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
            layoutConfidence: 0.91,
        });
        expect(
            scanCleanupPageAttentionHints(t, {...resolved, classification: resolved.classification, override: auto}).map(
                (hint) => hint.finding,
            ),
        ).toEqual(['layout-fallback']);
    });

    it('projects review evidence with its verdict for pages beyond the renderer window', () => {
        const results = Array.from({length: 1025}, (_, index) => ({
            pageNumber: requirePageNumber(index + 1),
            classification: 'two-page-spread' as const,
            confidence: 0.95,
            cutterXPx: 500,
            tier1Verdict: 'two-page-spread' as const,
            reconciled: false,
            clusterAgreement: 1,
            documentPrior: null,
        }));
        const state: TScanCleanupDetectionJobState = {
            jobId: requireJobId('detect-evicted'),
            status: 'completed',
            progress: {stage: 'detecting', completedUnits: 1025, totalUnits: 1025, percent: 100},
            results,
            reviewEvidence: [
                {
                    pageNumber: requirePageNumber(2),
                    confidence: 0.98,
                    classification: 'single-uncut-page',
                    decisionBasis: 'abstention-fallback',
                    cohortConflict,
                },
            ],
            updatedAtMs: requireEpochMs(Date.now()),
        };
        const projected = projectScanCleanupDetectionStateForRenderer(state);
        expect(projected.results.some((result) => result.pageNumber === 2)).toBe(false);
        expect(projected.reviewEvidence?.[0]).toMatchObject({classification: 'single-uncut-page', cohortConflict});
    });

    it('jumps from the preview to the first page that sets the size and counts each page once', () => {
        const single = resolveScanCleanupSizeReviewJump(new Map([[72, sizeEntry(72, 'sets-size')]]));
        expect(single).toEqual({page: 72, entry: sizeEntry(72, 'sets-size'), count: 1, uniqueDriver: true});
        expect(scanCleanupSizeReviewJumpText(t, single!)).toEqual({
            message: 'Page 72 sets the matched width.',
            action: 'Review page 72',
        });
        const fitted = resolveScanCleanupSizeReviewJump(new Map([[9, sizeEntry(9, 'fitted-to-canvas')]]));
        expect(scanCleanupSizeReviewJumpText(t, fitted!).message).toBe('Page 9 was scaled down to fit the matched width.');

        const several = resolveScanCleanupSizeReviewJump(
            new Map([
                [30, sizeEntry(30, 'oversized-peer')],
                [48, sizeEntry(48, 'oversized-peer')],
                [50, sizeEntry(50, 'oversized-peer')],
                [72, sizeEntry(72, 'sets-size')],
            ]),
        );
        expect(several).toMatchObject({page: 72, count: 4, uniqueDriver: true});
        expect(scanCleanupSizeReviewJumpText(t, several!)).toEqual({
            message: 'Page 72 sets the matched width.',
            action: 'Review 4 pages',
        });

        const tie = resolveScanCleanupSizeReviewJump(
            new Map([
                [40, sizeEntry(40, 'sets-size', 'height')],
                [12, sizeEntry(12, 'sets-size')],
            ]),
        );
        expect(tie).toMatchObject({page: 12, count: 2, uniqueDriver: false});
        expect(scanCleanupSizeReviewJumpText(t, tie!).message).toBe('2 pages affect the matched page size.');
        expect(resolveScanCleanupSizeReviewJump(new Map())).toBeNull();
    });
});
