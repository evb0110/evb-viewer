import type { TTranslateFn, TTranslationKey } from '@i18n-app';
import type {
    IScanCleanupCohortConflict,
    IScanCleanupContentAcceptedTrim,
    IScanCleanupKeepHalfSuggestion,
    IScanCleanupContentBlockEvidence,
    IScanCleanupPageOutputDiagnostics,
    IScanCleanupPageOverride,
    IScanCleanupPreviewMetadata,
    IScanCleanupPreviewPageMetadata,
    IScanCleanupTextAxis,
    TScanCleanupLayoutDecisionBasis,
    TScanCleanupOutputMode,
    TScanCleanupOutputModeRecommendationReason,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    type IScanCleanupPageReviewEvidence,
    resolveScanCleanupPageReviewReasons,
} from '@contracts/scan-cleanup/scanCleanupPageReviewEvidence';
import type { IScanCleanupMatchedSizeReviewEntry } from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';

type TLayoutClassification = IScanCleanupPreviewMetadata['layoutClassification'];

/** The layout evidence behind a page's open layout question, when detection left one. */
export interface IScanCleanupPageLayoutReview {
    decisionBasis?: TScanCleanupLayoutDecisionBasis | undefined;
    cohortConflict?: IScanCleanupCohortConflict | undefined;
    suggestedKeepHalf?: IScanCleanupKeepHalfSuggestion | undefined;
}

/** What detection and the user's edits say about one source page. */
export interface IScanCleanupPageFacts extends IScanCleanupPageLayoutReview {
    classification: TLayoutClassification | undefined;
    diagnostics: IScanCleanupPreviewPageMetadata | undefined;
    layoutConfidence: number | undefined;
    override: IScanCleanupPageOverride;
    recommendedOutputMode: TScanCleanupOutputMode | undefined;
    recommendedOutputModeConfidence: number | undefined;
    recommendedOutputModeReason: TScanCleanupOutputModeRecommendationReason | undefined;
    textAxis: IScanCleanupTextAxis | undefined;
    /**
     * The page's settled, unacknowledged effect on the matched page size, when
     * the planner that chose that size named it.
     */
    sizeReview?: IScanCleanupMatchedSizeReviewEntry | undefined;
}

export interface IScanCleanupPageDiagnosticGroup {
    notes: string[];
    rows: Array<{
        label: string;
        value: string;
    }>;
    title: string;
}

const OUTPUT_MODE_LABEL_KEYS = {
    bw: 'scanCleanup.output.bw',
    color: 'scanCleanup.output.color',
    grayscale: 'scanCleanup.output.grayscale',
    mixed: 'scanCleanup.output.mixed',
} as const satisfies Record<TScanCleanupOutputMode, TTranslationKey>;

const OUTPUT_MODE_SHORT_LABEL_KEYS = {
    bw: 'scanCleanup.output.bwShort',
    color: 'scanCleanup.output.colorShort',
    grayscale: 'scanCleanup.output.grayscaleShort',
    mixed: 'scanCleanup.output.mixedShort',
} as const satisfies Record<TScanCleanupOutputMode, TTranslationKey>;

export function scanCleanupOutputModeLabel(t: TTranslateFn, mode: TScanCleanupOutputMode) {
    return t(OUTPUT_MODE_LABEL_KEYS[mode]);
}

export function scanCleanupOutputModeShortLabel(t: TTranslateFn, mode: TScanCleanupOutputMode | undefined) {
    return mode === undefined ? '' : t(OUTPUT_MODE_SHORT_LABEL_KEYS[mode]);
}

function classificationLabel(t: TTranslateFn, classification: TLayoutClassification | undefined) {
    if (classification === 'two-page-spread') {
        return t('scanCleanup.pages.classification.spread');
    }
    if (classification === 'page-with-offcut') {
        return t('scanCleanup.pages.classification.offcut');
    }
    if (classification === 'single-uncut-page') {
        return t('scanCleanup.pages.classification.single');
    }
    return '—';
}

/**
 * The layout a page will actually be cut with: an explicit override wins over
 * what detection reported, and a page detection has not reached yet has
 * nothing truthful to say.
 */
