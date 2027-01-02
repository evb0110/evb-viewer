import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { TPdfViewRotation } from '@contracts/shared';
import type { IPdfDocument } from '@app/types/pdfDocument';
import { clamp } from 'es-toolkit/math';
import { parsePageIndex } from '@contracts/pageNumbers';
import type {
    IBookmarkItem,
    IBookmarkLocation,
    IBookmarkStyleSummary,
    TBookmarkStyleFlagState,
    TCreateBookmarkId,
} from '@app/types/pdfOutline';
import { BrowserLogger } from '@app/utils/browserLogger';
import { resolvePdfPageViewportRotation } from '@app/utils/pdfViewRotation';
import { isRecord } from '@contracts/runtimeGuards';

interface IRefProxy {
    num: number;
    gen: number;
}

const OUTLINE_LOG_SECTION = 'pdfOutline';
const MAX_OUTLINE_DEPTH = 256;

export interface IBookmarkDestinationTarget {
    page: number;
    pageXRatio?: number | null | undefined;
    pageYRatio?: number | null | undefined;
    centerX?: boolean | undefined;
}

function isRefProxy(value: unknown): value is IRefProxy {
    return isRecord(value) && typeof value.num === 'number' && typeof value.gen === 'number';
}

function normalizeDestinationPageIndex(rawPageRef: number, numPages: number) {
    const maybeIndex = Math.trunc(rawPageRef);
    if (maybeIndex >= 0 && maybeIndex < numPages) {
        return maybeIndex;
    }
    if (maybeIndex > 0 && maybeIndex <= numPages) {
        return maybeIndex - 1;
    }
    return null;
}

function normalizeDestinationKind(value: string) {
    return value.startsWith('/') ? value.slice(1) : value;
}

function getDestinationKind(destinationArray: unknown[]) {
    const rawKind = destinationArray[1];
    if (typeof rawKind === 'string') {
        return normalizeDestinationKind(rawKind);
    }
    if (isRecord(rawKind)) {
        const name = typeof rawKind.name === 'string' ? rawKind.name : null;
        return name ? normalizeDestinationKind(name) : null;
    }
    return null;
}

function getFiniteDestinationNumber(value: unknown) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function getDestinationTopValue(destinationArray: unknown[], destinationKind: string | null) {
    switch (destinationKind) {
        case 'XYZ':
            return getFiniteDestinationNumber(destinationArray[3]);
        case 'FitH':
        case 'FitBH':
            return getFiniteDestinationNumber(destinationArray[2]);
        case 'FitR':
            return getFiniteDestinationNumber(destinationArray[5]);
        case null:
        default:
            return null;
    }
}

const POSITIONED_DESTINATION_KINDS = new Set(['XYZ', 'Fit', 'FitB', 'FitH', 'FitBH', 'FitV', 'FitBV', 'FitR']);

async function resolveDestinationPagePosition(
    pdfDocument: IPdfDocument,
    page: number,
    destinationArray: unknown[],
    signal?: AbortSignal,
    viewRotation: TPdfViewRotation = 0,
) {
    throwIfAborted(signal);
    const destinationKind = getDestinationKind(destinationArray);
    if (!destinationKind || !POSITIONED_DESTINATION_KINDS.has(destinationKind)) {
        return null;
    }
    if (destinationKind === 'Fit' || destinationKind === 'FitB') {
        return { pageXRatio: null, pageYRatio: 0 };
    }
    const destinationTop = getDestinationTopValue(destinationArray, destinationKind);
    const left =
        destinationKind === 'XYZ' || destinationKind === 'FitR' || destinationKind === 'FitV' || destinationKind === 'FitBV'
            ? getFiniteDestinationNumber(destinationArray[2])
            : null;
    const right = destinationKind === 'FitR' ? getFiniteDestinationNumber(destinationArray[4]) : null;
    const bottom = destinationKind === 'FitR' ? getFiniteDestinationNumber(destinationArray[3]) : null;
    if ((left === null && destinationTop === null) || (destinationKind === 'FitR' && (right === null || bottom === null))) {
        return null;
    }
    try {
        const pdfPage = await pdfDocument.getPage(page);
        throwIfAborted(signal);
        const viewport = pdfPage.getViewport({ scale: 1, rotation: resolvePdfPageViewportRotation(pdfPage.rotate, viewRotation) });
        // Each displayed axis depends on only one PDF axis even on a quarter turn.
        const [a, b, c, d] = viewport.transform;
        const hasX = (a !== 0 && left !== null) || (c !== 0 && destinationTop !== null);
        const hasY = (b !== 0 && left !== null) || (d !== 0 && destinationTop !== null);
        if (!hasX && !hasY) {
            return null;
        }
        const point = viewport.convertToViewportPoint(left ?? 0, destinationTop ?? 0);
        const farPoint = destinationKind === 'FitR' ? viewport.convertToViewportPoint(right!, bottom!) : null;
        const ratio = (value: number | undefined, size: number) =>
            typeof value === 'number' && Number.isFinite(value) && Number.isFinite(size) && size > 0 ? clamp(value / size, 0, 1) : null;
        const pageXRatio = hasX ? ratio(farPoint ? ((point[0] ?? 0) + (farPoint[0] ?? 0)) / 2 : point[0], viewport.width) : null;
        const pageYRatio = hasY ? ratio(farPoint ? Math.min(point[1] ?? 0, farPoint[1] ?? 0) : point[1], viewport.height) : null;
        return pageXRatio === null && pageYRatio === null ? null : { pageXRatio, pageYRatio, ...(farPoint ? { centerX: true } : {}) };
    } catch (error) {
        if (signal?.aborted) {
            throwIfAborted(signal);
        }
        BrowserLogger.debug(OUTLINE_LOG_SECTION, 'Failed to resolve bookmark destination position', { page, error });
        return null;
    }
}

