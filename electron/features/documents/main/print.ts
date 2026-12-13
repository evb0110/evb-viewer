import type { WebContentsPrintOptions } from 'electron';
import { uniq } from 'es-toolkit/array';
import { readdir, stat, unlink, writeFile } from 'fs/promises';
import { basename, extname, join } from 'path';
import { randomUUID } from 'crypto';
import { openCommandCancellationScope } from '@electron/native-tools/commandCancellationScope';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { extractPages } from '@electron/features/page-ops/public';
import type { IPdfDataPrintOptions, IPdfPathPrintOptions, IPdfPrintLayoutReport } from '@contracts/electronApiDocuments';
import { requirePageNumber } from '@contracts/pageNumbers';
import { getAppTempDir } from '@electron/utils/appTempDir';
import type { IDocumentsSenderIdContext, IDocumentsWindowContext } from '@electron/features/documents/documentsContexts';
import { resolveExistingReadablePdfPath } from '@electron/features/documents/main/documentFilePathResolution';
import { ensureWorkingCopyMaterialized } from '@electron/file-access/documentStore';
import {
    assertPdfPathWithinSizeLimit,
    cleanupPrintTempPath,
    openNativePrintDialogForPath,
    PRINT_DJVU_TEMP_PREFIX,
    schedulePrintTempCleanup,
    validatePdfBytesForHandoff,
    type IPrintPdfResult,
} from '@electron/utils/printHandoff';
import { buildPrintablePdfPath } from '@electron/features/documents/main/buildPrintablePdfPath';

const DEFAULT_APP_TEMP_PREFIX = 'open-in-default-app-';
const PRINT_DATA_TEMP_PREFIX = 'print-data-';
const PRINT_PAGE_TEMP_PREFIX = 'print-pages-';
const PRINT_LAYOUT_TEMP_PREFIX = 'print-layout-';
const PRINT_TEMP_BASENAME_MAX_BYTES = 255;
const DEFAULT_APP_TEMP_CLEANUP_DELAY_MS = 5 * 60 * 1000;
const DEFAULT_APP_TEMP_MAX_AGE_MS = DEFAULT_APP_TEMP_CLEANUP_DELAY_MS;
const scheduledDefaultAppTempCleanup = new Map<string, ReturnType<typeof setTimeout>>();
const activePdfPrintAborters = new Map<string, (reason: string) => void>();