export function scanCleanupLayoutLabel(
    t: TTranslateFn,
    override: IScanCleanupPageOverride,
    classification: TLayoutClassification | undefined,
) {
    const layoutOverride = override.layoutOverride;
    if (layoutOverride === 'single') {
        return t('scanCleanup.pages.override.single');
    }
    if (layoutOverride === 'spread') {
        return t('scanCleanup.pages.override.spread');
    }
    if (layoutOverride === 'keep-left') {
        return t('scanCleanup.pages.override.keepLeft');
    }
    if (layoutOverride === 'keep-right') {
        return t('scanCleanup.pages.override.keepRight');
    }
    return classification === undefined ? null : classificationLabel(t, classification);
}

function formatConfidence(t: TTranslateFn, value: number | null | undefined) {
    return value === null || value === undefined ? t('scanCleanup.pages.diagnostics.unavailable') : `${Math.round(value * 100)}%`;
}

/**
 * An open question about one page that the person cleaning it should answer.
 * A page has at most one layout finding: the strongest reason its automatic
 * layout is unsettled, or `layout-size` when an automatic single page has no
 * other question but materially changes the matched page size. A size effect
 * on a page whose layout is settled or chosen is `matched-size`. Sideways text
 * is independent of both.
 */
export type TScanCleanupLayoutFinding = 'cohort-conflict' | 'layout-fallback' | 'low-confidence-layout' | 'layout-size';
export type TScanCleanupPageFinding = TScanCleanupLayoutFinding | 'matched-size' | 'sideways-text';

type TScanCleanupPageFindingFacts = Pick<IScanCleanupPageFacts, 'layoutConfidence' | 'override' | 'textAxis'> &
    Partial<Pick<IScanCleanupPageFacts, 'classification' | 'decisionBasis' | 'cohortConflict' | 'sizeReview'>>;

/**
 * The automatic layout a finding is about. A page whose result left the
 * bounded window may have no verdict here, but a size entry still proves it:
 * a leaf comes from a spread, a whole-sheet output from a single page.
 */
export function scanCleanupFindingClassification(
    facts: Partial<Pick<IScanCleanupPageFacts, 'classification' | 'sizeReview'>>,
): TLayoutClassification | undefined {
    if (facts.classification !== undefined || facts.sizeReview === undefined) {
        return facts.classification;
    }
    return facts.sizeReview.half === 'whole' ? 'single-uncut-page' : 'two-page-spread';
}

function isAutomaticSpread(facts: Partial<Pick<TScanCleanupPageFindingFacts, 'classification' | 'sizeReview'>>) {
    return scanCleanupFindingClassification(facts) === 'two-page-spread';
}

function isLayoutSizeCandidate(entry: IScanCleanupMatchedSizeReviewEntry) {
    if (entry.axes === 'height') {
        return false;
    }
    if (entry.role !== 'fitted-to-canvas') {
        return true;
    }
    const severeEnough = entry.scalePercent === undefined || entry.scalePercent <= 75;
    if (entry.axes === 'width') {
        return severeEnough;
    }
    return severeEnough && entry.widthPoints >= entry.heightPoints * 0.9;
}

function formatScalePercent(scalePercent: number, locale: string) {
    return new Intl.NumberFormat(locale, { maximumFractionDigits: 1 }).format(Math.min(99.9, Math.max(0.1, scalePercent)));
}

/**
 * The one test of whether a page needs review, and why. Detection's open
 * layout questions (an unsure verdict, a whole-sheet fallback, a sheet that
 * disagrees with its same-size cohort) hold while the page still follows
 * detection; sideways text holds while it is unturned; a settled effect on
 * the matched page size holds while the page is in the output and the user
 * has not kept that size. A layout question and a size effect on the same
 * page are one finding, so a page is counted once. It translates nothing, so
 * the rail can run it over every page detection has reported on, and the
 * rail's filter, its warning marks and the Page tab's findings can never
 * disagree.
 */
