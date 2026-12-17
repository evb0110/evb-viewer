import { DEFAULT_DJVU_SOURCE_DPI } from '@contracts/djvuConversionPolicy';
import { resolveHostTimeoutScale } from '@contracts/hostResourceProfile';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { buildDjvuPageComponentMap, normalizeDjvuOutlineTree } from '@djvu-core/djvuOutline';
import { readDjvuDocInfo, readDjvuMetadata, readDjvuOutline, resolveDjvuIndirectComponents } from '@electron/features/djvu/main/djvuRead';
import { getCachedDjvuHasText } from '@electron/features/djvu/main/getCachedDjvuHasText';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import { isAbortError } from '@electron/utils/abort';
import { createLogger } from '@electron/utils/createLogger';

const logger = createLogger('djvu-metadata');
export const DJVU_METADATA_TIMEOUT_MS = 20_000;

function readHostTotalRamBytes(): number {
    try {
        return getHostResourceProfileSnapshot().totalRamBytes ?? 0;
    } catch {
        return 0;
    }
}

export function resolveDjvuMetadataTimeoutMs(totalRamBytes = readHostTotalRamBytes()): number {
    return DJVU_METADATA_TIMEOUT_MS * resolveHostTimeoutScale(totalRamBytes);
}

interface IDjvuMetadataOptions {
    signal?: AbortSignal;
}

export async function getDjvuPageCount(filePath: string, options: IDjvuMetadataOptions = {}) {
    const info = await readDjvuDocInfo(filePath, {
        ...(options.signal ? { signal: options.signal } : {}),
        timeoutMs: resolveDjvuMetadataTimeoutMs(),
    });
    if (!Number.isSafeInteger(info.pageCount) || info.pageCount <= 0) {
        throw new Error(`Invalid DjVu page count: ${info.pageCount}`);
    }
    return info.pageCount;
}

export async function getDjvuOutlineBookmarks(filePath: string, options: IDjvuMetadataOptions = {}): Promise<IPdfBookmarkEntry[]> {
    const outline = await readDjvuOutline(filePath, {
        ...(options.signal ? { signal: options.signal } : {}),
        timeoutMs: resolveDjvuMetadataTimeoutMs(),
    });
    if (outline.raw.length === 0) {
        return [];
    }
    const pageComponents = new Map<string, number>(Object.entries(outline.pageComponents));
    return normalizeDjvuOutlineTree(outline.raw, pageComponents, outline.pageCount);
}

export async function getDjvuPageComponentMap(filePath: string, options: IDjvuMetadataOptions = {}) {
    const info = await readDjvuDocInfo(filePath, {
        ...(options.signal ? { signal: options.signal } : {}),
        timeoutMs: resolveDjvuMetadataTimeoutMs(),
    });
    return buildDjvuPageComponentMap(info.files);
}

export async function getDjvuMetadata(filePath: string, options: IDjvuMetadataOptions = {}): Promise<Record<string, string>> {
    try {
        return await readDjvuMetadata(filePath, {
            ...(options.signal ? { signal: options.signal } : {}),
            timeoutMs: resolveDjvuMetadataTimeoutMs(),
        });
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        logger.debug('Failed to read DjVu metadata', { filePath, error: String(error) });
        return {};
    }
}

/**
 * The files an indirect document's pages and shared dictionaries live in, or
 * none for a bundled or single-page document, whose one file holds them all.
 */
export function getDjvuIndirectComponents(filePath: string, options: IDjvuMetadataOptions = {}) {
    return resolveDjvuIndirectComponents(filePath, {
        ...(options.signal ? { signal: options.signal } : {}),
        timeoutMs: resolveDjvuMetadataTimeoutMs(),
    });
}

export async function getDjvuResolution(filePath: string, options: IDjvuMetadataOptions = {}) {
    try {
        const info = await readDjvuDocInfo(filePath, {
            ...(options.signal ? { signal: options.signal } : {}),
            timeoutMs: resolveDjvuMetadataTimeoutMs(),
        });
        return Number.isSafeInteger(info.sourceDpi) && info.sourceDpi > 0 ? info.sourceDpi : DEFAULT_DJVU_SOURCE_DPI;
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        logger.debug('Failed to read DjVu resolution', { filePath, error: String(error) });
        return DEFAULT_DJVU_SOURCE_DPI;
    }
}

export async function getDjvuHasText(filePath: string, options: IDjvuMetadataOptions = {}) {
    try {
        return await getCachedDjvuHasText(filePath, options.signal);
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        logger.debug('Failed to detect DjVu text layer', { filePath, error: String(error) });
        return false;
    }
}
