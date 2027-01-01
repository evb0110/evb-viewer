import type { ITextExportOptions } from '@app/utils/ocr/loadOcrText';
import type { IPdfDocument } from '@app/types/pdfDocument';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { useOcrErrorLocalizer } from '@app/composables/useOcrErrorLocalizer';
import { hasRtlOcrLanguage } from '@app/utils/ocr/hasRtlOcrLanguage';
import { exportTextAsDocx } from '@app/utils/exportTextAsDocx';

export const useDocxExport = () => {
    const { t } = useTypedI18n();
    const toast = useToast();
    const { localizeOcrError } = useOcrErrorLocalizer();

    const isExportingDocx = ref(false);
    const docxExportError = ref<string | null>(null);
    let activeAbortController: AbortController | null = null;

    function cancelDocxExport() {
        activeAbortController?.abort(new DOMException('DOCX export was canceled.', 'AbortError'));
    }

    async function exportDocx(params: {
        workingCopyPath: TDocumentRef | null;
        documentRevisionToken: TDocumentRevisionToken | null;
        pdfDocument: IPdfDocument | null;
        selectedLanguages?: string[];
        textOptions?: ITextExportOptions;
    }) {
        if (activeAbortController !== null) {
            return false;
        }

        const selectedLanguages = params.selectedLanguages ?? [];
        docxExportError.value = null;
        const abortController = new AbortController();
        activeAbortController = abortController;

        try {
            const hasRtl = hasRtlOcrLanguage(selectedLanguages);
            return await exportTextAsDocx({
                workingCopyPath: params.workingCopyPath,
                documentRevisionToken: params.documentRevisionToken,
                pdfDocument: params.pdfDocument,
                signal: abortController.signal,
                onExportStarted: () => {
                    if (activeAbortController === abortController) {
                        isExportingDocx.value = true;
                    }
                },
                hasRtl,
                ...(params.textOptions ? { textOptions: params.textOptions } : {}),
                buildDocxChunks: async (...args) => {
                    const { createDocxFromTextChunks } = await import('@app/utils/docxStreaming');
                    return createDocxFromTextChunks(...args);
                },
                t,
                toast,
                setError: (message) => {
                    docxExportError.value = message;
                },
                localizeError: (error) => localizeOcrError(error, 'errors.ocr.exportDocx'),
            });
        } finally {
            if (activeAbortController === abortController) {
                activeAbortController = null;
                isExportingDocx.value = false;
            }
        }
    }

    function clearDocxExportError() {
        docxExportError.value = null;
    }

    if (getCurrentScope()) {
        onScopeDispose(() => {
            activeAbortController?.abort(new DOMException('DOCX export was canceled.', 'AbortError'));
        });
    }

    return {
        isExportingDocx,
        docxExportError,
        exportDocx,
        cancelDocxExport,
        clearDocxExportError,
    };
};
