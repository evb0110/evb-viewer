import { readFile, rm, stat } from 'node:fs/promises';
import { MAX_U32 } from '@contracts/browserPageOpsWasm.generated';
import type {
    IPdfNativePageGeometry,
    IPdfNativePageSizesExactOptions,
    IPdfOpeningGeometry,
    IPdfPageDisplayListOptionsWire,
    IPdfPageDisplayListResult,
    IPdfPageImageOptionsWire,
    IPdfViewerDataOptionsWire,
} from '@contracts/electronApiDocuments';
import { requireDocumentRef } from '@contracts/documentRef';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { parseDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { getUnprovenNativeTerminationDetail, hasNativeErrorCode, type TNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_PAGE_DISPLAY_LIST_SCHEMA } from '@contracts/pdfPageDisplayList';
import {
    PDF_PAGE_IMAGE_REPORT_SCHEMA,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    resolvePdfPageImageEffectiveDimensions,
    type TPdfPageImageResult,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
import {
    isMatchingPdfViewerDataResult,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
    type TPdfViewerData,
} from '@contracts/pdfViewerData';
import { PDF_PAGE_LABEL_STYLE_VALUES, type IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';
import { resolveDocumentReadTransport } from '@electron/features/documents/main/documentFileReadHandlers';
import { resolveExistingReadablePdfPath } from '@electron/features/documents/main/documentFilePathResolution';
import {
    getOrStartOpeningPageGeometry,
    readExactPageGeometry,
    recordPreflightOpeningGeometry,
    registerNativePdfSenderCleanup,
    runOpeningGeometryUnderBroker,
    runSharedPreflightOpeningGeometry,
    samePreflightIdentity,
    type IExactFileIdentity,
    type TExactOpeningPage,
} from '@electron/features/documents/main/openingPageGeometryOwner';
import { sampleFilePath } from '@electron/file-access/originalPathSnapshot';
import { allowOpenPath } from '@electron/file-access/openPathCapabilities';
import { getRecentFiles } from '@electron/recentFiles';
import { readingViewSourceOf, readRecentReadingViewOf } from '@electron/recentReadingViews';
import { openCommandCancellationScope } from '@electron/native-tools/commandCancellationScope';
import { runDesktopEngine } from '@electron/engine';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { isErrnoException } from '@contracts/runtimeGuards';
import {
    assertWorkingCopyRevisionCurrent,
    getWorkingCopyBackingEntry,
    getWorkingCopyRevision,
    isWorkingCopyDocumentPath,
} from '@electron/file-access/documentStore';
import { requireEpochMs } from '@contracts/timestamps';
import { readNativePdfCatalogPart, readNativePdfOpeningPageIndex } from '@electron/features/page-ops/public';
import * as v from 'valibot';

export { readExactPageGeometry, registerNativePdfSenderCleanup };

const logger = createLogger('native-pdf-metadata');
const PDF_PAGE_DISPLAY_LIST_RESPONSE_SCHEMA = v.nullable(PDF_PAGE_DISPLAY_LIST_SCHEMA);
// Matches `evb_pdf_tile::MAX_TILE_PIXELS` and `evb-pdf-rs` subtile overlap so desktop
// `pdf:pageImage` requests up to `PDF_PAGE_IMAGE_MAX_PIXELS` render identically to browser WASM.
const NATIVE_PDF_TILE_MAX_PIXELS = 8_500_000;
const NATIVE_PDF_TILE_GUTTER_PX = 2;

function chooseNativePdfSubtileGrid(width: number, height: number) {
    let best = {
        innerWidth: width,
        innerHeight: height,
        total: Number.POSITIVE_INFINITY,
        seamPixels: Number.POSITIVE_INFINITY,
    };
    for (let cols = 1; cols <= Math.min(width, best.total); cols += 1) {
        const innerWidth = Math.ceil(width / cols);
        const subWidth = Math.min(width, innerWidth + (cols > 1 ? 2 * NATIVE_PDF_TILE_GUTTER_PX : 0));
        const maxHeight = Math.floor(NATIVE_PDF_TILE_MAX_PIXELS / subWidth);
        const rows = height <= maxHeight ? 1 : Math.ceil(height / (maxHeight - 2 * NATIVE_PDF_TILE_GUTTER_PX));
        const total = cols * rows;
        const seamPixels = (cols - 1) * height + (rows - 1) * width;
        if (total < best.total || (total === best.total && seamPixels < best.seamPixels)) {
            best = { innerWidth, innerHeight: Math.ceil(height / rows), total, seamPixels };
        }
    }
    return best;
}

async function renderDesktopPdfTilePixels(physicalPath: string, request: TPdfPageTileRequest, signal: AbortSignal): Promise<Uint8Array> {
    const { pageNumber, width, height, matrix, opaque, ...slice } = request;
    const renderSubtile = async (subWidth: number, subHeight: number, left: number, top: number) => {
        throwIfAborted(signal);
        const expectedBytes = subWidth * subHeight * 4;
        const { output } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'renderPageTile',
                    pages: [pageNumber],
                    payload: {
                        width: subWidth,
                        height: subHeight,
                        matrix: [matrix[0], matrix[1], matrix[2], matrix[3], matrix[4] - left, matrix[5] - top],
                        opaque,
                        slice,
                    },
                },
            },
            [physicalPath],
            { signal },
        );
        try {
            if (output === null) {
                throw new Error('Native PDF tile produced no pixels');
            }
            const pixels = await readFile(output);
            if (pixels.byteLength !== expectedBytes) {
                throw new Error('PDF tile renderer returned unexpected pixel byte length');
            }
            return new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength);
        } finally {
            if (output !== null) {
                await rm(output, { force: true }).catch(() => undefined);
            }
        }
    };

    if (width * height <= NATIVE_PDF_TILE_MAX_PIXELS) {
        return renderSubtile(width, height, 0, 0);
    }

    const { innerWidth, innerHeight } = chooseNativePdfSubtileGrid(width, height);
    const pixels = new Uint8Array(width * height * 4);
    for (let y = 0; y < height; y += innerHeight) {
        const top = Math.max(0, y - NATIVE_PDF_TILE_GUTTER_PX);
        const bottom = Math.min(height, y + innerHeight + NATIVE_PDF_TILE_GUTTER_PX);
        const outHeight = Math.min(height - y, innerHeight);
        for (let x = 0; x < width; x += innerWidth) {
            const left = Math.max(0, x - NATIVE_PDF_TILE_GUTTER_PX);
            const right = Math.min(width, x + innerWidth + NATIVE_PDF_TILE_GUTTER_PX);
            const subWidth = right - left;
            const subtile = await renderSubtile(subWidth, bottom - top, left, top);
            if (innerWidth === width) {
                const start = (y - top) * width * 4;
                pixels.set(subtile.subarray(start, start + outHeight * width * 4), y * width * 4);
            } else {
                const lineLength = Math.min(width - x, innerWidth) * 4;
                for (let row = y; row < y + outHeight; row += 1) {
                    const start = ((row - top) * subWidth + (x - left)) * 4;
                    pixels.set(subtile.subarray(start, start + lineLength), (row * width + x) * 4);
                }
            }
        }
    }
    return pixels;
}

