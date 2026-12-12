import { requirePageNumber } from '@contracts/pageNumbers';
import {
    isOcrSupersessionAcknowledged,
    OCR_PREPROCESSING_MODES,
    OCR_QUALITY_PROFILES,
    OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM,
    OCR_TEXT_SUPERSESSION_POLICIES,
    type IOcrSearchablePdfOptions,
    type IOcrSearchablePdfPage,
    type IOcrSearchablePdfPageRange,
    type TOcrErrorCode,
    type TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import { isSupportedPageSegmentationMode, UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM } from '@contracts/agentOcr';
import { validateOcrLanguageSelection } from '@contracts/ocrLanguages';
import { isOneOf, isRecord } from '@contracts/runtimeGuards';

const MAX_SELECTION_RANGES = 100_000;
const MAX_EXPLICIT_PAGE_REQUESTS = 100_000;

/** An OCR request that no platform may start; the message names the field at fault. */
export class OcrPayloadValidationError extends Error {
    readonly code: TOcrErrorCode;
    readonly subsystem = 'ocr';

    constructor(message: string, code: TOcrErrorCode = 'OCR_INVALID_PAYLOAD') {
        super(message);
        this.name = 'OcrPayloadValidationError';
        this.code = code;
    }
}

/** A request field the caller set itself; an inherited property never supplies or authorizes an option. */
function readOwn(record: Record<string, unknown>, key: string): unknown {
    return Object.hasOwn(record, key) ? record[key] : undefined;
}

function asPositiveInteger(value: unknown, fieldName: string) {
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 1) {
        throw new OcrPayloadValidationError(`${fieldName} must be a positive safe integer`);
    }
    return value;
}

function asOptionalDpi(value: unknown, fieldName: string) {
    if (value === null || value === undefined) {
        return undefined;
    }
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        throw new OcrPayloadValidationError(`${fieldName} must be a finite number`);
    }
    const rounded = Math.round(value);
    if (rounded < 72 || rounded > 1200) {
        throw new OcrPayloadValidationError(`${fieldName} must be between 72 and 1200`);
    }
    return rounded;
}

function asOptionalChoice<T extends string>(values: readonly T[], value: unknown, fieldName: string) {
    if (value === null || value === undefined) {
        return undefined;
    }
    if (!isOneOf(values, value)) {
        throw new OcrPayloadValidationError(`${fieldName} must be one of: ${values.join(', ')}`);
    }
    return value;
}

function asOptionalPageSegmentationMode(value: unknown, fieldName: string) {
    if (value === null || value === undefined) {
        return undefined;
    }
    if (!isSupportedPageSegmentationMode(value)) {
        throw new OcrPayloadValidationError(`${fieldName} ${UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM}`);
    }
    return value;
}

/**
 * Recognition options as desktop IPC, the browser engine and their shared
 * platform schema accept them: a legacy DPI number or an options object of
 * the caller's own fields, with replace-all only when acknowledged.
 */
