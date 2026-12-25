import { parsePageNumber } from '@contracts/pageNumbers';
import type {
    IScanCleanupOptions,
    IScanCleanupPageOverride,
    TScanCleanupLayoutByPage,
    TScanCleanupLayoutClassification,
    TScanCleanupOutputHalf,
    TScanCleanupPageLayoutOverride,
    TScanCleanupPageOverrides,
} from '@contracts/scan-cleanup/domain';
import { SCAN_CLEANUP_OUTPUT_HALVES } from '@contracts/scan-cleanup/domain';
import type { IScanCleanupMarginsMm } from '@contracts/scan-cleanup/geometry';
import type { IScanCleanupPagePlanEvidence, IScanCleanupPreviewMetadata } from '@contracts/scan-cleanup/ipc';
import {
    attachScanCleanupPageOverrideDefaults,
    createScanCleanupPageOverride,
    getScanCleanupPageOverride,
    getScanCleanupPageOverrideDefaults,
} from '@contracts/scan-cleanup/scanCleanupPageOverrides';

export function usesScanCleanupInkAlignment(options: IScanCleanupOptions) {
    return (
        options.matchPageSize &&
        (options.pageAlignment === 'ink' ||
            Object.values(options.pageOverrideDefaults?.placementOverrides ?? {}).some((alignment) => alignment === 'ink') ||
            Object.values(options.pageOverrides).some((override) =>
                Object.values(override.placementOverrides ?? {}).some((alignment) => alignment === 'ink'),
            ))
    );
}

export function resolveScanCleanupMarginsMm(documentMargins: IScanCleanupMarginsMm, override: Pick<IScanCleanupPageOverride, 'marginsMm'>) {
    return override.marginsMm ?? documentMargins;
}

export function resolveScanCleanupOutputPlacement(
    documentDefault: IScanCleanupOptions['pageAlignment'],
    override: Pick<IScanCleanupPageOverride, 'placementOverrides'>,
    half: IScanCleanupPreviewMetadata['half'],
) {
    return override.placementOverrides?.[half] ?? documentDefault;
}

/**
 * The halves a sheet is printed as. A forced layout decides by itself; an
 * automatic one follows the sheet's classification. An offcut keeps the half
 * its evidence names, else the wider side of its cutter, as native cuts it (a
 * detected offcut drops under 30% of the sheet, so never a near tie). A manual
 * box on a half the layout no longer produces is not an output to place.
 */
export function resolveScanCleanupProducedHalves(
    options: Pick<IScanCleanupOptions, 'layoutMode'>,
    pageOverride: IScanCleanupPageOverride,
    sheet: {
        layoutClassification: TScanCleanupLayoutClassification | undefined;
        evidence: Pick<IScanCleanupPagePlanEvidence, 'outputs' | 'automaticSplit'> | undefined;
    },
): readonly TScanCleanupOutputHalf[] {
    const layout = resolveScanCleanupPageLayout(options.layoutMode, pageOverride.layoutOverride);
    if (layout === 'keep-left' || layout === 'keep-right') {
        return [layout === 'keep-left' ? 'left' : 'right'];
    }
    if (layout === 'force-single') {
        return ['full'];
    }
    if (layout === 'force-two-page' || pageOverride.manualSplit !== null) {
        return ['left', 'right'];
    }
    if (sheet.layoutClassification === 'single-uncut-page') {
        return ['full'];
    }
    if (sheet.layoutClassification === 'two-page-spread') {
        return ['left', 'right'];
    }
    if (sheet.layoutClassification !== 'page-with-offcut') {
        return SCAN_CLEANUP_OUTPUT_HALVES;
    }
    const reported = SCAN_CLEANUP_OUTPUT_HALVES.filter((half) => half !== 'full' && sheet.evidence?.outputs[half] !== undefined);
    if (reported.length > 0) {
        return reported;
    }
    const cutter = sheet.evidence?.automaticSplit?.xNormalized;
    if (cutter !== undefined) {
        return [cutter >= 0.5 ? 'left' : 'right'];
    }
    return SCAN_CLEANUP_OUTPUT_HALVES;
}

export function resolveScanCleanupPageLayout(layoutMode: IScanCleanupOptions['layoutMode'], override: TScanCleanupPageLayoutOverride) {
    if (override === 'single') {
        return 'force-single' as const;
    }
    if (override === 'spread') {
        return 'force-two-page' as const;
    }
    if (override === 'keep-left' || override === 'keep-right') {
        return override;
    }
    return layoutMode;
}

/**
 * The layouts a run is told to expect, as a plain record the bridge can carry.
 * Matched page size is measured over the pages a run produces, and this is what
 * the preview and the run are both measured against.
 */