const NON_FATAL_OPENING_GEOMETRY_ERROR_CODES: ReadonlySet<TNativeErrorCode> = new Set([
    'encrypted',
    'needs-password',
    'corrupt-xref',
    'unsupported-filter',
    'no-pages',
]);

function normalizePdfOpeningIdentity(value: { size: number; modifiedAt: unknown }) {
    return {
        size: value.size,
        modifiedAt: requireEpochMs(value.modifiedAt),
    } satisfies Pick<IPdfOpeningGeometry, 'size' | 'modifiedAt'>;
}

async function resolvePdfPath(context: IDocumentsSenderIdContext, filePath: unknown) {
    return resolveExistingReadablePdfPath(filePath, context.senderId);
}

async function resolvePdfOpeningGeometryPath(context: IDocumentsSenderIdContext, filePath: unknown) {
    // A Recent file's shape is its original's: the open about to start reads
    // the original, while a working copy of an earlier open may be closing.
    // Recent-file metadata preflight runs before the open command mints its
    // normal path capability, so a path still in the main-process Recent
    // ledger is granted to this renderer owner. The normal readable-path
    // resolver accepts only managed paths and would answer with that copy.
    if (context.sender && typeof filePath === 'string' && (await getRecentFiles()).some((file) => file.originalPath === filePath)) {
        const trustedRecentPath = allowOpenPath(filePath, context.sender);
        if (trustedRecentPath !== null) {
            return trustedRecentPath;
        }
    }
    return resolvePdfPath(context, filePath);
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

/**
 * Runs one native read for a sender as a main operation: cancelling the
 * operation, or the sender navigating or closing, aborts it and its tool's
 * command group.
 */
export async function runNativePdfRead<T>(
    context: IDocumentsSenderIdContext,
    resolvedPath: string,
    labels: {
        group: string;
        navigation: string;
    },
    read: (signal: AbortSignal, cancelGroup: string) => Promise<T>,
): Promise<T> {
    const cancellation = openCommandCancellationScope({ prefix: labels.group });
    try {
        const mainOperation = registerMainOperation({
            kind: 'abortable-work',
            ownerWebContentsId: context.senderId,
            workingCopyPath: resolvedPath,
            cancel: () => {
                cancellation.cancel();
            },
        });
        let unregisterSenderCleanup: (() => void) | undefined;
        try {
            unregisterSenderCleanup = registerNativePdfSenderCleanup(context.sender, mainOperation.abort, labels.navigation);
            throwIfAborted(mainOperation.signal);
            return await read(mainOperation.signal, cancellation.name);
        } catch (error) {
            throw mainOperation.signal.aborted ? abortErrorFromSignal(mainOperation.signal) : error;
        } finally {
            unregisterSenderCleanup?.();
            mainOperation.complete();
        }
    } finally {
        cancellation.close();
    }
}

export async function handlePdfNativePageSizes(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    options: IPdfNativePageSizesExactOptions,
): Promise<IPdfNativePageGeometry> {
    const expectedRevisionToken = parseDocumentRevisionToken(options.expectedDocumentRevisionToken);
    if (expectedRevisionToken === null) {
        throw new Error('Document revision token is required for exact PDF geometry');
    }
    const resolvedPath = await resolvePdfPath(context, filePath);
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    const revision = await getWorkingCopyRevision(resolvedPath, context.senderId);
    if (revision.token !== expectedRevisionToken) {
        throw createStaleRevisionError({
            documentRef: requireDocumentRef(resolvedPath),
            expectedRevision: expectedRevisionToken,
            actualRevision: revision.token,
        });
    }
    await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken);
    const entry = getWorkingCopyBackingEntry(resolvedPath, context.senderId);
    if (entry) {
        const geometry = await getOrStartOpeningPageGeometry(entry, {
            resolvedPath,
            expectedRevisionToken,
            sender: context.sender,
            senderId: context.senderId,
            consume: true,
            originalBackedRead,
        });
        await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken);
        return {
            ...geometry,
            documentRef: requireDocumentRef(filePath),
        };
    }

    const pages = await runNativePdfRead(
        context,
        resolvedPath,
        {
            group: 'pdf-native-page-geometry',
            navigation: 'Renderer navigation canceled native PDF exact page geometry',
        },
        async (signal, cancelGroup) => {
            const pages = await runOpeningGeometryUnderBroker(context.senderId, signal, async (brokerRun) => {
                const read = (physicalPath: string) => readExactPageGeometry(physicalPath, signal, cancelGroup, { brokerRun });
                return originalBackedRead ? originalBackedRead.read(read) : read(resolvedPath);
            });
            throwIfAborted(signal);
            await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken);
            return pages;
        },
    );
    return {
        kind: 'exact',
        documentRef: requireDocumentRef(filePath),
        documentRevisionToken: expectedRevisionToken,
        pageCount: pages.length,
        pages,
    };
}