export function scanCleanupPageFindings(facts: TScanCleanupPageFindingFacts): TScanCleanupPageFinding[] {
    const reasons = resolveScanCleanupPageReviewReasons(
        {
            confidence: facts.layoutConfidence ?? 1,
            ...(facts.textAxis === undefined ? {} : { textAxis: facts.textAxis }),
            ...(facts.decisionBasis === undefined ? {} : { decisionBasis: facts.decisionBasis }),
            ...(facts.cohortConflict === undefined ? {} : { cohortConflict: facts.cohortConflict }),
        },
        {
            layoutChosen: facts.override.layoutOverride !== 'auto',
            rotated: facts.override.rotationDegrees !== 0,
        },
    );
    const sizeReview = facts.override.excluded ? undefined : facts.sizeReview;
    const findings: TScanCleanupPageFinding[] = [];
    const layoutReason = (['cohort-conflict', 'layout-fallback', 'low-confidence-layout'] as const).find((reason) =>
        reasons.includes(reason),
    );
    if (layoutReason !== undefined) {
        findings.push(layoutReason);
    } else if (sizeReview !== undefined) {
        findings.push(
            facts.override.layoutOverride === 'auto' && !isAutomaticSpread(facts) && isLayoutSizeCandidate(sizeReview)
                ? 'layout-size'
                : 'matched-size',
        );
    }
    if (reasons.includes('sideways-text')) {
        findings.push('sideways-text');
    }
    return findings;
}

/**
 * The detection facts a page's findings read: its current result, or, while
 * the page has none, the review evidence detection left for it, so a page that
 * left the bounded result window or is being measured again keeps its
 * questions and the verdict they are about.
 */
export function resolveScanCleanupPageFindingEvidence(
    page: number,
    confidences: ReadonlyMap<number, number>,
    textAxes: ReadonlyMap<number, IScanCleanupTextAxis> | undefined,
    reviewEvidence: ReadonlyMap<number, IScanCleanupPageReviewEvidence> | undefined,
    layoutReviews?: ReadonlyMap<number, IScanCleanupPageLayoutReview>,
): Pick<IScanCleanupPageFacts, 'layoutConfidence' | 'textAxis' | 'decisionBasis' | 'cohortConflict' | 'suggestedKeepHalf'> & {
    classification?: TLayoutClassification | undefined;
} {
    const evidence = confidences.has(page) || textAxes?.has(page) === true ? undefined : reviewEvidence?.get(page);
    if (evidence) {
        return {
            layoutConfidence: evidence.confidence,
            textAxis: evidence.textAxis,
            classification: evidence.classification,
            decisionBasis: evidence.decisionBasis,
            cohortConflict: evidence.cohortConflict,
            suggestedKeepHalf: evidence.suggestedKeepHalf,
        };
    }
    const layoutReview = layoutReviews?.get(page);
    return {
        layoutConfidence: confidences.get(page),
        textAxis: textAxes?.get(page),
        decisionBasis: layoutReview?.decisionBasis,
        cohortConflict: layoutReview?.cohortConflict,
        suggestedKeepHalf: layoutReview?.suggestedKeepHalf,
    };
}

export function isScanCleanupPageFlagged(facts: TScanCleanupPageFindingFacts) {
    return scanCleanupPageFindings(facts).length > 0;
}

const SIZE_SENTENCE_KEYS = {
    'sets-size': {
        width: 'scanCleanup.pages.size.setsWidth',
        height: 'scanCleanup.pages.size.setsHeight',
        both: 'scanCleanup.pages.size.setsBoth',
    },
    'oversized-peer': {
        width: 'scanCleanup.pages.size.widerThanPeers',
        height: 'scanCleanup.pages.size.tallerThanPeers',
        both: 'scanCleanup.pages.size.largerThanPeers',
    },
    'fitted-to-canvas': {
        width: 'scanCleanup.pages.size.fittedWidth',
        height: 'scanCleanup.pages.size.fittedHeight',
        both: 'scanCleanup.pages.size.fittedBoth',
    },
} as const satisfies Record<
    IScanCleanupMatchedSizeReviewEntry['role'],
    Record<IScanCleanupMatchedSizeReviewEntry['axes'], TTranslationKey>
>;

const FITTED_PERCENT_SENTENCE_KEYS = {
    width: 'scanCleanup.pages.size.fittedWidthPercent',
    height: 'scanCleanup.pages.size.fittedHeightPercent',
    both: 'scanCleanup.pages.size.fittedBothPercent',
} as const satisfies Record<IScanCleanupMatchedSizeReviewEntry['axes'], TTranslationKey>;