export function normalizeOcrSearchablePdfOptions(value: unknown): IOcrSearchablePdfOptions {
    if (value === null || value === undefined) {
        return {};
    }
    if (typeof value === 'number') {
        const renderDpi = asOptionalDpi(value, 'renderDpi');
        return renderDpi === undefined ? {} : { renderDpi };
    }
    if (!isRecord(value)) {
        throw new OcrPayloadValidationError('ocrOptions must be an object or legacy renderDpi number');
    }
    const renderDpi = asOptionalDpi(readOwn(value, 'renderDpi'), 'ocrOptions.renderDpi');
    const qualityProfile = asOptionalChoice(OCR_QUALITY_PROFILES, readOwn(value, 'qualityProfile'), 'ocrOptions.qualityProfile');
    const preprocessingMode = asOptionalChoice(
        OCR_PREPROCESSING_MODES,
        readOwn(value, 'preprocessingMode'),
        'ocrOptions.preprocessingMode',
    );
    const pageSegmentationMode = asOptionalPageSegmentationMode(readOwn(value, 'pageSegmentationMode'), 'ocrOptions.pageSegmentationMode');
    const supersessionPolicy = asOptionalChoice(
        OCR_TEXT_SUPERSESSION_POLICIES,
        readOwn(value, 'supersessionPolicy'),
        'ocrOptions.supersessionPolicy',
    );
    const replaceAllAcknowledged = readOwn(value, 'replaceAllAcknowledged');
    if (replaceAllAcknowledged !== undefined && typeof replaceAllAcknowledged !== 'boolean') {
        throw new OcrPayloadValidationError('ocrOptions.replaceAllAcknowledged must be a boolean');
    }
    if (!isOcrSupersessionAcknowledged(supersessionPolicy, replaceAllAcknowledged)) {
        throw new OcrPayloadValidationError(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
    }
    return {
        ...(renderDpi === undefined ? {} : { renderDpi }),
        ...(qualityProfile === undefined ? {} : { qualityProfile }),
        ...(preprocessingMode === undefined ? {} : { preprocessingMode }),
        ...(pageSegmentationMode === undefined ? {} : { pageSegmentationMode }),
        ...(supersessionPolicy === undefined ? {} : { supersessionPolicy }),
        ...(replaceAllAcknowledged === undefined ? {} : { replaceAllAcknowledged }),
    };
}

/** A requested language list through the shared registry check, or the reason it is refused. */
function requireOcrLanguageSelection(value: unknown) {
    const selection = validateOcrLanguageSelection(value);
    if (!selection.ok) {
        throw new OcrPayloadValidationError(selection.problem);
    }
    return selection.languages;
}

function asPageRequest(payload: unknown, fieldName: string): IOcrSearchablePdfPage {
    if (!isRecord(payload)) {
        throw new OcrPayloadValidationError(`${fieldName} must be an object`);
    }
    return {
        pageNumber: requirePageNumber(asPositiveInteger(readOwn(payload, 'pageNumber'), `${fieldName}.pageNumber`)),
        languages: requireOcrLanguageSelection(readOwn(payload, 'languages')),
    };
}

/** Explicit pages in ascending order, each at most once. */
function asPageRequests(payload: unknown[], fieldName: string) {
    if (payload.length === 0) {
        throw new OcrPayloadValidationError(`${fieldName} must be a non-empty array`);
    }
    if (payload.length > MAX_EXPLICIT_PAGE_REQUESTS) {
        throw new OcrPayloadValidationError(`${fieldName} exceeds maximum size (${MAX_EXPLICIT_PAGE_REQUESTS})`);
    }
    const pages = payload
        .map((page, index) => asPageRequest(page, `${fieldName}[${index}]`))
        .sort((left, right) => left.pageNumber - right.pageNumber);
    for (let index = 1; index < pages.length; index += 1) {
        if (pages[index]!.pageNumber === pages[index - 1]!.pageNumber) {
            throw new OcrPayloadValidationError(`${fieldName} lists page ${pages[index]!.pageNumber} more than once`);
        }
    }
    return pages;
}

function asPageRange(payload: unknown, fieldName: string): IOcrSearchablePdfPageRange {
    if (!isRecord(payload)) {
        throw new OcrPayloadValidationError(`${fieldName} must be an object`);
    }
    const firstPage = asPositiveInteger(readOwn(payload, 'firstPage'), `${fieldName}.firstPage`);
    const lastPage = asPositiveInteger(readOwn(payload, 'lastPage'), `${fieldName}.lastPage`);
    if (lastPage < firstPage) {
        throw new OcrPayloadValidationError(`${fieldName}.lastPage must be greater than or equal to firstPage`);
    }
    return {
        firstPage,
        lastPage,
    };
}

/** Sorts ranges and merges overlapping or adjacent ones, so no page is recognized twice. */
function mergeOcrPageRanges(ranges: readonly IOcrSearchablePdfPageRange[]) {
    const sorted = [...ranges].sort((left, right) => left.firstPage - right.firstPage || left.lastPage - right.lastPage);
    const merged: IOcrSearchablePdfPageRange[] = [];
    for (const pageRange of sorted) {
        const previous = merged.at(-1);
        if (previous && pageRange.firstPage <= previous.lastPage + 1) {
            previous.lastPage = Math.max(previous.lastPage, pageRange.lastPage);
        } else {
            merged.push({ ...pageRange });
        }
    }
    return merged;
}

function asPageSelection(payload: unknown, fieldName: string): TOcrSearchablePdfPages {
    if (Array.isArray(payload)) {
        return asPageRequests(payload, fieldName);
    }
    if (!isRecord(payload)) {
        throw new OcrPayloadValidationError(`${fieldName} must be a non-empty array or scalar selection object`);
    }

    // Accept a request wrapper as well as the direct selection form, so callers
    // may add request metadata around the page scope.
    const wrappedSelection = readOwn(payload, 'selection');
    if (wrappedSelection !== undefined) {
        return asPageSelection(wrappedSelection, `${fieldName}.selection`);
    }
    const rawKind = readOwn(payload, 'kind') ?? readOwn(payload, 'mode') ?? readOwn(payload, 'type');
    const pages = readOwn(payload, 'pages');
    if (pages !== undefined && rawKind === undefined) {
        return asPageSelection(pages, `${fieldName}.pages`);
    }
    if (rawKind !== 'all' && rawKind !== 'range' && rawKind !== 'ranges' && rawKind !== 'pages') {
        throw new OcrPayloadValidationError(`${fieldName}.kind must be all, range, ranges, or pages`);
    }
    if (rawKind === 'pages') {
        return asPageSelection(pages, `${fieldName}.pages`);
    }

    const languages = requireOcrLanguageSelection(readOwn(payload, 'languages'));
    if (rawKind === 'all') {
        return {
            kind: 'all',
            pageCount: asPositiveInteger(readOwn(payload, 'pageCount'), `${fieldName}.pageCount`),
            languages,
        };
    }
    if (rawKind === 'range') {
        return {
            kind: 'range',
            ...asPageRange(payload, fieldName),
            languages,
        };
    }

    const rawRanges = readOwn(payload, 'ranges');
    if (!Array.isArray(rawRanges) || rawRanges.length === 0) {
        throw new OcrPayloadValidationError(`${fieldName}.ranges must be a non-empty array`);
    }
    if (rawRanges.length > MAX_SELECTION_RANGES) {
        throw new OcrPayloadValidationError(`${fieldName}.ranges exceeds maximum size (${MAX_SELECTION_RANGES})`);
    }
    const ranges = mergeOcrPageRanges(rawRanges.map((pageRange, index) => asPageRange(pageRange, `${fieldName}.ranges[${index}]`)));
    let pageCount = 0;
    for (const pageRange of ranges) {
        const span = pageRange.lastPage - pageRange.firstPage + 1;
        if (pageCount > Number.MAX_SAFE_INTEGER - span) {
            throw new OcrPayloadValidationError(`${fieldName}.ranges page count exceeds safe integer range`);
        }
        pageCount += span;
    }
    return {
        kind: 'ranges',
        ranges,
        languages,
    };
}

function getSelectionPageRequests(selection: TOcrSearchablePdfPages) {
    if (Array.isArray(selection)) {
        return selection;
    }
    return selection.kind === 'pages' ? selection.pages : [selection];
}

/**
 * A page selection as the registered desktop IPC schema and the browser
 * engine accept it: bounded, explicit pages ascending and unique, ranges
 * merged, and one language set for the whole request, checked with the same
 * registry validator the assistant uses.
 */
export function normalizeOcrPageSelection(payload: unknown, fieldName = 'pages'): TOcrSearchablePdfPages {
    const selection = asPageSelection(payload, fieldName);
    const requestLanguages = new Set(getSelectionPageRequests(selection).flatMap((page) => page.languages));
    requireOcrLanguageSelection([...requestLanguages]);
    return selection;
}

/** The highest page a selection reads; selections from `normalizeOcrPageSelection` end on it. */
export function getLastOcrSelectionPage(selection: TOcrSearchablePdfPages) {
    if (Array.isArray(selection)) {
        return selection.at(-1)?.pageNumber ?? 0;
    }
    switch (selection.kind) {
        case 'all':
            return selection.pageCount;
        case 'range':
            return selection.lastPage;
        case 'ranges':
            return selection.ranges.at(-1)?.lastPage ?? 0;
        case 'pages':
            return selection.pages.at(-1)?.pageNumber ?? 0;
    }
}

/**
 * Refuses a normalized selection that reaches past the document's last page,
 * before any language model is prepared for it.
 */
export function assertOcrPageSelectionWithinDocument(selection: TOcrSearchablePdfPages, documentPageCount: number) {
    const lastPage = getLastOcrSelectionPage(selection);
    if (lastPage > documentPageCount) {
        throw new OcrPayloadValidationError(
            `pages: page ${lastPage} is outside the document, which has ${documentPageCount} ${documentPageCount === 1 ? 'page' : 'pages'}`,
        );
    }
}
