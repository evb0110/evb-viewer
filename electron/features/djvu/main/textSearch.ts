import { createHash } from 'node:crypto';
import { mkdir, stat } from 'node:fs/promises';
import { join } from 'node:path';
import type { IPdfSearchResult } from '@contracts/search';
import type { IOcrWord } from '@contracts/shared';
import type { IDjvuPageTextRaw, IDjvuTextRawZone } from '@djvu-core/djvuLibreTypes';
import { djvuSearchPageGeometry, djvuSearchWord, hasUsableDjvuRawBox, type IDjvuSearchPageGeometry } from '@djvu-core/djvuSearchGeometry';
import { assembleSearchablePageTextItems } from '@pdf-core';
import { runDjvuEngine } from '@electron/features/djvu/main/djvuEnginePool';
import { streamItems, type IPageText, type ISearchIndexedDocument } from '@electron/features/search/public';
import { JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS, mainJobBroker, type TTerminationProofSink } from '@electron/resources/jobBroker';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';

const DJVU_PAGE_TEXT_TIMEOUT_MS = 30_000;
const DJVU_MAX_PAGE_NUMBER = 2_147_483_647;
const DJVU_TEXT_MAX_PAGE_CHARS = 8 * 1024 * 1024;
const DJVU_SEARCH_MAX_WORDS_PER_MATCH = 256;
const DJVU_PAGE_TEXT_BROKER_RESOURCES = {
    cpuTokens: 1,
    estimatedResidentBytes: 128 * 1024 * 1024,
    nativeProcesses: 0,
    ioWeight: 1,
};

interface IDjvuTextZone {
    lineId: number | null;
    text: string;
    rawZone?: IDjvuTextRawZone | undefined;
}

interface IDjvuZoneSpan {
    startOffset: number;
    endOffset: number;
    zone: IDjvuTextRawZone;
}

interface IDjvuParsedTextPage {
    pageNumber: number;
    text: string;
    zoneSpans: IDjvuZoneSpan[];
}

function buildParsedTextPage(pageNumber: number, raw: IDjvuPageTextRaw): IDjvuParsedTextPage {
    const zones: IDjvuTextZone[] = [];

    for (const zone of raw.zones) {
        if (!zone.text) {
            continue;
        }
        zones.push({
            lineId: zone.lineId >= 0 ? zone.lineId : null,
            text: zone.text,
            rawZone: zone,
        });
    }

    const searchableItems = zones.map((zone, index) => {
        const nextZone = zones[index + 1];
        return {
            text: zone.text,
            separatorAfter: nextZone
                ? zone.lineId !== null && nextZone.lineId !== zone.lineId
                    ? ('line' as const)
                    : ('space' as const)
                : ('none' as const),
        };
    });

    if (searchableItems.length === 0 && raw.text.length > 0) {
        const cleaned = raw.text.trimEnd();
        if (cleaned.length > 0) {
            searchableItems.push({
                text: cleaned,
                separatorAfter: 'none',
            });
            zones.push({
                lineId: null,
                text: cleaned,
            });
        }
    }

    const assembled = assembleSearchablePageTextItems(searchableItems);
    if (assembled.text.length > DJVU_TEXT_MAX_PAGE_CHARS) {
        throw new Error(`DjVu page ${pageNumber} text exceeds the supported limit`);
    }

    const zoneSpans: IDjvuZoneSpan[] = [];
    for (let index = 0; index < assembled.itemOffsets.length; index += 1) {
        const offset = assembled.itemOffsets[index];
        const rawZone = zones[index]?.rawZone;
        if (offset && rawZone && offset.endOffset > offset.startOffset && hasUsableDjvuRawBox(rawZone)) {
            zoneSpans.push({
                startOffset: offset.startOffset,
                endOffset: offset.endOffset,
                zone: rawZone,
            });
        }
    }

    return {
        pageNumber,
        text: assembled.text,
        zoneSpans,
    };
}

export async function readDjvuPageText(filePath: string, pageNumber: number, signal?: AbortSignal): Promise<string> {
    if (!Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > DJVU_MAX_PAGE_NUMBER) {
        return '';
    }
    return mainJobBroker.run(
        {
            ownerId: `djvu-page-text:${filePath}`,
            kind: 'djvu-page-text',
            priority: 'foreground',
            admissionClass: 'interactive',
            memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
            resources: DJVU_PAGE_TEXT_BROKER_RESOURCES,
            ...(signal === undefined ? {} : { signal }),
        },
        async (brokerRun) => {
            try {
                const raw = await runDjvuEngine(
                    {
                        type: 'getPageText',
                        djvuPath: filePath,
                        pageNumber,
                        includeZones: true,
                    },
                    {
                        ...(signal ? { signal } : {}),
                        brokerRun,
                        timeoutMs: DJVU_PAGE_TEXT_TIMEOUT_MS,
                    },
                );
                return buildParsedTextPage(pageNumber, raw).text;
            } catch (error) {
                if (!signal?.aborted && error instanceof Error && error.message.includes('out of bounds')) {
                    return '';
                }
                throw error;
            }
        },
    );
}