async function runRevisionFencedNativePageOpsRead<T>(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    expectedRevisionToken: TDocumentRevisionToken,
    config: {
        group: string;
        navigation: string;
    },
    readFromPhysicalPath: (physicalPath: string, signal: AbortSignal) => Promise<T>,
): Promise<T> {
    const resolvedPath = await resolvePdfPath(context, filePath);
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    const revision = await getWorkingCopyRevision(resolvedPath, context.senderId);
    if (revision.token !== expectedRevisionToken) {
        throw createStaleRevisionError({
            documentRef: requireDocumentRef(resolvedPath),
            expectedRevision: expectedRevisionToken,
            actualRevision: revision.token,
        });
    }
    await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken, context.senderId);
    return runNativePdfRead(
        context,
        resolvedPath,
        {
            group: config.group,
            navigation: config.navigation,
        },
        async (signal) => {
            throwIfAborted(signal);
            const read = (physicalPath: string) => readFromPhysicalPath(physicalPath, signal);
            const result = await (originalBackedRead ? originalBackedRead.read(read) : read(resolvedPath));
            throwIfAborted(signal);
            await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken, context.senderId);
            return result;
        },
    );
}

export async function handlePdfPageDisplayList(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    options: IPdfPageDisplayListOptionsWire,
): Promise<IPdfPageDisplayListResult> {
    const expectedRevisionToken = parseDocumentRevisionToken(options?.expectedDocumentRevisionToken);
    if (expectedRevisionToken === null) {
        throw new Error('Document revision token is required for PDF page display list');
    }
    const pageNumber = requirePageNumber(options.pageNumber, MAX_U32);
    return runRevisionFencedNativePageOpsRead(
        context,
        filePath,
        expectedRevisionToken,
        {
            group: 'pdf-page-display-list',
            navigation: 'Renderer navigation canceled native PDF page display-list read',
        },
        async (physicalPath, signal) => {
            const { report } = await runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'readPageDisplayList',
                        pages: [pageNumber],
                        afterPage: 0,
                    },
                },
                [physicalPath],
                { signal },
            );
            return { commands: v.parse(PDF_PAGE_DISPLAY_LIST_RESPONSE_SCHEMA, report.data) };
        },
    );
}

