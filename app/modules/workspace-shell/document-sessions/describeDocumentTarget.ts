import type { TDocumentRef } from '@contracts/documentRef';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import type { IRecentFile } from '@contracts/shared';
import type { IWorkspaceDocumentTarget } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentSnapshot';
import type { IWorkspaceOpenRequest } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { getDocumentRefBaseName } from '@app/utils/documentRef';

type TDocumentTargetSource = TDocumentRef | TOpenFileResult | IRecentFile;

function isOpenFileResult(target: TDocumentTargetSource): target is TOpenFileResult {
    return typeof target === 'object' && 'kind' in target;
}

function isRecentFile(target: TDocumentTargetSource): target is IRecentFile {
    return typeof target === 'object' && 'fileName' in target && 'timestamp' in target;
}

function isDjvuDocumentPath(path: TDocumentRef | null | undefined, fileName: string | null) {
    return /\.djvu?$/iu.test(fileName ?? path ?? '');
}

/** Names the document an open is about to present, for the tab while it opens. */
export function describeDocumentTarget(target: TDocumentTargetSource): IWorkspaceDocumentTarget {
    if (typeof target === 'string') {
        const fileName = getDocumentRefBaseName(target);
        return {
            fileName,
            originalPath: target,
            isDjvu: isDjvuDocumentPath(target, fileName),
        };
    }

    if (isRecentFile(target)) {
        const fileName = target.fileName || getDocumentRefBaseName(target.originalPath);
        return {
            fileName,
            originalPath: target.originalPath,
            isDjvu: isDjvuDocumentPath(target.originalPath, fileName),
        };
    }

    if (isOpenFileResult(target)) {
        const sourcePath = target.originalPath || (target.kind === 'pdf' ? target.workingPath : null);
        return {
            fileName: getDocumentRefBaseName(sourcePath),
            originalPath: target.originalPath,
            isDjvu: target.kind === 'djvu',
        };
    }

    return {};
}

/**
 * The open transaction for an already resolved file: a recovery reopens what
 * the tab owned. Its page shape is the source's, unless the working copy's
 * pages need not match the source's: a recovered, decrypted or generated copy
 * is read itself, and a file still waiting for its password has none yet.
 * A generated or recovered PDF is open once its pages load: a generated one
 * may open behind a full-page tool, and a restored tab that is not shown
 * paints when it is; restoring waits for the shown tab's pixels itself.
 */
export function describeOpenResult(result: TOpenFileResult): IWorkspaceOpenRequest {
    const pageShapeSource =
        result.kind !== 'pdf'
            ? null
            : result.recoveryDirtyBaseline === true || result.wasEncrypted === true || result.isGenerated === true
              ? result.workingPath
              : undefined;
    return {
        kind: result.kind === 'pdf' && result.recoveryDirtyBaseline === true ? 'restore' : 'open',
        target: describeDocumentTarget(result),
        acceptDocumentWithoutVisual: result.kind === 'pdf' && (result.isGenerated === true || result.recoveryDirtyBaseline === true),
        ...(pageShapeSource === undefined ? {} : { pageShapeSource }),
    };
}