export function toScanCleanupLayoutByPage(
    classifications: ReadonlyMap<number, IScanCleanupPreviewMetadata['layoutClassification']>,
): TScanCleanupLayoutByPage {
    const layouts: TScanCleanupLayoutByPage = {};
    for (const [pageNumber, classification] of classifications) {
        layouts[String(pageNumber)] = classification;
    }
    return layouts;
}

/**
 * Compact main-process request identity for the spread classifications a
 * matched render was asked to use.
 *
 * That is the whole of it, because a spread is the only classification the
 * matched canvas reads — every other page is measured as the whole sheet it is,
 * classified or not (see resolveScanCleanupDocumentCanvas). Classifying another
 * page as anything but a spread therefore cannot move the rectangle. Renderer
 * invalidation is deliberately keyed on the resolved canvas plan instead: on
 * a spread-majority book this set can grow hundreds of times while the actual
 * rectangle remains unchanged.
 */
export function scanCleanupLayoutSignature(layouts: TScanCleanupLayoutByPage) {
    const spreads = Object.entries(layouts)
        .filter((entry) => entry[1] === 'two-page-spread')
        .map((entry) => Number(entry[0]))
        .sort((left, right) => left - right);
    const ranges: string[] = [];
    let rangeStart: number | undefined;
    let rangeEnd = 0;
    const flushRange = () => {
        if (rangeStart !== undefined) {
            ranges.push(rangeStart === rangeEnd ? String(rangeStart) : `${String(rangeStart)}-${String(rangeEnd)}`);
        }
    };
    for (const spread of spreads) {
        if (rangeStart === undefined || spread !== rangeEnd + 1) {
            flushRange();
            rangeStart = spread;
        }
        rangeEnd = spread;
    }
    flushRange();
    return ranges.join(',');
}

/**
 * The rest of what a cached preview has to be revalidated against when matched
 * page size is on: the document-wide inputs the matched canvas is measured
 * from, which no single page's cache key carries.
 *
 * `resolveScanCleanupDocumentCanvas` reads the whole document to answer one
 * rectangle — which pages are produced at all (`excluded`), how many outputs
 * each sheet is cut into (`layoutOverride`, including keep-left/right, and
 * whether a `manualSplit` exists), and whether any page can be rendered in
 * continuous tone, which halves the pixel budget the grid is held inside
 * (`outputModeOverride`). Excluding page 40 therefore changes the canvas page 1
 * was drawn on, and without this the renderer would keep serving page 1 from a
 * cache measured against the old document.
 *
 * Only the non-default overrides are visited — the record holds nothing else —
 * so this is proportional to what the user has actually touched rather than to
 * the document's length, and it is derived once per settings change rather than
 * once per cache key.
 *
 * Each field is reduced to what the canvas can actually read: the split's
 * position and the exact tone of a page's output mode do not move the
 * rectangle, and keying on them would throw away every cached page of the
 * document for an edit that cannot have changed it.
 *
 * Every entry is read through `getScanCleanupPageOverride`, because the record
 * also arrives from disk and from the bridge, where a partially written entry
 * leaves a field absent rather than at its default. The canvas resolves those
 * entries the same way, so a signature taken off the raw record would distinguish
 * two documents the canvas cannot tell apart and drop the whole preview cache.
 */
export function scanCleanupMatchedCanvasOverridesSignature(
    overrides: TScanCleanupPageOverrides,
    pageOverrideDefaults?: IScanCleanupPageOverride,
    documentMargins?: IScanCleanupMarginsMm,
) {
    const serialize = (override: IScanCleanupPageOverride) => {
        const manualBoxes = override.manualContentBoxes ?? {};
        const boxEntries = Object.keys(manualBoxes)
            .sort()
            .map((half) => {
                const box = manualBoxes[half as TScanCleanupOutputHalf];
                return box === undefined
                    ? ''
                    : `${half}:${String(box.xNormalized)},${String(box.yNormalized)},${String(box.widthNormalized)},${String(box.heightNormalized)},${String(box.rotationDegrees)}`;
            })
            .filter((entry) => entry !== '')
            .join(';');
        const margins = override.marginsMm
            ? `${String(override.marginsMm.leftMm)},${String(override.marginsMm.topMm)},${String(override.marginsMm.rightMm)},${String(override.marginsMm.bottomMm)}`
            : '';
        return [
            override.excluded ? 'excluded' : '',
            override.layoutOverride,
            override.manualSplit ? 'split' : '',
            // Only whether the page can leave the bilevel pixel budget.
            override.outputModeOverride === undefined ? '' : override.outputModeOverride === 'bw' ? 'bw' : 'tonal',
            override.rotationDegrees === 0 ? '' : String(override.rotationDegrees),
            boxEntries,
            margins,
        ].join(':');
    };
    const defaultToken = ':auto:::::';
    const defaults = serialize(
        pageOverrideDefaults === undefined
            ? getScanCleanupPageOverrideDefaults(overrides)
            : createScanCleanupPageOverride(pageOverrideDefaults, documentMargins),
    );
    const defaultEntry = defaults === defaultToken ? '' : `@default=${defaults}`;
    const pageEntries = Object.keys(overrides)
        .map((pageKey) => {
            const pageNumber = parsePageNumber(Number(pageKey));
            if (pageNumber === null) {
                return '';
            }
            const canvasInputs = serialize(
                pageOverrideDefaults === undefined
                    ? getScanCleanupPageOverride(overrides, pageNumber)
                    : getScanCleanupPageOverride(overrides, pageNumber, pageOverrideDefaults, documentMargins),
            );
            return canvasInputs === defaultToken ? '' : `${pageKey}=${canvasInputs}`;
        })
        .filter((entry) => entry !== '')
        .sort()
        .join(',');
    return [defaultEntry, pageEntries].filter((entry) => entry !== '').join(',');
}