/** The other output of a spread, retained when selecting the principal finding. */
interface ISpreadFit {
    readonly otherHalfScale?: number;
}

export function scanCleanupFittedPageText(
    t: TTranslateFn,
    page: number,
    half: 'whole' | 'full' | 'left' | 'right',
    scale: number,
    locale: string,
    other?: number,
) {
    const line = (label: string | number, value: number) =>
        t('scanCleanup.preview.sizeReview.fittedBothPercent', { page: label, percent: formatScalePercent(value, locale) });
    if (half === 'full' || half === 'whole' || other === scale) {
        return line(page, scale);
    }
    const left = half === 'left' ? scale : other;
    const right = half === 'right' ? scale : other;
    return [
        left === undefined ? '' : line(`${page} (${t('scanCleanup.pageSize.halfLeft')})`, left),
        right === undefined ? '' : line(`${page} (${t('scanCleanup.pageSize.halfRight')})`, right),
    ]
        .filter(Boolean)
        .join(' ');
}

export function scanCleanupPageSizeSentence(
    t: TTranslateFn,
    entry: Pick<IScanCleanupMatchedSizeReviewEntry, 'role' | 'axes'> &
        Partial<Pick<IScanCleanupMatchedSizeReviewEntry, 'scalePercent' | 'paperFit' | 'pageNumber' | 'half'>> &
        ISpreadFit,
    locale = 'en',
) {
    if (
        entry.role === 'fitted-to-canvas' &&
        entry.scalePercent !== undefined &&
        Number.isFinite(entry.scalePercent) &&
        entry.scalePercent > 0
    ) {
        const percent = formatScalePercent(entry.scalePercent, locale);
        if (entry.pageNumber !== undefined && (entry.paperFit || entry.half === 'left' || entry.half === 'right')) {
            return scanCleanupFittedPageText(t, entry.pageNumber, entry.half ?? 'whole', entry.scalePercent, locale, entry.otherHalfScale);
        }
        return t(FITTED_PERCENT_SENTENCE_KEYS[entry.axes], { percent });
    }
    return t(SIZE_SENTENCE_KEYS[entry.role][entry.axes]);
}

function detectedLayoutSentence(t: TTranslateFn, classification: TLayoutClassification | undefined) {
    if (classification === 'two-page-spread') {
        return t('scanCleanup.pages.detectedSpread');
    }
    if (classification === 'page-with-offcut') {
        return t('scanCleanup.pages.detectedOffcut');
    }
    return t('scanCleanup.pages.detectedSingle');
}

function layoutFindingLead(
    t: TTranslateFn,
    finding: TScanCleanupLayoutFinding,
    facts: Pick<IScanCleanupPageFacts, 'classification' | 'layoutConfidence' | 'cohortConflict' | 'sizeReview'>,
    withSize: boolean,
) {
    if (finding === 'cohort-conflict') {
        return facts.cohortConflict?.expectedClassification === 'single'
            ? t('scanCleanup.pages.cohortConflictSingleHint')
            : t('scanCleanup.pages.cohortConflictSpreadHint');
    }
    if (finding === 'layout-fallback') {
        return t('scanCleanup.pages.layoutFallbackHint');
    }
    // A size effect is explained by the layout it was measured with, never by
    // a confidence percentage.
    if (finding === 'layout-size' || withSize) {
        return detectedLayoutSentence(t, scanCleanupFindingClassification(facts));
    }
    const classification = [classificationLabel(t, facts.classification), formatConfidence(t, facts.layoutConfidence)].join(' · ');
    return t('scanCleanup.pages.lowConfidenceHint', { classification });
}

