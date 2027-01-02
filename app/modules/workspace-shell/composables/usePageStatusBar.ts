import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { useFailureToast } from '@app/composables/useFailureToast';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { ComputedRef, Ref } from 'vue';
import type { TPdfSource } from '@app/types/pdfUi';
import type { TDocumentRef } from '@contracts/documentRef';
import { parseDocumentRef } from '@contracts/documentRef';
import { getDocumentRefBaseName, getDocumentRefDisplayLabel, isBrowserDocumentRef } from '@app/utils/documentRef';
import { formatBytes } from '@app/utils/formatters';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';
import { getDocumentFilesCapability, getDocumentWindowCapability } from '@app/utils/platformDocuments';
import { isPathPdfSource as isNativePathPdfSource } from '@app/modules/pdf-viewer/public/documentSession';

import type { TSaveDotState } from '@app/types/workspaceExpose';
export type { TSaveDotState } from '@app/types/workspaceExpose';
type TReadableRef<T> = ComputedRef<T> | Ref<T>;

interface IPageStatusBarDeps {
    hasDocument: Ref<boolean>;
    pdfSrc: Ref<TPdfSource | null>;
    pdfData: Ref<Uint8Array | null>;
    originalPath: TReadableRef<TDocumentRef | null>;
    workingCopyPath: Ref<TDocumentRef | null>;
    effectiveZoom: Ref<number>;
    knownFileSizeBytes?: TReadableRef<number | null> | undefined;
    isDocumentVisualPending?: TReadableRef<boolean> | undefined;
    canSave: Ref<boolean>;
    hasUnsavedChanges?: TReadableRef<boolean> | undefined;
    isAnySaving: Ref<boolean>;
    isWaitingForOriginalCheck?: TReadableRef<boolean> | undefined;
    isHistoryBusy: Ref<boolean>;
    /** Set while the last save attempt on this document failed. */
    hasSaveFailure: TReadableRef<boolean>;
    handleSave: () => Promise<unknown>;
}

