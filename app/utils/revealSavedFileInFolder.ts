import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { TTranslateFn } from '@i18n-app';
import {
    createFailureToastPresenter,
    type IFailurePresentation,
    type IFailureToastAction,
    type IFailureToastTarget,
} from '@app/composables/useFailureToast';
import { BrowserLogger } from '@app/utils/browserLogger';
import { isBrowserDocumentRef } from '@app/utils/documentRef';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { getDocumentWindowCapability } from '@app/utils/platformDocuments';

// Export-success toasts carry a Reveal action, so give the reader longer than the 5s default; hovering pauses either way.
export const REVEAL_TOAST_DURATION_MS = 8_000;

export interface IRevealSavedFileOptions {
    t: TTranslateFn;
    toast?: IFailureToastTarget;
    presentFailureToast?: (presentation: IFailurePresentation) => void;
    logScope?: string;
    logMessage?: string;
}

export function resolveRevealableSavedFilePath(path: TDocumentRef | string | null | undefined): TDocumentRef | null {
    if (typeof path !== 'string' || path.trim().length === 0) {
        return null;
    }
    const parsed = parseDocumentRef(path);
    return parsed !== null && !isBrowserDocumentRef(parsed) ? parsed : null;
}

export function revealSavedFileInFolder(path: TDocumentRef, options: IRevealSavedFileOptions) {
    return performSavedFileAction(path, options, false);
}

async function performSavedFileAction(path: TDocumentRef, options: IRevealSavedFileOptions, open: boolean) {
    const logScope = options.logScope ?? 'workspace';
    const logMessage = open ? 'Opening saved file failed' : (options.logMessage ?? 'Saved-file reveal failed');
    try {
        const windowCapability = getDocumentWindowCapability();
        if (!(await (open ? windowCapability.openExport(path) : windowCapability.showItemInFolder(path)))) {
            throw new Error(logMessage);
        }
        return true;
    } catch (error) {
        BrowserLogger.warn(logScope, logMessage, error);
        const presentFailure =
            options.presentFailureToast ?? (options.toast ? createFailureToastPresenter(options.toast, options.t) : null);
        presentFailure?.({
            ...captureFailureForPresentation({
                code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                local: { source: logScope, message: logMessage, cause: error },
            }),
            title: options.t(open ? 'errors.file.open' : 'errors.workspace.revealInFolderFailed'),
        });
        return false;
    }
}

export function createSavedFileActions(
    path: TDocumentRef | string | null | undefined,
    options: IRevealSavedFileOptions,
): IFailureToastAction[] | null {
    const revealPath = resolveRevealableSavedFilePath(path);
    if (!revealPath) {
        return null;
    }
    return [
        {
            label: options.t('textReview.open'),
            color: 'primary',
            variant: 'soft',
            icon: 'i-ph-arrow-square-out',
            onClick: () => {
                void performSavedFileAction(revealPath, options, true);
            },
        },
        {
            label: options.t('status.showInFolder'),
            icon: 'i-ph-folder-open',
            color: 'neutral',
            variant: 'outline',
            onClick: () => {
                void revealSavedFileInFolder(revealPath, options);
            },
        },
    ];
}
