import type { IOcrDiagnostic, TOcrTextSupersessionPolicy } from '@contracts/electronApiOcr';
import type { IPdfOcrPageTextVisibility, TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import { requirePageNumber } from '@contracts/pageNumbers';
import { formatOcrPageSpan } from '@ocr-core/ocrPageSelection';
import { classifyOcrPageText, isForeignHiddenOnlyVisibility, shouldOcrClassifiedPage } from '@ocr-core/pageTextClassifier';

interface IOcrSelectablePage {
    pageNumber: number;
    languages: readonly string[];
    paintedTextBoxes?: readonly TPdfOcrNormalizedBox[];
}

type THybridPaintedBoxesResolution =
    { status: 'not-hybrid' } | { status: 'ready'; boxes: TPdfOcrNormalizedBox[] } | { status: 'unavailable'; reason: string };

/**
 * Shared fail-closed geometry rule for both desktop and browser pipelines:
 * any selected page with visible painted text (including repeat runs over
 * existing EVB layers, which probe an EVB-stripped PDF view) requires usable
 * painted word boxes before OCR may write beside the preserved painted text.
 */
function resolveHybridPaintedTextBoxes(
    pageVisibility: IPdfOcrPageTextVisibility | undefined,
    extractedText: string,
    paintedBoxes: readonly TPdfOcrNormalizedBox[] | undefined,
): THybridPaintedBoxesResolution {
    if (!pageVisibility?.paintedText) {
        return { status: 'not-hybrid' };
    }
    if (paintedBoxes === undefined) {
        return { status: 'unavailable', reason: 'painted-text geometry probe was unavailable' };
    }
    if (paintedBoxes.length === 0 && extractedText.trim().length > 0) {
        return { status: 'unavailable', reason: 'painted-text geometry probe returned no word boxes' };
    }
    return { status: 'ready', boxes: [...paintedBoxes] };
}

interface IOcrPageSelectionNotice {
    pageNumber: number;
    outcome: 'Scheduled' | 'Skipped';
    detail: string;
    level: 'warn' | 'debug';
}

/**
 * Collapses notices for consecutive pages that share an outcome, detail and
 * level into one line, so a 500-page run whose probe failed reports
 * `Scheduled pages 1-500: ...` once instead of 500 times.
 */
function coalesceNotices(notices: readonly IOcrPageSelectionNotice[]) {
    const spans: Array<{ firstPage: number; lastPage: number; notice: IOcrPageSelectionNotice }> = [];
    for (const notice of notices) {
        const previous = spans.at(-1);
        if (
            previous !== undefined &&
            previous.lastPage + 1 === notice.pageNumber &&
            previous.notice.outcome === notice.outcome &&
            previous.notice.detail === notice.detail &&
            previous.notice.level === notice.level
        ) {
            previous.lastPage = notice.pageNumber;
            continue;
        }
        spans.push({ firstPage: notice.pageNumber, lastPage: notice.pageNumber, notice });
    }
    return spans.map(({ firstPage, lastPage, notice }) => ({
        level: notice.level,
        message: `${notice.outcome} ${formatOcrPageSpan(firstPage, lastPage)}: ${notice.detail}`,
    }));
}

/**
 * Which requested pages OCR recognizes, given what each already shows: the
 * writer's visibility report and the page's extracted text (absent from
 * `texts` when extraction failed; any present string — including `""` — is
 * treated as available text verbatim). A page whose text the writer cannot
 * replace safely is skipped rather than failing the run after recognition.
 * Warnings and log lines name runs of consecutive pages once; diagnostics
 * stay per page.
 */
export function selectOcrPagesByExistingText<TPage extends IOcrSelectablePage>(input: {
    pages: readonly TPage[];
    supersessionPolicy: TOcrTextSupersessionPolicy;
    visibility: ReadonlyMap<number, IPdfOcrPageTextVisibility>;
    texts: ReadonlyMap<number, string>;
    textBoxes?: ReadonlyMap<number, readonly TPdfOcrNormalizedBox[] | undefined>;
    log?: (level: 'debug' | 'warn', message: string) => void;
}) {
    const pages: TPage[] = [];
    const notices: IOcrPageSelectionNotice[] = [];
    const diagnostics: IOcrDiagnostic[] = [];
    const schedule = (page: TPage, detail: string) => {
        notices.push({ pageNumber: page.pageNumber, outcome: 'Scheduled', detail, level: 'warn' });
        pages.push(page);
    };
    // Keeping a page's own text because the policy asked for it is information
    // about the run (`info`, `debug`), not a warning that it fell short.
    const skip = (pageNumber: number, detail: string, severity: 'warning' | 'info' = 'warning') => {
        notices.push({ pageNumber, outcome: 'Skipped', detail, level: severity === 'warning' ? 'warn' : 'debug' });
        diagnostics.push({
            code: 'OCR_EXISTING_TEXT_SKIPPED',
            severity,
            pageNumber: requirePageNumber(pageNumber),
            message: `Skipped page ${pageNumber}: ${detail}`,
        });
    };
    // The writer refuses a page whose text it cannot replace safely, and that
    // refusal would fail the whole run after recognition; skip the page instead.
    const skipUnsupportedPage = (pageNumber: number, reason: string) =>
        skip(pageNumber, `its existing text cannot be replaced safely (${reason})`);

    for (const page of input.pages) {
        const pageVisibility = input.visibility.get(page.pageNumber);
        const unsupported = pageVisibility?.unsupported ?? null;
        const extractedText = input.texts.get(page.pageNumber);
        if (extractedText === undefined) {
            const canReplaceWithoutTextProbe =
                input.supersessionPolicy === 'replace-all' ||
                (input.supersessionPolicy === 'replace-evb' && pageVisibility?.evbOcrLayer === true) ||
                isForeignHiddenOnlyVisibility(pageVisibility);
            if (canReplaceWithoutTextProbe && unsupported !== null) {
                skipUnsupportedPage(page.pageNumber, unsupported);
                continue;
            }
            const probeUnavailable = `existing-text probe was unavailable under ${input.supersessionPolicy} policy`;
            if (canReplaceWithoutTextProbe && !pageVisibility?.paintedText && (pageVisibility?.uncertain ?? null) === null) {
                schedule(page, probeUnavailable);
                continue;
            }
            skip(page.pageNumber, probeUnavailable);
            continue;
        }
        const classification = classifyOcrPageText({
            extractedText,
            ...(pageVisibility === undefined ? {} : { visibility: pageVisibility }),
            languages: [...page.languages],
        });
        if (shouldOcrClassifiedPage(classification, input.supersessionPolicy)) {
            if (unsupported !== null) {
                skipUnsupportedPage(page.pageNumber, unsupported);
                continue;
            }
            const paintedBoxes = resolveHybridPaintedTextBoxes(pageVisibility, extractedText, input.textBoxes?.get(page.pageNumber));
            if (paintedBoxes.status === 'unavailable') {
                skip(page.pageNumber, `visible painted text could not be deduplicated safely (${paintedBoxes.reason})`);
                continue;
            }
            pages.push(
                paintedBoxes.status === 'ready' && paintedBoxes.boxes.length > 0 ? { ...page, paintedTextBoxes: paintedBoxes.boxes } : page,
            );
            continue;
        }
        skip(page.pageNumber, `classified ${classification} under ${input.supersessionPolicy} policy`, 'info');
    }
    const lines = coalesceNotices(notices);
    for (const line of lines) {
        input.log?.(line.level, line.message);
    }
    return {
        pages,
        warnings: lines.filter((line) => line.level === 'warn').map((line) => line.message),
        diagnostics,
    };
}