/** The page's findings, each with the sentence that tells it. */
export function scanCleanupPageAttentionHints(
    t: TTranslateFn,
    facts: Pick<IScanCleanupPageFacts, 'classification' | 'layoutConfidence' | 'override' | 'textAxis'> &
        Partial<Pick<IScanCleanupPageFacts, 'decisionBasis' | 'cohortConflict' | 'sizeReview'>>,
    locale = 'en',
) {
    const sizeReview = facts.override.excluded ? undefined : facts.sizeReview;
    return scanCleanupPageFindings(facts).map((finding) => {
        if (finding === 'sideways-text') {
            return { finding, text: t('scanCleanup.pages.textAxisHint') };
        }
        if (finding === 'matched-size') {
            return { finding, text: sizeReview === undefined ? '' : scanCleanupPageSizeSentence(t, sizeReview, locale) };
        }
        const lead = layoutFindingLead(t, finding, facts, sizeReview !== undefined);
        return {
            finding,
            text: sizeReview === undefined ? lead : `${lead} ${scanCleanupPageSizeSentence(t, sizeReview, locale)}`,
        };
    });
}

/**
 * The answers a layout finding offers, as the page override each writes. An
 * automatic single page can become a spread, keep the half a verified cut
 * found content on, or stay single on purpose; an automatic spread can stay a
 * spread or become one page.
 */
export function scanCleanupLayoutFindingAnswers(
    facts: Pick<IScanCleanupPageFacts, 'classification' | 'suggestedKeepHalf'> & Partial<Pick<IScanCleanupPageFacts, 'sizeReview'>>,
): Array<'spread' | 'single' | 'keep-left' | 'keep-right'> {
    if (isAutomaticSpread(facts)) {
        return ['spread', 'single'];
    }
    return [
        'spread',
        ...(facts.suggestedKeepHalf?.side === 'left' ? (['keep-left'] as const) : []),
        ...(facts.suggestedKeepHalf?.side === 'right' ? (['keep-right'] as const) : []),
        'single',
    ];
}

/** The source page the matched size most depends on, and how many pages affect it. */
export interface IScanCleanupSizeReviewJump {
    page: number;
    entry: IScanCleanupMatchedSizeReviewEntry;
    count: number;
    /** `page` is the one output that sets the matched size. */
    uniqueDriver: boolean;
}

const SIZE_ROLE_RANK = {
    'sets-size': 0,
    'oversized-peer': 1,
    'fitted-to-canvas': 2,
} as const satisfies Record<IScanCleanupMatchedSizeReviewEntry['role'], number>;

/** The entry that says most about a page: what sets the size before what only exceeds or was fitted to it. */
export function selectScanCleanupPrincipalSizeEntry<
    TEntry extends Pick<IScanCleanupMatchedSizeReviewEntry, 'role'> &
        Partial<Pick<IScanCleanupMatchedSizeReviewEntry, 'widthPoints' | 'heightPoints' | 'scalePercent' | 'half'>>,
>(
    entries: readonly TEntry[],
    target?: { readonly targetWidthPoints?: number; readonly targetHeightPoints?: number },
): (TEntry & ISpreadFit) | undefined {
    const severity = (entry: TEntry) => {
        if (
            target?.targetWidthPoints !== undefined &&
            target.targetWidthPoints > 0 &&
            target?.targetHeightPoints !== undefined &&
            target.targetHeightPoints > 0 &&
            entry.widthPoints !== undefined &&
            entry.heightPoints !== undefined
        ) {
            return Math.max(entry.widthPoints / target.targetWidthPoints, entry.heightPoints / target.targetHeightPoints);
        }
        return (entry.widthPoints ?? 0) * (entry.heightPoints ?? 0);
    };
    const principal = entries.reduce<TEntry | undefined>((best, entry) => {
        if (best === undefined) {
            return entry;
        }
        const rankDelta = SIZE_ROLE_RANK[entry.role] - SIZE_ROLE_RANK[best.role];
        if (rankDelta < 0) {
            return entry;
        }
        if (rankDelta > 0) {
            return best;
        }
        return severity(entry) > severity(best) ? entry : best;
    }, undefined);
    if (principal?.scalePercent !== undefined) {
        const other = entries.find((entry) => entry.half !== principal.half)?.scalePercent;
        if (other !== undefined) {
            return { ...principal, otherHalfScale: other };
        }
    }
    return principal;
}

/**
 * Where the preview's size explanation sends the user: the first page that
 * sets the matched size, else the first affected page, in source order.
 */