function wordsForPageRange(zoneSpans: readonly IDjvuZoneSpan[], geometry: IDjvuSearchPageGeometry, startOffset: number, endOffset: number) {
    if (zoneSpans.length === 0) {
        return [];
    }
    let low = 0;
    let high = zoneSpans.length;
    while (low < high) {
        const middle = low + ((high - low) >>> 1);
        if (zoneSpans[middle]!.endOffset <= startOffset) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    const words: IOcrWord[] = [];
    for (let index = low; index < zoneSpans.length; index += 1) {
        const span = zoneSpans[index]!;
        if (span.startOffset >= endOffset) {
            break;
        }
        const word = djvuSearchWord(span.zone, geometry);
        if (word) {
            words.push(word);
            if (words.length >= DJVU_SEARCH_MAX_WORDS_PER_MATCH) {
                break;
            }
        }
    }
    return words;
}

/**
 * The DjVu text layer as a search document. DjVu files are read-only sources,
 * so the index lives in app temp, keyed by path, and its revision is the file's
 * size and modification time.
 */
export async function djvuSearchDocument(djvuPath: string): Promise<ISearchIndexedDocument> {
    const source = await stat(djvuPath);
    const directory = join(getAppTempDir(), 'djvu-search');
    await mkdir(directory, { recursive: true });
    return {
        indexPath: join(directory, `${createHash('sha256').update(djvuPath).digest('hex')}.evb-search-index`),
        documentRevision: `djvu:${source.size}:${Math.trunc(source.mtimeMs)}`,
        readPages: (signal) =>
            streamItems<IPageText>(async (emit, commandSignal) => {
                const docInfo = await runDjvuEngine(
                    {
                        type: 'getDocInfo',
                        djvuPath,
                    },
                    {
                        signal: commandSignal,
                        memoryAdmissionTimeoutMs: null,
                        timeoutMs: DJVU_PAGE_TEXT_TIMEOUT_MS,
                    },
                );
                for (let pageNumber = 1; pageNumber <= docInfo.pageCount; pageNumber += 1) {
                    if (commandSignal.aborted) {
                        throw abortErrorFromSignal(commandSignal);
                    }
                    const raw = await runDjvuEngine(
                        {
                            type: 'getPageText',
                            djvuPath,
                            pageNumber,
                            includeZones: true,
                        },
                        {
                            signal: commandSignal,
                            memoryAdmissionTimeoutMs: null,
                            timeoutMs: DJVU_PAGE_TEXT_TIMEOUT_MS,
                        },
                    );
                    const parsed = buildParsedTextPage(pageNumber, raw);
                    emit({
                        pageNumber,
                        text: parsed.text,
                    });
                }
            }, signal),
    };
}

/** Adds the word boxes of each match from the DjVu text zones of its page. */
export async function addDjvuMatchGeometry(
    djvuPath: string,
    results: readonly IPdfSearchResult[],
    signal?: AbortSignal,
): Promise<IPdfSearchResult[]> {
    const pageNumbers = [...new Set(results.map((result) => result.pageNumber))];
    const pages = new Map<
        number,
        {
            parsed: IDjvuParsedTextPage;
            geometry: IDjvuSearchPageGeometry | null;
        }
    >();
    for (const pageNumber of pageNumbers) {
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const raw = await runDjvuEngine(
            {
                type: 'getPageText',
                djvuPath,
                pageNumber,
                includeZones: true,
            },
            {
                ...(signal ? { signal } : {}),
                memoryAdmissionTimeoutMs: null,
                timeoutMs: DJVU_PAGE_TEXT_TIMEOUT_MS,
            },
        );
        const parsed = buildParsedTextPage(pageNumber, raw);
        let geometry: IDjvuSearchPageGeometry | null = null;
        if (parsed.zoneSpans.length > 0) {
            if (signal?.aborted) {
                throw abortErrorFromSignal(signal);
            }
            try {
                const info = await runDjvuEngine(
                    {
                        type: 'getPageInfo',
                        djvuPath,
                        pageNumber,
                    },
                    {
                        ...(signal ? { signal } : {}),
                        memoryAdmissionTimeoutMs: null,
                        timeoutMs: DJVU_PAGE_TEXT_TIMEOUT_MS,
                    },
                );
                geometry = djvuSearchPageGeometry(info);
            } catch (error) {
                if (signal?.aborted) {
                    throw abortErrorFromSignal(signal);
                }
                if (isAbortError(error)) {
                    throw error;
                }
                geometry = null;
            }
        }
        pages.set(pageNumber, {
            parsed,
            geometry,
        });
    }
    return results.map((result) => {
        const page = pages.get(result.pageNumber);
        const geometry = page?.geometry ?? null;
        const words = page && geometry ? wordsForPageRange(page.parsed.zoneSpans, geometry, result.startOffset, result.endOffset) : [];
        return geometry && words.length > 0
            ? {
                  ...result,
                  words,
                  pageWidth: geometry.pageWidth,
                  pageHeight: geometry.pageHeight,
                  rotation: geometry.rotation,
              }
            : result;
    });
}

export async function detectDjvuHasText(
    filePath: string,
    signal: AbortSignal | undefined,
    onTerminationProof: TTerminationProofSink | undefined,
    options: { memoryAdmissionTimeoutMs: number | null },
) {
    return runDjvuEngine(
        {
            type: 'hasText',
            djvuPath: filePath,
        },
        {
            ...(signal ? { signal } : {}),
            ...(onTerminationProof ? { onTerminationProof } : {}),
            memoryAdmissionTimeoutMs: options.memoryAdmissionTimeoutMs,
            timeoutMs: 60_000,
        },
    );
}