export async function handlePdfPageImage(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    options: IPdfPageImageOptionsWire,
): Promise<TPdfPageImageResult> {
    const expectedRevisionToken = parseDocumentRevisionToken(options?.expectedDocumentRevisionToken);
    if (expectedRevisionToken === null) {
        throw new Error('Document revision token is required for PDF page image');
    }
    const parsedRequest = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, options?.request, { abortEarly: true });
    if (!parsedRequest.success) {
        throw new RangeError('Invalid PDF page image request');
    }
    return runRevisionFencedNativePageOpsRead(
        context,
        filePath,
        expectedRevisionToken,
        {
            group: 'pdf-page-image',
            navigation: 'Renderer navigation canceled native PDF page image decode',
        },
        async (physicalPath, signal) => {
            const request = parsedRequest.output;
            const { width: effectiveWidth, height: effectiveHeight } = resolvePdfPageImageEffectiveDimensions(request);
            const expectedByteLength = effectiveWidth * effectiveHeight * 4;
            if ('resource' in request) {
                const maxPixels = request.width * request.height;
                const { output, report } = await runDesktopEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'decodePageImageFile',
                            afterPage: 0,
                            payload: {
                                pageNumber: request.pageNumber,
                                resource: request.resource,
                                maxPixels,
                                ...(request.targetWidth === undefined ? {} : { targetWidth: request.targetWidth }),
                                ...(request.targetHeight === undefined ? {} : { targetHeight: request.targetHeight }),
                            },
                        },
                    },
                    [physicalPath],
                    { signal },
                );
                try {
                    const imageReport = v.parse(PDF_PAGE_IMAGE_REPORT_SCHEMA, report.data);
                    if (imageReport.status === 'unsupported') {
                        return { pixels: null };
                    }
                    if (
                        output === null ||
                        imageReport.width !== effectiveWidth ||
                        imageReport.height !== effectiveHeight ||
                        imageReport.byteLength !== expectedByteLength
                    ) {
                        throw new Error('Native decode-page-image report did not match requested dimensions');
                    }
                    const raw = await readFile(output);
                    if (raw.byteLength !== expectedByteLength) {
                        throw new Error('Native decode-page-image output size did not match requested dimensions');
                    }
                    const pixels = new Uint8Array(raw.byteLength);
                    pixels.set(raw);
                    return { pixels };
                } finally {
                    if (output !== null) {
                        await rm(output, { force: true }).catch(() => undefined);
                    }
                }
            }
            return { pixels: await renderDesktopPdfTilePixels(physicalPath, request, signal) };
        },
    );
}

