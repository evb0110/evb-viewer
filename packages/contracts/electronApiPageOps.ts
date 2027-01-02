import * as v from 'valibot';
import type { FormAction } from '@contracts/engine.generated';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo, TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { IPageMoveRangeSegment, TPageNumber } from '@contracts/pageNumbers';
import { requirePageNumber } from '@contracts/pageNumbers';

export type TPageOpsRotationAngle = 90 | 180 | 270;

export interface IPageOpsCompactSelection {
    pageCount: number;
    ranges: IPageMoveRangeSegment[];
}

export type TPageOpsPageSelection = number[] | IPageOpsCompactSelection;

export interface IPageOpsMetadataSnapshot {
    /** Omitted until the viewer has read the document's page labels. */
    readonly pageLabels?: readonly string[] | null;
    /** Compact page-label source of truth, including when pageLabels is null. */
    readonly pageLabelRanges?: readonly IPdfPageLabelRange[];
    /** Omitted until the viewer has read the document's outline tree. */
    readonly bookmarks?: readonly IPdfBookmarkEntry[];
    readonly untitledBookmarkLabel: string;
}

export interface IPageOpsMutationOptions {
    expectedDocumentRevisionToken?: TDocumentRevisionToken | null;
    metadataSnapshot?: IPageOpsMetadataSnapshot;
}

export type TPageIdentityDeltaPage = { insertedId: string } | { fromPageNumber: number };

export interface IPageIdentityRangeRetain {
    kind: 'retain';
    fromPageNumber: number;
    toPageNumber: number;
    count: number;
}

export interface IPageIdentityRangeMove {
    kind: 'move';
    fromPageNumber: number;
    toPageNumber: number;
    count: number;
}

export type IPageIdentityRangeMapping = IPageIdentityRangeRetain | IPageIdentityRangeMove;

export interface IPageIdentityRangeInsert {
    kind: 'insert';
    toPageNumber: number;
    count: number;
    identitySeed: string;
    insertedIds?: string[];
}

export interface IPageIdentityRangeDelete {
    kind: 'delete';
    fromPageNumber: number;
    count: number;
}

export interface IPageIdentityRangeTouch {
    kind: 'touch';
    toPageNumber: number;
    count: number;
    reason: 'rotate' | 'crop' | 'remove-crop';
}

export type TPageIdentityRangeOperation =
    IPageIdentityRangeMapping | IPageIdentityRangeInsert | IPageIdentityRangeDelete | IPageIdentityRangeTouch;

export interface IPageIdentityDelta {
    previousPageCount: number;
    pages?: TPageIdentityDeltaPage[];
    nextPageCount?: number;
    ranges?: TPageIdentityRangeOperation[];
}

export const PAGE_OPS_FORM_ACTION_KEYS = {
    calculation: 'pageOps.calculationDisabled',
    formatting: 'pageOps.formattingDisabled',
    validation: 'pageOps.validationDisabled',
    submit: 'pageOps.submitDisabled',
    reset: 'pageOps.resetDisabled',
    button: 'pageOps.buttonDisabled',
    signature: 'pageOps.signatureRemoved',
    xfa: 'pageOps.xfaRemoved',
    script: 'pageOps.scriptDisabled',
    visibility: 'pageOps.visibilityDisabled',
    keystroke: 'pageOps.keystrokeDisabled',
    import: 'pageOps.importDisabled',
    field: 'pageOps.fieldDetached',
    tags: 'pageOps.tagsRemoved',
} as const satisfies Readonly<Record<FormAction, string>>;
export type TPageOpsLossKey = (typeof PAGE_OPS_FORM_ACTION_KEYS)[FormAction] | 'pageOps.rewrittenSignatures' | 'pageOps.attachmentsDamaged';

const DOCUMENT_LOSSES_SCHEMA = v.object({
    damagedAttachments: v.nullish(v.array(v.number())),
    disabledActions: v.nullish(v.array(v.object({ input: v.optional(v.number()), action: v.string() }))),
});
const FORM_ACTION_KEY_MAP = new Map<string, TPageOpsLossKey>(Object.entries(PAGE_OPS_FORM_ACTION_KEYS));

export function readDocumentLosses(
    report: unknown,
    options?: { newFile?: boolean },
): { readonly losses?: readonly TPageOpsLossKey[]; readonly primarySignatureRemoved: boolean } {
    const parsed = v.safeParse(DOCUMENT_LOSSES_SCHEMA, report);
    if (!parsed.success) {
        return { primarySignatureRemoved: false };
    }
    const keys = new Set<TPageOpsLossKey>(parsed.output.damagedAttachments?.length ? ['pageOps.attachmentsDamaged'] : []);
    let primarySignatureRemoved = false;
    for (const { input, action } of parsed.output.disabledActions ?? []) {
        if (input === 0 && action === 'signature') {
            primarySignatureRemoved = true;
        }
        const key = options?.newFile && action === 'signature' ? 'pageOps.rewrittenSignatures' : FORM_ACTION_KEY_MAP.get(action);
        if (key) {
            keys.add(key);
        }
    }
    return { ...(keys.size > 0 ? { losses: [...keys] } : {}), primarySignatureRemoved };
}

