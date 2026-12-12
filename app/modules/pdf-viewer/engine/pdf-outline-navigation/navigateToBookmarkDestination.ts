import type { IPdfBookmarkAction } from '@contracts/pdfBookmarkEntry';
import { normalizeAllowedExternalUrl } from '@contracts/externalUrl';
import { isRecord } from '@contracts/runtimeGuards';
import type { IBookmarkItem, TBookmarkExternalAction } from '@app/types/pdfOutline';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/engine/pdf-outline-navigation/scrollToPageOptions';
import { createPdfPageNavigationRequest } from '@app/modules/pdf-viewer/engine/pdf-outline-navigation/createPdfPageNavigationRequest';

interface INavigateToBookmarkDestinationOptions {
    item: IBookmarkItem;
    emitGoToPage: (page: number, options?: IScrollToPageOptions) => void;
    /** Only real click or keyboard activation may open an external URI bookmark. */
    isUserActivation?: boolean;
    openExternalUrl?: (url: string) => void;
}

const utf8FatalDecoder = new TextDecoder('utf-8', { fatal: true });
const latin1Decoder = new TextDecoder('latin1');
const utf16BeDecoder = new TextDecoder('utf-16be');
const utf16LeDecoder = new TextDecoder('utf-16le');

function findActionDictEntry(entries: ReadonlyArray<readonly [string, unknown]>, key: string): unknown {
    for (const [entryKey, value] of entries) {
        if (entryKey === key) {
            return value;
        }
    }
    return undefined;
}

function readActionDictEntries(value: unknown): ReadonlyArray<readonly [string, unknown]> | null {
    if (!isRecord(value) || !Array.isArray(value.dict)) {
        return null;
    }
    const entries: Array<readonly [string, unknown]> = [];
    for (const entry of value.dict) {
        if (!Array.isArray(entry) || entry.length !== 2 || typeof entry[0] !== 'string') {
            return null;
        }
        entries.push([entry[0], entry[1]]);
    }
    return entries;
}

function readActionName(value: unknown): string | null {
    return isRecord(value) && typeof value.name === 'string' ? value.name : null;
}

function readActionString(value: unknown): string | null {
    if (!isRecord(value)) {
        return null;
    }
    const rawBytes = Array.isArray(value.literal) ? value.literal : Array.isArray(value.hex) ? value.hex : null;
    if (!rawBytes) {
        return null;
    }
    const bytes = new Uint8Array(rawBytes.length);
    for (let index = 0; index < rawBytes.length; index += 1) {
        const byte = rawBytes[index];
        if (typeof byte !== 'number' || !Number.isInteger(byte) || byte < 0 || byte > 255) {
            return null;
        }
        bytes[index] = byte;
    }
    if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) {
        return utf16BeDecoder.decode(bytes.subarray(2));
    }
    if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) {
        return utf16LeDecoder.decode(bytes.subarray(2));
    }
    try {
        return utf8FatalDecoder.decode(bytes);
    } catch {
        return latin1Decoder.decode(bytes);
    }
}

function readFileSpecificationTarget(value: unknown): string | null {
    const direct = readActionString(value)?.trim();
    if (direct) {
        return direct;
    }
    const dict = readActionDictEntries(value);
    if (!dict) {
        return null;
    }
    for (const key of ['UF', 'F', 'Unix', 'DOS', 'Mac']) {
        const candidate = readActionString(findActionDictEntry(dict, key))?.trim();
        if (candidate) {
            return candidate;
        }
    }
    return null;
}

function readLaunchTarget(entries: ReadonlyArray<readonly [string, unknown]>): string | null {
    const direct = readFileSpecificationTarget(findActionDictEntry(entries, 'F'));
    if (direct) {
        return direct;
    }
    for (const key of ['Win', 'Unix', 'Mac']) {
        const platformEntry = findActionDictEntry(entries, key);
        const target = readFileSpecificationTarget(platformEntry);
        if (target) {
            return target;
        }
    }
    return null;
}

/**
 * Classifies a bookmark's preserved PDF action dictionary by its explicit `/S`
 * action subtype. Only `URI` actions validated by `normalizeAllowedExternalUrl`
 * produce an openable external URL; `GoToR` and `Launch` stay inert and only
 * expose their target name for tooltips.
 */
export function resolveBookmarkExternalAction(action: IPdfBookmarkAction | undefined): TBookmarkExternalAction | null {
    if (!action) {
        return null;
    }
    const actionType = readActionName(findActionDictEntry(action.dict, 'S'));
    if (actionType === 'URI') {
        const rawUri = readActionString(findActionDictEntry(action.dict, 'URI'));
        if (!rawUri) {
            return null;
        }
        const normalizedUrl = normalizeAllowedExternalUrl(rawUri);
        if (!normalizedUrl) {
            return null;
        }
        return {
            kind: 'uri',
            url: normalizedUrl,
        };
    }
    if (actionType === 'GoToR') {
        return {
            kind: 'gotor',
            target: readFileSpecificationTarget(findActionDictEntry(action.dict, 'F')),
        };
    }
    if (actionType === 'Launch') {
        return {
            kind: 'launch',
            target: readLaunchTarget(action.dict),
        };
    }
    return null;
}

/**
 * Emits one semantic destination request. Resolution, supersession, mounting,
 * readiness and the single pixel write all belong to ViewportAuthority.
 * External `URI` bookmarks open only on real user activation via the caller's
 * shell binding; `GoToR` and `Launch` stay inert.
 */
export function navigateToBookmarkDestination(options: INavigateToBookmarkDestinationOptions) {
    const pageIndex = options.item.pageIndex;
    const hasFiniteFallback = typeof pageIndex === 'number' && Number.isFinite(pageIndex);
    if (!options.item.dest && !hasFiniteFallback) {
        const externalAction = resolveBookmarkExternalAction(options.item.originalAction);
        if (externalAction?.kind === 'uri' && options.isUserActivation === true) {
            options.openExternalUrl?.(externalAction.url);
        }
        return;
    }
    const fallbackPage = hasFiniteFallback ? pageIndex + 1 : 1;
    // A bookmark without a named destination keeps the vertical position its
    // saved or restored entry records, so its ratio still reaches the page.
    const request = createPdfPageNavigationRequest(fallbackPage, {
        navigationSource: 'bookmark',
        pageYRatio: hasFiniteFallback ? options.item.pageYRatio : null,
    });
    if (options.item.dest) {
        request.target = {
            kind: 'named-dest',
            destination: options.item.dest,
        };
    }
    options.emitGoToPage(fallbackPage, { navigationRequest: request });
}