export async function handlePdfViewerData(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    options: IPdfViewerDataOptionsWire,
): Promise<TPdfViewerData> {
    const expectedRevisionToken = parseDocumentRevisionToken(options?.expectedDocumentRevisionToken);
    if (expectedRevisionToken === null) {
        throw new Error('Document revision token is required for PDF viewer data');
    }
    const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, options?.query, { abortEarly: true });
    if (!parsedQuery.success) {
        throw new RangeError('Invalid PDF viewer data query');
    }
    return runRevisionFencedNativePageOpsRead(
        context,
        filePath,
        expectedRevisionToken,
        {
            group: 'pdf-viewer-data',
            navigation: 'Renderer navigation canceled native PDF viewer data read',
        },
        async (physicalPath, signal) => {
            const { report } = await runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'readViewerData',
                        afterPage: 0,
                        payload: parsedQuery.output,
                    },
                },
                [physicalPath],
                { signal },
            );
            const validated = v.parse(PDF_VIEWER_DATA_SCHEMA, report.data);
            if (!isMatchingPdfViewerDataResult(parsedQuery.output, validated)) {
                throw new Error(`Native read-viewer-data returned a mismatched response for ${parsedQuery.output.kind}`);
            }
            return validated;
        },
    );
}

const nativePdfPageLabelRangeSchema = v.pipe(
    v.object({
        pageIndex: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
        start: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
        style: v.optional(v.picklist(PDF_PAGE_LABEL_STYLE_VALUES)),
        prefix: v.optional(v.string()),
    }),
    v.transform(({ pageIndex, start, style, prefix }) => ({
        // Native zero-based indices and omitted defaults become renderer label ranges here.
        startPage: pageIndex + 1,
        style: style ?? null,
        prefix: prefix ?? '',
        startNumber: start ?? 1,
    })),
);

export function parseNativePdfPageLabelRanges(pageLabels: readonly unknown[]): Array<v.InferOutput<typeof nativePdfPageLabelRangeSchema>> {
    return pageLabels.map((rawRange, index) => {
        const parsed = v.safeParse(nativePdfPageLabelRangeSchema, rawRange, { abortEarly: true });
        if (!parsed.success) {
            throw new Error(`Native PDF catalog page label ${index} is invalid`);
        }
        return parsed.output;
    });
}

export async function handlePdfPageLabelRanges(context: IDocumentsSenderIdContext, filePath: unknown): Promise<IPdfPageLabelRange[]> {
    const resolvedPath = await resolvePdfPath(context, filePath);
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    return runNativePdfRead(
        context,
        resolvedPath,
        {
            group: 'pdf-page-labels',
            navigation: 'Renderer navigation canceled native PDF page-label read',
        },
        async (signal, cancelGroup) => {
            const readCatalog = async (physicalPath: string) =>
                parseNativePdfPageLabelRanges(
                    await readNativePdfCatalogPart(physicalPath, 'pageLabels', {
                        commandLabel: 'evb-pdf-page-ops(read-page-labels)',
                        signal,
                        cancelGroup,
                    }),
                );
            return originalBackedRead ? originalBackedRead.read(readCatalog) : readCatalog(resolvedPath);
        },
    );
}

export async function handlePdfOpeningPage(context: IDocumentsSenderIdContext, filePath: unknown): Promise<number | null> {
    const resolvedPath = await resolvePdfPath(context, filePath);
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    return runNativePdfRead(
        context,
        resolvedPath,
        {
            group: 'pdf-opening-page',
            navigation: 'Renderer navigation canceled native PDF opening-page read',
        },
        async (signal, cancelGroup) => {
            const readOpeningPage = async (physicalPath: string) => {
                const index = await readNativePdfOpeningPageIndex(physicalPath, {
                    commandLabel: 'evb-pdf-page-ops(read-opening-page)',
                    signal,
                    cancelGroup,
                });
                return index !== null && index > 0 ? index + 1 : null;
            };
            return originalBackedRead ? originalBackedRead.read(readOpeningPage) : readOpeningPage(resolvedPath);
        },
    );
}