async function resolveDestinationArray(
    pdfDocument: IPdfDocument,
    dest: IBookmarkItem['dest'],
    destinationCache?: Map<string, unknown[] | null>,
    signal?: AbortSignal,
): Promise<unknown[] | null> {
    throwIfAborted(signal);
    if (!dest) {
        return null;
    }
    if (Array.isArray(dest)) {
        return dest;
    }
    if (typeof dest !== 'string') {
        return null;
    }

    if (destinationCache?.has(dest)) {
        return destinationCache.get(dest) ?? null;
    }

    try {
        const resolved = await pdfDocument.getDestination(dest);
        throwIfAborted(signal);
        destinationCache?.set(dest, resolved);
        return resolved;
    } catch (error) {
        if (signal?.aborted) {
            throwIfAborted(signal);
        }
        BrowserLogger.debug(OUTLINE_LOG_SECTION, 'Failed to resolve named destination', { dest, error });
        destinationCache?.set(dest, null);
        return null;
    }
}

async function resolvePageIndexFromDestinationArray(
    pdfDocument: IPdfDocument,
    destinationArray: unknown[],
    refIndexCache?: Map<string, number | null>,
    signal?: AbortSignal,
) {
    throwIfAborted(signal);
    if (destinationArray.length === 0) {
        return null;
    }

    const pageRef = destinationArray[0];

    if (typeof pageRef === 'number' && Number.isFinite(pageRef)) {
        return normalizeDestinationPageIndex(pageRef, pdfDocument.numPages);
    }

    if (!isRefProxy(pageRef)) {
        return null;
    }

    const refKey = `${pageRef.num}:${pageRef.gen}`;
    if (refIndexCache?.has(refKey)) {
        return refIndexCache.get(refKey) ?? null;
    }

    try {
        const pageIndex = await pdfDocument.getPageIndex(pageRef);
        throwIfAborted(signal);
        refIndexCache?.set(refKey, pageIndex);
        return pageIndex;
    } catch (error) {
        if (signal?.aborted) {
            throwIfAborted(signal);
        }
        BrowserLogger.debug(OUTLINE_LOG_SECTION, 'Failed to resolve page index by reference', { refKey, error });
        refIndexCache?.set(refKey, null);
        return null;
    }
}

export interface IResolvedBookmarkPageTarget {
    pageIndex: number;
    pageYRatio: number | null;
}

/**
 * Resolves the page and vertical anchor of each lazily loaded bookmark. An
 * item that already has its page keeps it and its recorded ratio.
 */
export async function resolveBookmarkPageTargets(
    pdfDocument: IPdfDocument | null,
    items: IBookmarkItem[],
    destinationCache: Map<string, unknown[] | null>,
    refIndexCache: Map<string, number | null>,
    signal?: AbortSignal,
) {
    const targets = new Map<IBookmarkItem, IResolvedBookmarkPageTarget | null>();
    for (const item of items) {
        const target =
            item.pageIndex !== null && item.pageIndex !== undefined
                ? {
                      pageIndex: item.pageIndex,
                      pageYRatio: item.pageYRatio ?? null,
                  }
                : pdfDocument && item.dest
                  ? await resolveDestinationTarget(pdfDocument, item.dest, destinationCache, refIndexCache, signal)
                  : null;
        if (signal?.aborted) {
            return null;
        }
        targets.set(item, target);
    }
    return targets;
}