export function resolveScanCleanupSizeReviewJump(
    sizeReviewByPage: ReadonlyMap<number, IScanCleanupMatchedSizeReviewEntry>,
): IScanCleanupSizeReviewJump | null {
    const pages = [...sizeReviewByPage.keys()].sort((left, right) => left - right);
    const drivers = pages.filter((page) => sizeReviewByPage.get(page)?.role === 'sets-size');
    const page = drivers[0] ?? pages[0];
    const entry = page === undefined ? undefined : sizeReviewByPage.get(page);
    if (page === undefined || entry === undefined) {
        return null;
    }
    return {
        page,
        entry,
        count: pages.length,
        uniqueDriver: drivers.length === 1,
    };
}

const JUMP_SENTENCE_KEYS = {
    'sets-size': {
        width: 'scanCleanup.preview.sizeReview.setsWidth',
        height: 'scanCleanup.preview.sizeReview.setsHeight',
        both: 'scanCleanup.preview.sizeReview.setsBoth',
    },
    'fitted-to-canvas': {
        width: 'scanCleanup.preview.sizeReview.fittedWidth',
        height: 'scanCleanup.preview.sizeReview.fittedHeight',
        both: 'scanCleanup.preview.sizeReview.fittedBoth',
    },
} as const satisfies Partial<
    Record<IScanCleanupMatchedSizeReviewEntry['role'], Record<IScanCleanupMatchedSizeReviewEntry['axes'], TTranslationKey>>
>;

const JUMP_FITTED_PERCENT_SENTENCE_KEYS = {
    width: 'scanCleanup.preview.sizeReview.fittedWidthPercent',
    height: 'scanCleanup.preview.sizeReview.fittedHeightPercent',
    both: 'scanCleanup.preview.sizeReview.fittedBothPercent',
} as const satisfies Record<IScanCleanupMatchedSizeReviewEntry['axes'], TTranslationKey>;

/** The preview's one-line explanation of the matched size and its review action. */
export function scanCleanupSizeReviewJumpText(t: TTranslateFn, jump: IScanCleanupSizeReviewJump, locale = 'en') {
    const named = jump.count === 1 || (jump.uniqueDriver && jump.entry.role === 'sets-size');
    const role = jump.entry.role === 'oversized-peer' ? undefined : JUMP_SENTENCE_KEYS[jump.entry.role];
    const message = !named
        ? t('scanCleanup.preview.sizeReview.multiple', { count: jump.count })
        : jump.entry.role === 'fitted-to-canvas' &&
            jump.entry.scalePercent !== undefined &&
            Number.isFinite(jump.entry.scalePercent) &&
            jump.entry.scalePercent > 0
          ? jump.entry.half !== 'whole'
              ? scanCleanupPageSizeSentence(t, jump.entry, locale)
              : t(JUMP_FITTED_PERCENT_SENTENCE_KEYS[jump.entry.axes], {
                    page: jump.page,
                    percent: formatScalePercent(jump.entry.scalePercent, locale),
                })
          : role === undefined
            ? t('scanCleanup.preview.sizeReview.affects', { page: jump.page })
            : t(role[jump.entry.axes], { page: jump.page });
    return {
        message,
        action:
            jump.count === 1
                ? t('scanCleanup.preview.sizeReview.reviewPage', { page: jump.page })
                : t('scanCleanup.preview.sizeReview.reviewPages', { count: jump.count }),
    };
}

function definedRows(rows: ReadonlyArray<readonly [string, string | null]>) {
    return rows.flatMap(([label, value]) =>
        value === null
            ? []
            : [
                  {
                      label,
                      value,
                  },
              ],
    );
}

function outputHalfLabel(t: TTranslateFn, half: IScanCleanupPageOutputDiagnostics['half']) {
    return {
        full: t('scanCleanup.preview.outputHalf.full'),
        left: t('scanCleanup.preview.outputHalf.left'),
        right: t('scanCleanup.preview.outputHalf.right'),
    }[half];
}

function trimValue(t: TTranslateFn, trim: IScanCleanupContentAcceptedTrim) {
    return t('scanCleanup.pages.diagnostics.acceptedTrimValue', {
        side: t(`scanCleanup.pages.diagnostics.trimSide.${trim.side}`),
        score: formatConfidence(t, trim.score),
        threshold: formatConfidence(t, trim.threshold),
    });
}