/** A page operation either commits a revision of the working copy or is canceled. */
export type IPageOpsResult =
    | {
          success: true;
          pageCount?: number;
          documentRevision: IDocumentRevisionInfo;
          pageIdentityDelta?: IPageIdentityDelta;
          readonly losses?: readonly TPageOpsLossKey[];
      }
    | {
          success: false;
          canceled: true;
      };

export type IPageOpsCommittedResult = Extract<IPageOpsResult, { success: true }>;

export interface IPageOpsCancelActiveResult {
    canceled: number;
    committing: number;
}

export interface IPageOpsExtractResult {
    success: boolean;
    canceled?: boolean;
    destPath?: TDocumentRef;
    readonly losses?: readonly TPageOpsLossKey[];
}

export function getPageIdentityDeltaNextPageCount(delta: IPageIdentityDelta) {
    return delta.nextPageCount ?? delta.pages?.length;
}

/** Reverses surviving page identity without expanding compact page ranges. */
export function invertPageIdentityDelta(delta: IPageIdentityDelta): IPageIdentityDelta {
    const ranges: IPageIdentityRangeMapping[] =
        delta.pages !== undefined
            ? delta.pages.flatMap((page, index) =>
                  'fromPageNumber' in page
                      ? [
                            {
                                kind: 'move' as const,
                                fromPageNumber: requirePageNumber(index + 1),
                                toPageNumber: page.fromPageNumber,
                                count: 1,
                            },
                        ]
                      : [],
              )
            : (delta.ranges ?? []).flatMap((range) =>
                  range.kind === 'retain' || range.kind === 'move'
                      ? [
                            {
                                kind: range.kind,
                                fromPageNumber: range.toPageNumber,
                                toPageNumber: range.fromPageNumber,
                                count: range.count,
                            },
                        ]
                      : [],
              );
    return {
        previousPageCount: getPageIdentityDeltaNextPageCount(delta) ?? 0,
        nextPageCount: delta.previousPageCount,
        ranges,
    };
}

export function mapPageNumberThroughPageIdentityDelta(delta: IPageIdentityDelta, pageNumber: TPageNumber) {
    if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
        return null;
    }
    if (delta.pages !== undefined) {
        const nextPageIndex = delta.pages.findIndex((page) => 'fromPageNumber' in page && page.fromPageNumber === pageNumber);
        return nextPageIndex < 0 ? null : requirePageNumber(nextPageIndex + 1);
    }
    for (const range of delta.ranges ?? []) {
        if (
            (range.kind === 'retain' || range.kind === 'move') &&
            pageNumber >= range.fromPageNumber &&
            pageNumber < range.fromPageNumber + range.count
        ) {
            return requirePageNumber(range.toPageNumber + pageNumber - range.fromPageNumber);
        }
    }
    return null;
}

/**
 * Maps pages through `delta` after resolving it once: an index of its pages,
 * or its retain and move ranges sorted for binary search. Mapping each of
 * thousands of bookmarks page by page through a fragmented delta was
 * quadratic. Overlapping source ranges, which no page operation produces,
 * keep the first match by scanning as the single-page mapping does.
 */
export function createPageIdentityDeltaPageMapper(delta: IPageIdentityDelta): (pageNumber: TPageNumber) => TPageNumber | null {
    const isPageNumber = (pageNumber: number) => Number.isSafeInteger(pageNumber) && pageNumber >= 1;
    if (delta.pages !== undefined) {
        const nextPageNumbers = new Map<number, number>();
        delta.pages.forEach((page, index) => {
            if ('fromPageNumber' in page && !nextPageNumbers.has(page.fromPageNumber)) {
                nextPageNumbers.set(page.fromPageNumber, index + 1);
            }
        });
        return (pageNumber) => {
            const nextPageNumber = isPageNumber(pageNumber) ? nextPageNumbers.get(pageNumber) : undefined;
            return nextPageNumber === undefined ? null : requirePageNumber(nextPageNumber);
        };
    }
    const mappings = (delta.ranges ?? [])
        .filter((range) => range.kind === 'retain' || range.kind === 'move')
        .sort((left, right) => left.fromPageNumber - right.fromPageNumber);
    const overlapping = mappings.some((range, index) => {
        const previous = mappings[index - 1];
        return previous !== undefined && range.fromPageNumber < previous.fromPageNumber + previous.count;
    });
    if (overlapping) {
        return (pageNumber) => mapPageNumberThroughPageIdentityDelta(delta, pageNumber);
    }
    return (pageNumber) => {
        if (!isPageNumber(pageNumber)) {
            return null;
        }
        let low = 0;
        let high = mappings.length;
        while (low < high) {
            const middle = (low + high) >>> 1;
            if ((mappings[middle]?.fromPageNumber ?? Infinity) <= pageNumber) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        const range = mappings[low - 1];
        return range && pageNumber < range.fromPageNumber + range.count
            ? requirePageNumber(range.toPageNumber + pageNumber - range.fromPageNumber)
            : null;
    };
}
