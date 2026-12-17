import { open, realpath } from 'node:fs/promises';
import { basename, dirname, resolve } from 'node:path';
import { isIndirectDjvuHeader } from '@djvu-core/djvuSourceLayout';
import { DEFAULT_DJVU_SOURCE_DPI } from '@contracts/djvuConversionPolicy';
import { resolveHostTimeoutScale } from '@contracts/hostResourceProfile';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { buildDjvuPageComponentMap, normalizeDjvuOutlineTree } from '@djvu-core/djvuOutline';
import { runDjvuEngine } from '@electron/features/djvu/main/djvuEnginePool';
import { getCachedDjvuHasText } from '@electron/features/djvu/main/getCachedDjvuHasText';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import {
    isJobBrokerLowMemoryAdmissionError,
    JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
    type IJobBrokerRunContext,
} from '@electron/resources/jobBroker';
import { createLogger } from '@electron/utils/createLogger';
import { isAbortError } from '@electron/utils/abort';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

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
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: (proof: Promise<boolean>) => void;
    maxStdoutBytes?: number;
}

export async function getDjvuPageCount(filePath: string, options: IDjvuMetadataOptions = {}) {
    const info = await runDjvuEngine(
        {
            type: 'getDocInfo',
            djvuPath: filePath,
        },
        {
            ...(options.signal ? { signal: options.signal } : {}),
            ...(options.onTerminationProof ? { onTerminationProof: options.onTerminationProof } : {}),
            ...(options.brokerRun
                ? { brokerRun: options.brokerRun }
                : { memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS }),
            timeoutMs: resolveDjvuMetadataTimeoutMs(),
        },
    );
    if (!Number.isSafeInteger(info.pageCount) || info.pageCount <= 0) {
        throw new Error(`Invalid DjVu page count: ${info.pageCount}`);
    }
    return info.pageCount;
}

export async function getDjvuOutlineBookmarks(filePath: string, options: IDjvuMetadataOptions = {}): Promise<IPdfBookmarkEntry[]> {
    const outline = await runDjvuEngine(
        {
            type: 'getOutline',
            djvuPath: filePath,
        },
        {
            ...(options.signal ? { signal: options.signal } : {}),
            timeoutMs: resolveDjvuMetadataTimeoutMs(),
            memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
        },
    );
    if (outline.raw.length === 0) {
        return [];
    }
    const pageComponents = new Map<string, number>(Object.entries(outline.pageComponents));
    return normalizeDjvuOutlineTree(outline.raw, pageComponents, outline.pageCount);
}

export async function getDjvuPageComponentMap(filePath: string, options: IDjvuMetadataOptions = {}) {
    const info = await runDjvuEngine(
        {
            type: 'getDocInfo',
            djvuPath: filePath,
        },
        {
            ...(options.signal ? { signal: options.signal } : {}),
            timeoutMs: resolveDjvuMetadataTimeoutMs(),
            memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
        },
    );
    return buildDjvuPageComponentMap(info.files);
}

export async function getDjvuMetadata(filePath: string, options: IDjvuMetadataOptions = {}): Promise<Record<string, string>> {
    try {
        return await runDjvuEngine(
            {
                type: 'getMetadata',
                djvuPath: filePath,
            },
            {
                ...(options.signal ? { signal: options.signal } : {}),
                timeoutMs: resolveDjvuMetadataTimeoutMs(),
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
            },
        );
    } catch (error) {
        if (isAbortError(error) || isJobBrokerLowMemoryAdmissionError(error)) {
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
export async function getDjvuIndirectComponents(filePath: string, options: IDjvuMetadataOptions = {}) {
    const header = Buffer.alloc(25);
    const file = await open(filePath, 'r');
    try {
        await file.read(header, 0, header.length, 0);
    } finally {
        await file.close();
    }
    if (!isIndirectDjvuHeader(header)) {
        return [];
    }
    const info = await runDjvuEngine(
        {
            type: 'getDocInfo',
            djvuPath: filePath,
        },
        {
            ...(options.signal ? { signal: options.signal } : {}),
            timeoutMs: resolveDjvuMetadataTimeoutMs(),
            memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
        },
    );
    const ids = new Set(info.files.map((entry) => entry.id || entry.name).filter(Boolean));
    const parent = await realpath(dirname(filePath));
    const components = [];
    for (const id of ids) {
        options.signal?.throwIfAborted();
        if (id !== basename(id) || id === '.' || id === '..') {
            throw new Error('Indirect DjVu names a component outside its folder');
        }
        const path = await realpath(resolve(parent, id));
        if (dirname(path) !== parent) {
            throw new Error('Indirect DjVu component resolves outside its folder');
        }
        components.push({ id, path });
    }
    return components;
}

export async function getDjvuResolution(filePath: string, options: IDjvuMetadataOptions = {}) {
    try {
        const info = await runDjvuEngine(
            {
                type: 'getDocInfo',
                djvuPath: filePath,
            },
            {
                ...(options.signal ? { signal: options.signal } : {}),
                timeoutMs: resolveDjvuMetadataTimeoutMs(),
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
            },
        );
        return Number.isSafeInteger(info.sourceDpi) && info.sourceDpi > 0 ? info.sourceDpi : DEFAULT_DJVU_SOURCE_DPI;
    } catch (error) {
        if (isAbortError(error) || isJobBrokerLowMemoryAdmissionError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.debug('Failed to read DjVu resolution', { filePath, error: String(error) });
        return DEFAULT_DJVU_SOURCE_DPI;
    }
}

export async function getDjvuHasText(filePath: string, options: IDjvuMetadataOptions = {}) {
    try {
        return await getCachedDjvuHasText(filePath, options.signal, undefined, {
            memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
        });
    } catch (error) {
        if (isAbortError(error) || isJobBrokerLowMemoryAdmissionError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.debug('Failed to detect DjVu text layer', { filePath, error: String(error) });
        return false;
    }
}