async function readPdfOpeningGeometryIdentity(resolvedPath: string) {
    try {
        // The file version as a Recent reading view names it, so a remembered view compares exactly.
        const fileStat = await stat(resolvedPath, { bigint: true });
        const source = readingViewSourceOf(fileStat);
        return {
            ...source,
            size: source.sourceSize,
            modifiedAt: requireEpochMs(Math.trunc(source.sourceModifiedAtMs)),
            fileStat,
        };
    } catch (error) {
        if (isMissingPdfOpeningGeometrySource(error)) {
            return null;
        }
        throw error;
    }
}

function isMissingPdfOpeningGeometrySource(error: unknown) {
    return isErrnoException(error) && (error.code === 'ENOENT' || error.code === 'ENOTDIR');
}

function isUnregisteredManagedWorkingCopy(filePath: unknown, senderId?: number) {
    if (typeof filePath !== 'string') {
        return false;
    }
    const normalizedPath = filePath.trim();
    return isWorkingCopyDocumentPath(normalizedPath) && getWorkingCopyBackingEntry(normalizedPath, senderId) === null;
}

function buildPdfOpeningGeometryShape(
    identityBefore: Pick<IPdfOpeningGeometry, 'size' | 'modifiedAt'>,
    openingPage: number,
    pages: TExactOpeningPage[],
): IPdfOpeningGeometry {
    const pageNumber = requirePageNumber(openingPage, pages.length);
    const opening = pages[pageNumber - 1]!;
    const displayed = pages.map((page) => {
        const turned = page.rotation === 90 || page.rotation === 270;
        return {
            width: (turned ? page.heightPoints : page.widthPoints) * page.userUnit,
            height: (turned ? page.widthPoints : page.heightPoints) * page.userUnit,
        };
    });
    return {
        size: identityBefore.size,
        modifiedAt: identityBefore.modifiedAt,
        pageNumber,
        pageCount: pages.length,
        width: displayed[pageNumber - 1]!.width,
        height: displayed[pageNumber - 1]!.height,
        rotation: opening.rotation,
        widestPageWidth: displayed.reduce((width, page) => Math.max(width, page.width), 0),
        tallestPageHeight: displayed.reduce((height, page) => Math.max(height, page.height), 0),
        pages,
    };
}

function handleOpeningGeometryError(error: unknown, signal?: AbortSignal): null {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
    if (isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
        throw error;
    }
    if (hasNativeErrorCode(error) && (error.code === 'encrypted' || error.code === 'needs-password')) {
        // Opening geometry runs before the password prompt, so
        // an encrypted trailer is an expected no-shape outcome.
        logger.debug('PDF opening page geometry skipped for encrypted PDF', { error: getErrorMessage(error) });
        return null;
    }
    if (hasNativeErrorCode(error) && NON_FATAL_OPENING_GEOMETRY_ERROR_CODES.has(error.code)) {
        // Leave repairable recovery or malformed refusal to the
        // ordinary document open flow without an uncertain shape.
        logger.warn('PDF opening page geometry unavailable', { error: getErrorMessage(error) });
        return null;
    }
    throw error;
}