function automaticOutputCount(classification: IScanCleanupPreviewMetadata['layoutClassification'] | undefined) {
    return classification === 'two-page-spread' ? 2 : 1;
}

export function estimateScanCleanupOutputPages(
    totalPages: number,
    options: Pick<IScanCleanupOptions, 'layoutMode' | 'pageOverrides'> &
        Partial<Pick<IScanCleanupOptions, 'pageOverrideDefaults'>> &
        Partial<Pick<IScanCleanupOptions, 'skipBlankPages'>>,
    classifications: ReadonlyMap<number, IScanCleanupPreviewMetadata['layoutClassification']>,
) {
    const pageCount = Math.max(0, Math.floor(totalPages));
    if (options.pageOverrideDefaults !== undefined) {
        attachScanCleanupPageOverrideDefaults(options.pageOverrides, options.pageOverrideDefaults);
    }
    const defaultOverride = options.pageOverrideDefaults ?? getScanCleanupPageOverrideDefaults(options.pageOverrides);
    const resolveOutput = (
        override: IScanCleanupPageOverride,
        classification: IScanCleanupPreviewMetadata['layoutClassification'] | undefined,
    ) => {
        if (override.excluded) {
            return {
                automatic: false,
                count: 0,
            };
        }
        const layout = resolveScanCleanupPageLayout(options.layoutMode, override.layoutOverride);
        // A kept half or a forced single page is one output whatever cut it
        // keeps, as in the page's own output halves.
        if (layout === 'force-single' || layout === 'keep-left' || layout === 'keep-right') {
            return {
                automatic: false,
                count: 1,
            };
        }
        if (layout === 'force-two-page' || override.manualSplit !== null) {
            return {
                automatic: false,
                count: 2,
            };
        }
        return {
            automatic: true,
            count: classification === undefined ? 1 : automaticOutputCount(classification),
        };
    };
    const defaultResolution = resolveOutput(defaultOverride, undefined);
    let outputPages = defaultResolution.count * pageCount;
    let exact = options.skipBlankPages !== true;
    const fixedPages = new Set<number>();
    let fixedAutomaticPagesMissingClassification = false;
    for (const pageKey of Object.keys(options.pageOverrides)) {
        const pageNumber = parsePageNumber(Number(pageKey), pageCount);
        if (pageNumber === null) {
            continue;
        }
        fixedPages.add(pageNumber);
        const classification = classifications.get(pageNumber);
        const pageOverride = getScanCleanupPageOverride(options.pageOverrides, pageNumber);
        const explicitPage = resolveOutput(pageOverride, classification);
        // The document baseline starts with one default output per page. Any
        // automatic classification adjustment is added only for pages that do
        // not have a sparse exception below, so remove that same baseline here
        // before applying the explicit page result.
        outputPages += explicitPage.count - defaultResolution.count;
        if (explicitPage.automatic && classification === undefined) {
            fixedAutomaticPagesMissingClassification = true;
        }
    }
    let classifiedAutomaticPages = 0;
    for (const [pageNumber, classification] of classifications) {
        if (!Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > pageCount || fixedPages.has(pageNumber)) {
            continue;
        }
        classifiedAutomaticPages += 1;
        if (defaultResolution.automatic) {
            outputPages += automaticOutputCount(classification) - 1;
        }
    }
    if (
        fixedAutomaticPagesMissingClassification ||
        (defaultResolution.automatic && classifiedAutomaticPages < pageCount - fixedPages.size)
    ) {
        exact = false;
    }
    return {
        exact,
        outputPages,
    };
}

export function shouldShowScanCleanupOutputEstimate(
    totalPages: number,
    options: Pick<IScanCleanupOptions, 'layoutMode' | 'pageOverrides'> & Partial<Pick<IScanCleanupOptions, 'skipBlankPages'>>,
    classifications: ReadonlyMap<number, IScanCleanupPreviewMetadata['layoutClassification']>,
) {
    if (classifications.size > 0 || options.layoutMode !== 'auto') {
        return true;
    }
    return estimateScanCleanupOutputPages(totalPages, options, classifications).exact;
}