export const usePageStatusBar = (deps: IPageStatusBarDeps) => {
    const {
        hasDocument,
        pdfSrc,
        pdfData,
        originalPath,
        workingCopyPath,
        effectiveZoom,
        knownFileSizeBytes,
        isDocumentVisualPending,
        canSave,
        hasUnsavedChanges,
        isAnySaving,
        isWaitingForOriginalCheck,
        isHistoryBusy,
        hasSaveFailure,
        handleSave,
    } = deps;
    const { t, locale } = useTypedI18n();
    const { presentFailureToast } = useFailureToast();
    const documentFiles = getDocumentFilesCapability();
    const statusFileName = computed(() => {
        const path = originalPath.value ?? workingCopyPath.value;
        return getDocumentRefBaseName(path) ?? t('status.noFileOpen');
    });
    const statusFilePath = computed(() => {
        const path = originalPath.value ?? workingCopyPath.value;
        return getDocumentRefDisplayLabel(path) ?? t('status.noFileOpen');
    });
    const statusShowInFolderPath = computed(() => {
        const path = originalPath.value ?? workingCopyPath.value;
        if (typeof path !== 'string') {
            return null;
        }

        const normalizedPath = path.trim();
        return normalizedPath.length > 0 ? parseDocumentRef(normalizedPath) : null;
    });
    const inMemoryFileSizeBytes = computed(() => {
        if (pdfData.value) {
            return pdfData.value.byteLength;
        }
        if (isNativePathPdfSource(pdfSrc.value)) {
            return pdfSrc.value.size;
        }
        return null;
    });
    const measurableFilePath = computed(() => {
        if (isDocumentVisualPending?.value || inMemoryFileSizeBytes.value !== null) {
            return null;
        }
        // Renderer file I/O is authorized only for the adopted managed copy.
        // The original path may intentionally outlive the visual during close
        // so it can label Recent/status UI, but it must never trigger file:stat.
        const path = workingCopyPath.value;
        return typeof path === 'string' && path.trim().length > 0 ? path : null;
    });
    const statFileSizeBytes = ref<number | null>(null);
    watch(
        measurableFilePath,
        async (path, _, onCleanup) => {
            if (!path) {
                statFileSizeBytes.value = null;
                return;
            }
            let cancelled = false;
            onCleanup(() => {
                cancelled = true;
            });
            try {
                const { size } = await documentFiles.statFile(path);
                if (cancelled || measurableFilePath.value !== path) {
                    return;
                }
                statFileSizeBytes.value = size;
            } catch {
                if (cancelled || measurableFilePath.value !== path) {
                    return;
                }
                statFileSizeBytes.value = null;
            }
        },
        { immediate: true },
    );
    const statusFileSizeBytes = computed(() => inMemoryFileSizeBytes.value ?? knownFileSizeBytes?.value ?? statFileSizeBytes.value);
    // With no document or while an open's first page has not painted yet,
    // keep metrics and save state quiet so they land together with the page.
    const statusFileSizeLabel = computed(() => {
        if (!hasDocument.value || isDocumentVisualPending?.value) {
            return '';
        }
        if (statusFileSizeBytes.value === null) {
            return t('status.fileSizeUnknown');
        }
        return t('status.fileSizeValue', {
            size: formatBytes(statusFileSizeBytes.value, {
                t,
                locale: locale.value,
            }),
        });
    });
    const statusZoomLabel = computed(() => {
        if (!hasDocument.value || isDocumentVisualPending?.value) {
            return '';
        }
        return t('status.zoomValue', { zoom: Math.round(effectiveZoom.value * 100) });
    });
    const statusSaveDotState = computed<TSaveDotState>(() => {
        if (!pdfSrc.value || isDocumentVisualPending?.value) {
            return 'idle';
        }
        if (isAnySaving.value) {
            return 'saving';
        }
        // A failed save outranks the dirty flag: a document can look clean
        // after a rejected save and still hold unwritten changes.
        if (hasSaveFailure.value) {
            return 'failed';
        }
        if (canSave.value || hasUnsavedChanges?.value === true) {
            return 'dirty';
        }
        return 'clean';
    });
    const statusSaveDotCanSave = computed(
        () =>
            !!pdfSrc.value &&
            !isDocumentVisualPending?.value &&
            (canSave.value || statusSaveDotState.value === 'failed') &&
            !isAnySaving.value &&
            !isHistoryBusy.value,
    );
    const statusSaveDotTooltip = computed(() => {
        if (statusSaveDotState.value === 'idle') {
            return t('status.noFileOpen');
        }
        if (statusSaveDotState.value === 'saving') {
            return isWaitingForOriginalCheck?.value ? t('status.checkingOriginalFile') : t('status.savingChanges');
        }
        if (statusSaveDotState.value === 'failed') {
            return t('status.saveFailed');
        }
        if (statusSaveDotState.value === 'dirty') {
            return canSave.value ? t('status.unsavedChanges') : t('tabs.unsavedChanges');
        }
        return t('status.allSaved');
    });
    const statusSaveDotAriaLabel = computed(() => {
        if (statusSaveDotState.value === 'failed') {
            return t('status.saveFailed');
        }
        if (statusSaveDotState.value === 'dirty') {
            return canSave.value ? t('status.saveChanges') : t('tabs.unsavedChanges');
        }
        if (statusSaveDotState.value === 'saving') {
            return isWaitingForOriginalCheck?.value ? t('status.checkingOriginalFile') : t('status.savingChanges');
        }
        if (statusSaveDotState.value === 'clean') {
            return t('status.allSaved');
        }
        return t('status.noFileOpen');
    });
    // A document the browser stores has no folder; the Chrome extension saves
    // it to Downloads and shows it there instead.
    const statusShowsInDownloads = computed(() => isBrowserDocumentRef(statusShowInFolderPath.value) && isBrowserExtensionPage());
    const statusCanShowInFolder = computed(() => {
        const path = statusShowInFolderPath.value;
        return path !== null && (!isBrowserDocumentRef(path) || statusShowsInDownloads.value);
    });
    const statusShowInFolderLabel = computed(() => {
        const path = statusShowInFolderPath.value;
        if (statusShowsInDownloads.value) {
            return t('status.showInDownloads');
        }
        if (statusCanShowInFolder.value) {
            return t('status.showInFolder');
        }
        return path && isBrowserDocumentRef(path) ? t('status.showInFolderUnavailableWeb') : t('status.noFileOpen');
    });

    async function handleStatusSaveClick() {
        if (!statusSaveDotCanSave.value) {
            return;
        }
        await handleSave();
    }

    async function handleStatusShowInFolderClick() {
        const path = statusShowInFolderPath.value;
        if (!path || !statusCanShowInFolder.value) {
            return;
        }

        try {
            if (!(await getDocumentWindowCapability().showItemInFolder(path))) {
                throw new Error('File manager did not reveal the file');
            }
        } catch (error) {
            BrowserLogger.warn('workspace', 'Status-bar reveal failed', error);
            presentFailureToast({
                ...captureFailureForPresentation({
                    code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                    local: { source: 'workspace', message: 'Status-bar reveal failed', cause: error },
                }),
                title: t('errors.workspace.revealInFolderFailed'),
            });
        }
    }

    return {
        statusFileName,
        statusFilePath,
        statusFileSizeLabel,
        statusZoomLabel,
        statusCanShowInFolder,
        statusShowInFolderTooltip: statusShowInFolderLabel,
        statusShowInFolderAriaLabel: statusShowInFolderLabel,
        statusSaveDotState,
        statusSaveDotCanSave,
        statusSaveDotTooltip,
        statusSaveDotAriaLabel,
        handleStatusSaveClick,
        handleStatusShowInFolderClick,
    };
};