async function resolveDestinationTarget(
    pdfDocument: IPdfDocument,
    dest: IBookmarkItem['dest'],
    destinationCache: Map<string, unknown[] | null>,
    refIndexCache: Map<string, number | null>,
    signal?: AbortSignal,
) {
    if (!dest) {
        return null;
    }

    const destinationArray = await resolveDestinationArray(pdfDocument, dest, destinationCache, signal);
    if (!destinationArray || destinationArray.length === 0) {
        return null;
    }

    const pageIndex = await resolvePageIndexFromDestinationArray(pdfDocument, destinationArray, refIndexCache, signal);
    if (pageIndex === null) {
        return null;
    }

    const position = await resolveDestinationPagePosition(pdfDocument, pageIndex + 1, destinationArray, signal);
    return {
        pageIndex,
        pageYRatio: position?.pageYRatio ?? null,
    };
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw new DOMException('PDF outline destination resolution was cancelled', 'AbortError');
    }
}

export function buildOutlineFromBookmarkEntries(entries: readonly IPdfBookmarkEntry[], createId: TCreateBookmarkId) {
    const root: IBookmarkItem[] = [];
    const stack: Array<{
        entry: IPdfBookmarkEntry;
        target: IBookmarkItem[];
        parentId: string | null;
        depth: number;
    }> = [];
    let skippedOverDepth = false;
    // Pushed last first, so that the stack pops entries in reading order.
    const pushEntries = (items: readonly IPdfBookmarkEntry[], target: IBookmarkItem[], parentId: string | null, depth: number) => {
        for (const entry of [...items].reverse()) {
            stack.push({
                entry,
                target,
                parentId,
                depth,
            });
        }
    };
    pushEntries(entries, root, null, 1);

    while (stack.length > 0) {
        const frame = stack.pop();
        if (!frame) {
            break;
        }
        const children: IBookmarkItem[] = [];
        const pageIndex =
            typeof frame.entry.pageIndex === 'number' && Number.isFinite(frame.entry.pageIndex)
                ? parsePageIndex(Math.max(0, Math.trunc(frame.entry.pageIndex)))
                : null;
        const dest = frame.entry.originalDestination
            ? [
                  frame.entry.originalDestination.sourceTarget,
                  { name: frame.entry.originalDestination.kind },
                  ...frame.entry.originalDestination.coordinates,
              ]
            : frame.entry.namedDest;
        const id = createId({
            parentId: frame.parentId,
            title: frame.entry.title,
            pageIndex,
            dest,
        });
        frame.target.push({
            title: frame.entry.title,
            dest,
            id,
            pageIndex,
            ...(typeof frame.entry.pageYRatio === 'number' && Number.isFinite(frame.entry.pageYRatio)
                ? { pageYRatio: clamp(frame.entry.pageYRatio, 0, 1) }
                : {}),
            ...(frame.entry.originalAction ? { originalAction: frame.entry.originalAction } : {}),
            ...(frame.entry.originalNamedDest === undefined ? {} : { originalNamedDest: frame.entry.originalNamedDest }),
            bold: frame.entry.bold === true,
            italic: frame.entry.italic === true,
            color: normalizeBookmarkColor(frame.entry.color),
            items: children,
        });

        if (!frame.entry.items.length) {
            continue;
        }
        if (frame.depth >= MAX_OUTLINE_DEPTH) {
            skippedOverDepth = true;
            continue;
        }
        pushEntries(frame.entry.items, children, id, frame.depth + 1);
    }

    if (skippedOverDepth) {
        BrowserLogger.warn(OUTLINE_LOG_SECTION, 'Skipped pending PDF bookmark items beyond the supported nesting depth', {
            maxDepth: MAX_OUTLINE_DEPTH,
        });
    }

    return root;
}