function blockValue(t: TTranslateFn, block: IScanCleanupContentBlockEvidence) {
    const evidence =
        [
            block.pictureMaskOverlapPixels > 0 ? t('scanCleanup.pages.diagnostics.pictureEvidence') : '',
            block.headingEvidence ? t('scanCleanup.pages.diagnostics.headingEvidence') : '',
            block.grayscaleEvidence ? t('scanCleanup.pages.diagnostics.grayscaleEvidence') : '',
            block.textEvidence ? t('scanCleanup.pages.diagnostics.textEvidence') : '',
        ]
            .filter(Boolean)
            .join(', ') || t('scanCleanup.pages.diagnostics.noProtectedEvidence');
    return t('scanCleanup.pages.diagnostics.boundsValue', {
        x: Math.round(block.bounds.xPx),
        y: Math.round(block.bounds.yPx),
        width: Math.round(block.bounds.widthPx),
        height: Math.round(block.bounds.heightPx),
        evidence,
    });
}

function trimRows(t: TTranslateFn, outputs: readonly IScanCleanupPageOutputDiagnostics[]) {
    return outputs.flatMap((output) => {
        const prefix = outputs.length > 1 ? `${outputHalfLabel(t, output.half)} · ` : '';
        const trims = output.contentDiagnostics?.acceptedTrims ?? [];
        const rows = [
            ...trims.map((trim) => ({
                label: `${prefix}${t('scanCleanup.pages.diagnostics.acceptedTrim')}`,
                value: trimValue(t, trim),
            })),
            ...trims
                .flatMap((trim) => trim.removedBlocks)
                .map((block) => ({
                    label: `${prefix}${t('scanCleanup.pages.diagnostics.removedBounds')}`,
                    value: blockValue(t, block),
                })),
            ...(output.contentDiagnostics?.protectedBlocks ?? []).map((block) => ({
                label: `${prefix}${t('scanCleanup.pages.diagnostics.protectedBounds')}`,
                value: blockValue(t, block),
            })),
        ];
        return rows.length > 0
            ? rows
            : [
                  {
                      label: `${prefix}${t('scanCleanup.pages.diagnostics.trimResult')}`,
                      value: t('scanCleanup.pages.diagnostics.noTrim'),
                  },
              ];
    });
}

/**
 * Only rows the analysis actually produced: an engineering dump three quarters
 * of which reads "Unavailable" teaches nothing about this page.
 */
