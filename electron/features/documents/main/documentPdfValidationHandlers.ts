import type { IPdfConformanceAnalysisOptions, IPdfConformanceProfile, IPdfValidationResult } from '@contracts/pdfConformance';
import type { IPdfPathValidationOptions } from '@contracts/electronApiDocuments';
import {
    analyzePdfConformanceFile,
    validatePdfFile,
    validatePdfFileForOpening,
    validatePdfFileForSave,
} from '@electron/features/documents/main/pdfConformance';
import { resolveDocumentReadTransport, withContentReadLease } from '@electron/features/documents/main/documentFileReadHandlers';
import { resolveExistingReadablePdfPath } from '@electron/features/documents/main/documentFilePathResolution';
import { validateOpeningPdfWithGeometry } from '@electron/features/documents/main/openingPageGeometryOwner';
import { getWorkingCopyBackingEntry } from '@electron/file-access/documentStore';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';

async function readResolvedPdf<T>(context: IDocumentsSenderIdContext, filePath: unknown, read: (physicalPath: string) => Promise<T>) {
    const resolvedPath = await resolveExistingReadablePdfPath(filePath, context.senderId);
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    return originalBackedRead?.read(read) ?? withContentReadLease(resolvedPath, () => read(resolvedPath));
}

export async function handleAnalyzePdfConformance(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    options?: IPdfConformanceAnalysisOptions,
): Promise<IPdfConformanceProfile> {
    const workingCopyPath = typeof filePath === 'string' && getWorkingCopyBackingEntry(filePath, context.senderId) ? filePath : undefined;
    const operation =
        workingCopyPath === undefined
            ? undefined
            : registerMainOperation({
                  kind: 'abortable-work',
                  ownerWebContentsId: context.senderId,
                  workingCopyPath,
                  // Conformance analysis listens to operation.signal; the lifecycle hook marks
                  // this read as eligible for cancellation when the copy is released.
                  cancel: () => undefined,
              });
    try {
        return await readResolvedPdf(context, filePath, (physicalPath) =>
            analyzePdfConformanceFile(physicalPath, {
                markerEvidence: options?.purpose === 'save-restrictions' ? 'structural-only' : 'full',
                ...(operation === undefined ? {} : { signal: operation.signal }),
            }),
        );
    } finally {
        operation?.complete();
    }
}

export async function handleValidatePdfPath(
    context: IDocumentsSenderIdContext,
    filePath: unknown,
    options?: IPdfPathValidationOptions,
): Promise<IPdfValidationResult> {
    const resolvedPath = await resolveExistingReadablePdfPath(filePath, context.senderId);
    if (options?.purpose === 'opening') {
        const entry = getWorkingCopyBackingEntry(resolvedPath, context.senderId);
        if (entry) {
            const geometryValidation = await validateOpeningPdfWithGeometry(context, entry, resolvedPath);
            if (geometryValidation !== null) {
                return geometryValidation;
            }
        }
    }
    const originalBackedRead = resolveDocumentReadTransport(resolvedPath, context.senderId);
    const validator =
        options?.purpose === 'opening' ? validatePdfFileForOpening : options?.purpose === 'save' ? validatePdfFileForSave : validatePdfFile;
    return originalBackedRead?.read(validator) ?? withContentReadLease(resolvedPath, () => validator(resolvedPath));
}