export async function resolveBookmarkDestinationTarget(
    pdfDocument: IPdfDocument,
    dest: string | unknown[] | null,
    signal?: AbortSignal,
    viewRotation: TPdfViewRotation = 0,
): Promise<IBookmarkDestinationTarget | null> {
    throwIfAborted(signal);
    if (!dest) {
        return null;
    }

    const destinationArray = await resolveDestinationArray(pdfDocument, dest, undefined, signal);

    if (!destinationArray || destinationArray.length === 0) {
        return null;
    }

    const zeroBasedIndex = await resolvePageIndexFromDestinationArray(pdfDocument, destinationArray, undefined, signal);
    if (zeroBasedIndex === null) {
        return null;
    }

    const page = zeroBasedIndex + 1;
    const position = await resolveDestinationPagePosition(pdfDocument, page, destinationArray, signal, viewRotation);
    return {
        page,
        ...(position?.pageXRatio == null ? {} : { pageXRatio: position.pageXRatio }),
        ...(position?.pageYRatio == null ? {} : { pageYRatio: position.pageYRatio }),
        ...(position?.centerX ? { centerX: true } : {}),
    };
}

export function findBookmarkLocation(items: IBookmarkItem[], id: string, parent: IBookmarkItem | null = null): IBookmarkLocation | null {
    for (const [index, item] of items.entries()) {
        if (item.id === id) {
            return {
                parent,
                list: items,
                index,
                item,
            };
        }

        const child = findBookmarkLocation(item.items, id, item);
        if (child) {
            return child;
        }
    }

    return null;
}

export function findBookmarkById(items: IBookmarkItem[], id: string): IBookmarkItem | null {
    for (const item of items) {
        if (item.id === id) {
            return item;
        }
        const child = findBookmarkById(item.items, id);
        if (child) {
            return child;
        }
    }

    return null;
}

export function collectBookmarkIds(item: IBookmarkItem, ids: Set<string>) {
    ids.add(item.id);
    for (const child of item.items) {
        collectBookmarkIds(child, ids);
    }
}

export function flattenBookmarks(items: IBookmarkItem[]) {
    const flattened: IBookmarkItem[] = [];

    const pending = [...items].reverse();
    while (pending.length > 0) {
        const item = pending.pop();
        if (!item) {
            continue;
        }
        flattened.push(item);
        pending.push(...item.items.toReversed());
    }

    return flattened;
}

/**
 * Returns the zero-based deepest item level without recursing through the
 * outline. Native bookmark mutations accept at most 64 item levels, so the
 * UI can refuse an over-depth tree before a save request is built.
 */
export function resolveMaxBookmarkDepth(items: IBookmarkItem[]) {
    let maxDepth = -1;
    const pending: Array<{
        depth: number;
        items: IBookmarkItem[];
    }> = [
        {
            depth: 0,
            items,
        },
    ];
    while (pending.length > 0) {
        const frame = pending.pop();
        if (!frame) {
            continue;
        }
        for (const item of frame.items) {
            maxDepth = Math.max(maxDepth, frame.depth);
            if (item.items.length > 0) {
                pending.push({
                    depth: frame.depth + 1,
                    items: item.items,
                });
            }
        }
    }
    return maxDepth;
}

/**
 * Depth of every entry of a pre-order flattened outline, keyed by identity.
 * A parent always precedes its children in that order, so one pass is enough.
 */
function resolveFlattenedBookmarkDepths(flatBookmarks: readonly IBookmarkItem[]) {
    const depths = new Map<IBookmarkItem, number>();

    for (const item of flatBookmarks) {
        const depth = depths.get(item) ?? 0;
        depths.set(item, depth);
        for (const child of item.items) {
            depths.set(child, depth + 1);
        }
    }

    return depths;
}

export interface IBookmarkPageIndex {
    readonly itemsById: ReadonlyMap<
        string,
        {
            readonly item: IBookmarkItem;
            readonly pageIndex: number | null;
        }
    >;
    readonly sortedPages: readonly number[];
    readonly winnerByPage: ReadonlyMap<number, IBookmarkItem>;
}

/**
 * Builds a per-outline-revision page index for O(1) same-page lookup and
 * O(log K) nearest-preceding-page passive bookmark following, preserving exact
 * hierarchy depth precedence and same-page tie-breaking.
 */