export async function handlePdfOpeningGeometry(context: IDocumentsSenderIdContext, filePath: unknown): Promise<IPdfOpeningGeometry | null> {
    if (isUnregisteredManagedWorkingCopy(filePath, context.senderId)) {
        return null;
    }
    let resolvedPath: string;
    try {
        resolvedPath = await resolvePdfOpeningGeometryPath(context, filePath);
    } catch (error) {
        if (isUnregisteredManagedWorkingCopy(filePath, context.senderId)) {
            return null;
        }
        throw error;
    }
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    // A working copy that still reads its original keeps its admission
    // identity when the original changes, so only the checked read can tell.
    if (originalBackedRead) {
        const identity = normalizePdfOpeningIdentity(originalBackedRead.identity);
        const entry = getWorkingCopyBackingEntry(resolvedPath, context.senderId);
        if (entry) {
            try {
                const revision = await getWorkingCopyRevision(resolvedPath, context.senderId);
                await assertWorkingCopyRevisionCurrent(resolvedPath, revision.token);
                const geometry = await getOrStartOpeningPageGeometry(entry, {
                    resolvedPath,
                    expectedRevisionToken: revision.token,
                    sender: context.sender,
                    senderId: context.senderId,
                    consume: false,
                    originalBackedRead,
                });
                return buildPdfOpeningGeometryShape(identity, 1, geometry.pages);
            } catch (error) {
                return handleOpeningGeometryError(error);
            }
        }
        const pages = await readPdfOpeningGeometryPages(context, resolvedPath, originalBackedRead);
        return pages ? buildPdfOpeningGeometryShape(identity, 1, pages) : null;
    }
    const identityBefore = await readPdfOpeningGeometryIdentity(resolvedPath);
    if (identityBefore === null) {
        return null;
    }
    // Where the reader left these bytes, matched against main's own stat of
    // them, names the page the open shows first; a changed file has none.
    const readingView = typeof filePath === 'string' ? await readRecentReadingViewOf({ ...identityBefore, originalPath: filePath }) : null;
    // With no reading view, the admitted copy's exact table owns the first
    // layout. Managed-copy callers still need its count to admit a restore.
    if (readingView === null && !isWorkingCopyDocumentPath(resolvedPath)) {
        return null;
    }
    const readingPage = readingView?.anchor?.page ?? readingView?.currentPage ?? 1;
    const before = identityBefore.fileStat;
    const sampleSha256 = await sampleFilePath(resolvedPath, before.size).catch(() => null);
    if (sampleSha256 === null) {
        return null;
    }
    const fileIdentity: IExactFileIdentity = { ...before, sampleSha256 };
    let pages: TExactOpeningPage[] | null;
    try {
        pages = await runSharedPreflightOpeningGeometry(context, resolvedPath, fileIdentity, async () => {
            const read = await readPdfOpeningGeometryPages(context, resolvedPath, null);
            if (!read) {
                return [];
            }
            return read;
        });
        if (pages.length === 0) {
            pages = null;
        }
    } catch (error) {
        pages = handleOpeningGeometryError(error);
    }
    const sampleAfter = await sampleFilePath(resolvedPath, before.size).catch(() => null);
    const identityAfter = await readPdfOpeningGeometryIdentity(resolvedPath);
    if (
        !identityAfter ||
        sampleAfter === null ||
        !samePreflightIdentity(fileIdentity, { ...identityAfter.fileStat, sampleSha256: sampleAfter })
    ) {
        return null;
    }
    if (pages) {
        recordPreflightOpeningGeometry(context, resolvedPath, fileIdentity, pages);
    }
    const shape = pages ? buildPdfOpeningGeometryShape(identityBefore, readingPage, pages) : null;
    const matched = readingView !== null && shape?.pageNumber === readingPage && shape.pageCount === readingView.pageCount;
    return shape && (matched || shape.pageNumber === 1)
        ? {
              ...shape,
              readingView: matched ? readingView : null,
          }
        : null;
}

async function readPdfOpeningGeometryPages(
    context: IDocumentsSenderIdContext,
    resolvedPath: string,
    originalBackedRead: ReturnType<typeof resolveDocumentReadTransport>,
): Promise<TExactOpeningPage[] | null> {
    return runNativePdfRead(
        context,
        resolvedPath,
        {
            group: 'pdf-opening-geometry',
            navigation: 'Renderer navigation canceled PDF opening geometry discovery',
        },
        async (signal, cancelGroup) => {
            try {
                const pages = await runOpeningGeometryUnderBroker(context.senderId, signal, async (brokerRun) => {
                    const read = (physicalPath: string) => readExactPageGeometry(physicalPath, signal, cancelGroup, { brokerRun });
                    return originalBackedRead ? originalBackedRead.read(read) : read(resolvedPath);
                });
                throwIfAborted(signal);
                return pages;
            } catch (error) {
                return handleOpeningGeometryError(error, signal);
            }
        },
    );
}
