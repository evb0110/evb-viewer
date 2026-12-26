import type { IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';

export function findInitialRenderAuthorityViolations(entries: readonly IPdfRenderTraceEntry[], targetPage: number) {
    const firstCanvasMountIndex = entries.findIndex(
        (entry) => entry.event === 'renderer-canvas-mounted' && entry.payload.pageNumber === targetPage,
    );
    if (firstCanvasMountIndex < 0) {
        return [`no render trace canvas mount was recorded for page ${String(targetPage)}`];
    }

    const violations: string[] = [];
    const preCanvasEntries = entries.slice(0, firstCanvasMountIndex + 1);
    const requestIds = new Set(
        preCanvasEntries
            .filter((entry) => entry.event === 'renderer-single-page-begin' && entry.payload.pageNumber === targetPage)
            .map((entry) => entry.payload.requestId)
            .filter((requestId): requestId is number => typeof requestId === 'number'),
    );
    if (requestIds.size !== 1) {
        violations.push(
            `expected one page-${String(targetPage)} render authority before first canvas, observed request IDs ${JSON.stringify([...requestIds])}`,
        );
    }

    const competingEvents = preCanvasEntries.filter(
        (entry) =>
            (entry.event === 'renderer-canvas-render-cancel-existing-task' && entry.payload.pageNumber === targetPage) ||
            entry.event === 'navigation-viewport-authority-retry',
    );
    if (competingEvents.length > 0) {
        violations.push(`competing pre-canvas authority events: ${JSON.stringify(competingEvents)}`);
    }

    return violations;
}