export function createBookmarkPageIndex(
    flatBookmarks: readonly IBookmarkItem[],
    getPageIndex: (item: IBookmarkItem) => number | null = (item) => item.pageIndex,
): IBookmarkPageIndex {
    const depths = resolveFlattenedBookmarkDepths(flatBookmarks);
    const itemsById = new Map<string, { readonly item: IBookmarkItem; readonly pageIndex: number | null }>();
    const winnerRecordByPage = new Map<number, { item: IBookmarkItem; depth: number }>();

    for (const item of flatBookmarks) {
        const rawPageIndex = getPageIndex(item);
        const itemPageIndex = typeof rawPageIndex === 'number' && Number.isFinite(rawPageIndex) ? rawPageIndex : null;
        if (!itemsById.has(item.id)) {
            itemsById.set(item.id, {
                item,
                pageIndex: itemPageIndex,
            });
        }
        if (itemPageIndex === null) {
            continue;
        }
        const depth = depths.get(item) ?? 0;
        const existing = winnerRecordByPage.get(itemPageIndex);
        // Nearest preceding page wins; later equal-page candidates win unless
        // a child inherits the page of the parent that names the section.
        if (!existing || depth <= existing.depth) {
            winnerRecordByPage.set(itemPageIndex, {
                item,
                depth,
            });
        }
    }

    const sortedPages = Array.from(winnerRecordByPage.keys()).sort((left, right) => left - right);
    const winnerByPage = new Map<number, IBookmarkItem>();
    for (const [pageIndex, record] of winnerRecordByPage) {
        winnerByPage.set(pageIndex, record.item);
    }

    return {
        itemsById,
        sortedPages,
        winnerByPage,
    };
}

export function resolveActiveBookmarkFromPageIndex(
    index: IBookmarkPageIndex,
    currentPage: number,
    currentActiveItemId: string | null,
): IBookmarkItem | null {
    const pageIndex = Math.max(0, (Number.isFinite(currentPage) ? currentPage : 1) - 1);
    if (currentActiveItemId) {
        const currentActive = index.itemsById.get(currentActiveItemId);
        if (currentActive && currentActive.pageIndex === pageIndex) {
            return currentActive.item;
        }
    }

    const { sortedPages, winnerByPage } = index;
    if (sortedPages.length === 0) {
        return null;
    }

    let low = 0;
    let high = sortedPages.length - 1;
    let matchIndex = -1;
    while (low <= high) {
        const mid = (low + high) >>> 1;
        const candidate = sortedPages[mid]!;
        if (candidate <= pageIndex) {
            matchIndex = mid;
            low = mid + 1;
        } else {
            high = mid - 1;
        }
    }
    if (matchIndex < 0) {
        return null;
    }
    return winnerByPage.get(sortedPages[matchIndex]!) ?? null;
}

/**
 * Black is the PDF outline default (ISO 32000-1 table 153 gives `/C` a default
 * of `[0 0 0]`). Normalize it to `null` so the bookmark follows the theme
 * text color even in dark mode.
 */
const DEFAULT_BOOKMARK_COLOR = '#000000';

export function normalizeBookmarkColor(color: string | null | undefined) {
    const normalized = normalizeExplicitBookmarkColor(color);
    return normalized === DEFAULT_BOOKMARK_COLOR ? null : normalized;
}

function normalizeExplicitBookmarkColor(color: string | null | undefined) {
    if (typeof color !== 'string') {
        return null;
    }

    const value = color.trim().toLowerCase();
    const shortHexMatch = /^#([0-9a-f]{3})$/.exec(value);
    if (shortHexMatch) {
        const triple = shortHexMatch[1];
        if (!triple) {
            return null;
        }
        const r = triple.charAt(0);
        const g = triple.charAt(1);
        const b = triple.charAt(2);
        return `#${r}${r}${g}${g}${b}${b}`;
    }

    return /^#[0-9a-f]{6}$/.test(value) ? value : null;
}

function summarizeBookmarkFlag(items: readonly IBookmarkItem[], flag: 'bold' | 'italic'): TBookmarkStyleFlagState {
    const onCount = items.filter((item) => item[flag]).length;
    if (onCount === 0) {
        return 'off';
    }
    return onCount === items.length ? 'on' : 'mixed';
}

/**
 * The style state a context menu shows for its targets. Every flag reports
 * `mixed` when the targets disagree, so a multi-selection never pretends to
 * have one style it does not share.
 */
export function summarizeBookmarkStyles(items: readonly IBookmarkItem[]): IBookmarkStyleSummary {
    const firstColor = normalizeBookmarkColor(items[0]?.color);
    const colorMixed = items.some((item) => normalizeBookmarkColor(item.color) !== firstColor);
    return {
        targetCount: items.length,
        bold: summarizeBookmarkFlag(items, 'bold'),
        italic: summarizeBookmarkFlag(items, 'italic'),
        color: colorMixed ? null : firstColor,
        colorMixed,
    };
}