function normalizePrintableFileName(fileName?: string) {
    const trimmed = typeof fileName === 'string' ? fileName.trim() : '';
    const safeBaseName = Array.from(basename(trimmed || 'document.pdf'))
        .map((character) => {
            if (/[<>:"/\\|?*]/.test(character)) {
                return '-';
            }

            const codePoint = character.codePointAt(0) ?? 0;
            return codePoint < 32 ? '-' : character;
        })
        .join('');
    if (extname(safeBaseName).toLowerCase() === '.pdf') {
        return safeBaseName;
    }
    return `${safeBaseName || 'document'}.pdf`;
}

function buildOpaquePrintTempPath(prefix: string, operationId: string) {
    const tempFileName = `${prefix}${operationId}.pdf`;
    if (Buffer.byteLength(tempFileName, 'utf8') > PRINT_TEMP_BASENAME_MAX_BYTES) {
        throw new Error('Print temporary filename exceeds the filesystem component limit');
    }
    return join(getAppTempDir(), tempFileName);
}

async function cleanupDefaultAppTempPath(path: string) {
    const existingTimer = scheduledDefaultAppTempCleanup.get(path);
    if (existingTimer) {
        clearTimeout(existingTimer);
        scheduledDefaultAppTempCleanup.delete(path);
    }

    await unlink(path).catch(() => undefined);
}

function shouldSweepManagedTempPdf(entry: string) {
    if (extname(entry).toLowerCase() !== '.pdf') {
        return false;
    }

    return (
        entry.startsWith(DEFAULT_APP_TEMP_PREFIX) ||
        entry.startsWith(PRINT_DATA_TEMP_PREFIX) ||
        entry.startsWith(PRINT_DJVU_TEMP_PREFIX) ||
        entry.startsWith(PRINT_PAGE_TEMP_PREFIX) ||
        entry.startsWith(PRINT_LAYOUT_TEMP_PREFIX)
    );
}

export async function sweepStaleDefaultAppTempPdfs(maxAgeMs = DEFAULT_APP_TEMP_MAX_AGE_MS) {
    const tempDir = getAppTempDir();
    const now = Date.now();

    let entries: string[] = [];
    try {
        entries = await readdir(tempDir);
    } catch {
        return;
    }

    await Promise.all(
        entries.map(async (entry) => {
            if (!shouldSweepManagedTempPdf(entry)) {
                return;
            }

            const path = join(tempDir, entry);
            try {
                const fileStat = await stat(path);
                const lastTouchedAt = Math.max(fileStat.mtimeMs, fileStat.ctimeMs);
                if (!Number.isFinite(lastTouchedAt) || now - lastTouchedAt < maxAgeMs) {
                    return;
                }
            } catch {
                return;
            }

            await cleanupDefaultAppTempPath(path);
            await cleanupPrintTempPath(path);
        }),
    );
}

async function resolveReadablePdfPathForSender(filePath: string, senderId?: number, signal?: AbortSignal) {
    const resolvedPath = await resolveExistingReadablePdfPath(filePath, senderId);
    const materialized = await ensureWorkingCopyMaterialized(resolvedPath, {
        reason: 'print-external',
        ...(senderId === undefined ? {} : { ownerWebContentsId: senderId }),
        ...(signal ? { signal } : {}),
    });
    return materialized.physicalWorkingCopyPath;
}

function normalizePrintPageNumbers(pageNumbers?: number[]) {
    if (!Array.isArray(pageNumbers) || pageNumbers.length === 0) {
        return null;
    }

    const normalized = uniq(pageNumbers);
    if (normalized.some((pageNumber) => !Number.isInteger(pageNumber) || pageNumber < 1)) {
        throw new Error('Invalid print page numbers');
    }

    return normalized.sort((left, right) => left - right).map((pageNumber) => requirePageNumber(pageNumber));
}

function normalizePdfPathPrintOptions(options?: IPdfPathPrintOptions): IPdfPathPrintOptions {
    const viewMode = options?.viewMode ?? 'single';
    const orientation = options?.orientation ?? 'auto';
    if (
        options?.requestId !== undefined &&
        (typeof options.requestId !== 'string' || options.requestId.length === 0 || options.requestId.length > 128)
    ) {
        throw new Error('Invalid print request ID');
    }
    const pageNumbers = normalizePrintPageNumbers(options?.pageNumbers);
    return {
        viewMode,
        orientation,
        ...(pageNumbers ? { pageNumbers } : {}),
        ...(options?.requestId === undefined ? {} : { requestId: options.requestId }),
    };
}

function buildNativePathPrintOptions(stagedPageCount?: number): WebContentsPrintOptions {
    return stagedPageCount === undefined
        ? {}
        : {
              pageRanges: [
                  {
                      from: 0,
                      to: stagedPageCount - 1,
                  },
              ],
          };
}

function getPdfPrintAborterKey(senderId: number | undefined, requestId: string) {
    return `${senderId ?? 'unscoped'}\0${requestId}`;
}

function registerPdfPrintOperation(context: IDocumentsSenderIdContext, requestId: string | undefined, cancel?: (reason: string) => void) {
    const mainOperation = registerMainOperation({
        kind: 'abortable-work',
        keepsAppAwake: true,
        ...(context.senderId === undefined ? {} : { ownerWebContentsId: context.senderId }),
        cancel,
    });
    const aborterKey = requestId === undefined ? null : getPdfPrintAborterKey(context.senderId, requestId);
    if (aborterKey !== null) {
        activePdfPrintAborters.set(aborterKey, mainOperation.abort);
    }
    return {
        signal: mainOperation.signal,
        complete: () => {
            if (aborterKey !== null && activePdfPrintAborters.get(aborterKey) === mainOperation.abort) {
                activePdfPrintAborters.delete(aborterKey);
            }
            mainOperation.complete();
        },
    };
}

export function handleCancelPdfPrint(context: IDocumentsSenderIdContext, requestId: string): Promise<{ canceled: boolean }> {
    const abort = activePdfPrintAborters.get(getPdfPrintAborterKey(context.senderId, requestId));
    if (!abort) {
        return Promise.resolve({ canceled: false });
    }
    abort('PDF print canceled');
    return Promise.resolve({ canceled: true });
}

export async function handlePrintPdfData(
    context: IDocumentsWindowContext,
    data: Uint8Array,
    fileName?: string,
    options?: IPdfDataPrintOptions,
): Promise<IPrintPdfResult> {
    validatePdfBytesForHandoff(data, 'print');

    const ownerWindow = context.window ?? undefined;
    const tempFileName = `${PRINT_DATA_TEMP_PREFIX}${randomUUID()}-${normalizePrintableFileName(fileName)}`;
    const tempPath = join(getAppTempDir(), tempFileName);
    const requestId = options?.requestId;
    const operation = registerPdfPrintOperation(context, requestId);
    let shouldRetainTempPdf = false;

    try {
        operation.signal.throwIfAborted();
        await writeFile(tempPath, Buffer.from(data));
        operation.signal.throwIfAborted();
        const onNativeDialogOpened = requestId === undefined ? undefined : () => context.onNativePrintDialogOpened?.(requestId);
        const result = await openNativePrintDialogForPath(ownerWindow, tempPath, {}, fileName, {
            ...(onNativeDialogOpened ? { onNativeDialogOpened } : {}),
            signal: operation.signal,
        });
        if (result.success) {
            shouldRetainTempPdf = true;
            schedulePrintTempCleanup(tempPath);
        }
        return result;
    } finally {
        operation.complete();
        if (!shouldRetainTempPdf) {
            await cleanupPrintTempPath(tempPath);
        }
    }
}

export interface IPrintPdfPathResult extends IPrintPdfResult {
    layoutReport?: IPdfPrintLayoutReport;
}

function remapPrintLayoutReportPages(
    report: IPdfPrintLayoutReport,
    selectedPageNumbers: readonly number[] | undefined,
): IPdfPrintLayoutReport {
    if (!selectedPageNumbers || report.warnings.length === 0) {
        return report;
    }
    return {
        omittedAnnotationCount: report.omittedAnnotationCount,
        warnings: report.warnings.map((warning) => ({
            ...warning,
            pageNumber: selectedPageNumbers[warning.pageNumber - 1] ?? warning.pageNumber,
        })),
    };
}

export async function handlePrintPdfPath(
    context: IDocumentsWindowContext,
    filePath: string,
    _fileName?: string,
    options?: IPdfPathPrintOptions,
): Promise<IPrintPdfPathResult> {
    const ownerWindow = context.window ?? undefined;
    const normalizedOptions = normalizePdfPathPrintOptions(options);
    const requestId = normalizedOptions.requestId;
    const onNativeDialogOpened = requestId === undefined ? undefined : () => context.onNativePrintDialogOpened?.(requestId);
    const normalizedPageNumbers = normalizedOptions.pageNumbers;
    const operationId = randomUUID();
    const cancellation = openCommandCancellationScope({ name: `print-selected-pages:${operationId}` });
    const cancelGroup = cancellation.name;
    const tempPath = buildOpaquePrintTempPath(normalizedPageNumbers ? PRINT_PAGE_TEMP_PREFIX : PRINT_LAYOUT_TEMP_PREFIX, operationId);
    const operation = registerPdfPrintOperation(context, requestId, () => cancellation.cancel());
    let shouldRetainTempPdf = false;
    try {
        const resolvedPath = await resolveReadablePdfPathForSender(filePath, context.senderId, operation.signal);
        await assertPdfPathWithinSizeLimit(resolvedPath);
        operation.signal.throwIfAborted();
        if (normalizedPageNumbers) {
            await extractPages(resolvedPath, tempPath, normalizedPageNumbers, {
                cancelGroup,
                signal: operation.signal,
            });
        }
        const rawLayoutReport = await buildPrintablePdfPath({
            inputPath: normalizedPageNumbers ? tempPath : resolvedPath,
            outputPath: tempPath,
            printOptions: normalizedOptions,
            signal: operation.signal,
            cancelGroup,
        });
        const layoutReport = remapPrintLayoutReportPages(rawLayoutReport, normalizedPageNumbers);
        operation.signal.throwIfAborted();
        // Single pages in Auto that need no appearance leave the source to print as it is.
        const printPath = await stat(tempPath).then(
            () => tempPath,
            () => resolvedPath,
        );
        await assertPdfPathWithinSizeLimit(printPath);
        operation.signal.throwIfAborted();
        if (requestId !== undefined && layoutReport.omittedAnnotationCount > 0) {
            context.onPrintLayoutReport?.(requestId, layoutReport);
        }
        const keepsPages = normalizedOptions.viewMode === 'single' && normalizedOptions.orientation === 'auto';
        const result = await openNativePrintDialogForPath(
            ownerWindow,
            printPath,
            buildNativePathPrintOptions(keepsPages ? normalizedPageNumbers?.length : undefined),
            _fileName,
            {
                ...(onNativeDialogOpened ? { onNativeDialogOpened } : {}),
                signal: operation.signal,
            },
        );
        if (result.success && printPath === tempPath) {
            shouldRetainTempPdf = true;
            schedulePrintTempCleanup(tempPath);
        }
        return layoutReport.omittedAnnotationCount > 0 ? { ...result, layoutReport } : result;
    } finally {
        cancellation.close();
        operation.complete();
        if (!shouldRetainTempPdf) {
            await cleanupPrintTempPath(tempPath);
        }
    }
}