export function scanCleanupPageDiagnosticGroups(
    t: TTranslateFn,
    facts: Pick<
        IScanCleanupPageFacts,
        'diagnostics' | 'recommendedOutputMode' | 'recommendedOutputModeConfidence' | 'recommendedOutputModeReason'
    >,
): IScanCleanupPageDiagnosticGroup[] {
    const diagnostics = facts.diagnostics;
    if (!diagnostics) {
        return [];
    }
    const recommended = facts.recommendedOutputMode ?? diagnostics.recommendedOutputMode;
    const reason = facts.recommendedOutputModeReason ?? diagnostics.recommendedOutputModeReason;
    const route = diagnostics.binarizationMode ?? diagnostics.binarizationDiagnostics?.route;
    const evidence = diagnostics.binarizationDiagnostics;
    const outputs = diagnostics.outputDiagnostics ?? [];
    const sideConfidence = outputs[0]?.contentDiagnostics?.sideConfidence;
    const deskew =
        diagnostics.detectedSkewDegrees === undefined
            ? null
            : diagnostics.manualSkew === true
              ? t('scanCleanup.pages.diagnostics.deskewManualValue', { angle: diagnostics.detectedSkewDegrees.toFixed(2) })
              : // The detector's skew score is a peak-to-average ratio, not a
                // probability, so it is not shown as a percentage.
                t('scanCleanup.settings.rotationDegrees', { value: diagnostics.detectedSkewDegrees.toFixed(2) });
    return [
        {
            title: t('scanCleanup.pages.diagnostics.modeDecision'),
            notes: [],
            rows: definedRows([
                [
                    t('scanCleanup.pages.diagnostics.recommendedMode'),
                    recommended === undefined
                        ? null
                        : t('scanCleanup.pages.diagnostics.recommendedModeValue', {
                              mode: scanCleanupOutputModeLabel(t, recommended),
                              confidence: formatConfidence(
                                  t,
                                  facts.recommendedOutputModeConfidence ?? diagnostics.recommendedOutputModeConfidence,
                              ),
                          }),
                ],
                [
                    t('scanCleanup.pages.diagnostics.reason'),
                    reason === undefined ? null : t(`scanCleanup.pages.diagnostics.modeReason.${reason}`),
                ],
                [t('scanCleanup.pages.diagnostics.binarization'), route ? t(`scanCleanup.advanced.binarization.${route}`) : null],
                [
                    t('scanCleanup.pages.diagnostics.contrastIllumination'),
                    evidence
                        ? t('scanCleanup.pages.diagnostics.contrastIlluminationValue', {
                              contrast: evidence.robustContrast.toFixed(1),
                              illumination: evidence.illuminationDeviation.toFixed(1),
                          })
                        : null,
                ],
                [
                    t('scanCleanup.pages.diagnostics.edgeStroke'),
                    evidence
                        ? t('scanCleanup.pages.diagnostics.edgeStrokeValue', {
                              edge: formatConfidence(t, evidence.edgeDensity),
                              stroke: evidence.estimatedStrokeWidthPx.toFixed(1),
                          })
                        : null,
                ],
                [
                    t('scanCleanup.pages.diagnostics.borderAgreement'),
                    evidence
                        ? t('scanCleanup.pages.diagnostics.borderAgreementValue', {
                              border: formatConfidence(t, evidence.darkBorderCoverage),
                              agreement: formatConfidence(t, evidence.otsuAdaptiveAgreement),
                          })
                        : null,
                ],
                [
                    t('scanCleanup.pages.diagnostics.despeckleFallback'),
                    diagnostics.despeckleFallback === undefined
                        ? null
                        : t(
                              diagnostics.despeckleFallback
                                  ? 'scanCleanup.pages.diagnostics.fallbackUsed'
                                  : 'scanCleanup.pages.diagnostics.fallbackNotUsed',
                          ),
                ],
            ]),
        },
        {
            title: t('scanCleanup.pages.diagnostics.contentTrim'),
            notes: [],
            rows: trimRows(t, outputs),
        },
        {
            title: t('scanCleanup.pages.diagnostics.geometry'),
            notes: [
                diagnostics.reconciled === true ? t('scanCleanup.pages.diagnostics.reconciled') : '',
                diagnostics.splitAbstained === true ? t('scanCleanup.pages.diagnostics.splitAbstained') : '',
            ].filter(Boolean),
            rows: definedRows([
                [
                    t('scanCleanup.pages.diagnostics.layout'),
                    t('scanCleanup.pages.diagnostics.layoutValue', {
                        layout: classificationLabel(t, diagnostics.layoutClassification),
                        confidence: formatConfidence(t, diagnostics.layoutConfidence),
                    }),
                ],
                [t('scanCleanup.pages.diagnostics.deskew'), deskew],
                [
                    t('scanCleanup.pages.diagnostics.sideConfidence'),
                    sideConfidence
                        ? (['left', 'top', 'right', 'bottom'] as const)
                              .map((side) =>
                                  t('scanCleanup.pages.diagnostics.sideConfidenceValue', {
                                      side: t(`scanCleanup.pages.diagnostics.trimSide.${side}`),
                                      confidence: formatConfidence(t, sideConfidence[side]),
                                  }),
                              )
                              .join(' · ')
                        : null,
                ],
                [
                    t('scanCleanup.pages.diagnostics.dewarp'),
                    diagnostics.autoDewarpAttempted === true
                        ? t(
                              diagnostics.dewarpApplied
                                  ? 'scanCleanup.pages.diagnostics.dewarpApplied'
                                  : 'scanCleanup.pages.diagnostics.dewarpGated',
                              { confidence: formatConfidence(t, diagnostics.dewarpConfidence) },
                          )
                        : null,
                ],
            ]),
        },
    ].filter((group) => group.rows.length > 0 || group.notes.length > 0);
}
