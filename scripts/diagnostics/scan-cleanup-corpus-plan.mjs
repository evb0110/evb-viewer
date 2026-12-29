export function resolveFixturePages(fixture) {
    if (Array.isArray(fixture.pages)) {
        if (fixture.pages.length === 0 || fixture.pages.some((page) => !Number.isSafeInteger(page) || page < 1)) {
            throw new Error(`Invalid pages for fixture "${String(fixture.id)}"`);
        }
        return [...fixture.pages];
    }
    const range = fixture.pageRange;
    if (
        range === null ||
        typeof range !== 'object' ||
        !Number.isSafeInteger(range.from) ||
        !Number.isSafeInteger(range.to) ||
        range.from < 1 ||
        range.to < range.from
    ) {
        throw new Error(`Invalid pageRange for fixture "${String(fixture.id)}"`);
    }
    return Array.from({ length: range.to - range.from + 1 }, (_, index) => range.from + index);
}

function modePreservationRank(analysis) {
    if (analysis.recommendedOutputMode === 'bw') {
        return 0;
    }
    if (analysis.recommendedOutputMode === 'color') {
        return 2;
    }
    if (analysis.recommendedOutputMode === 'mixed' && analysis.outputModeDiagnostics?.significantColor === true) {
        return 2;
    }
    return 1;
}

function hasMaterialPreservationEvidence(analysis) {
    const diagnostics = analysis.outputModeDiagnostics;
    if (diagnostics === null || typeof diagnostics !== 'object') {
        return false;
    }
    return (
        diagnostics.significantColor === true ||
        diagnostics.significantPicture === true ||
        diagnostics.coherentOutsideTonalRegion === true ||
        diagnostics.rule === 'continuous-tone' ||
        diagnostics.rule === 'picture'
    );
}

export function crossResolutionModeEvidence(pageRuns) {
    const unstablePages = pageRuns
        .filter((page) => page.analysis.recommendedOutputMode !== page.finalInputAnalysis.recommendedOutputMode)
        .map(
            (page) =>
                `p${page.pageNumber} ${String(page.analysis.recommendedOutputMode)}` +
                `->${String(page.finalInputAnalysis.recommendedOutputMode)}`,
        );
    const destructivePages = pageRuns
        .filter(
            (page) =>
                modePreservationRank(page.analysis) < modePreservationRank(page.finalInputAnalysis) &&
                hasMaterialPreservationEvidence(page.finalInputAnalysis),
        )
        .map(
            (page) =>
                `p${page.pageNumber} ${String(page.analysis.recommendedOutputMode)}` +
                `->${String(page.finalInputAnalysis.recommendedOutputMode)}`,
        );
    return {
        destructivePages,
        unstablePages,
    };
}
