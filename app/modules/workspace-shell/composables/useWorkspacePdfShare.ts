import { computed, onScopeDispose, shallowRef, watch, type Ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TRunWithDocumentOperationLease } from '@app/types/documentOperationKind';
import type { getDocumentPdfSharer } from '@app/utils/platformDocuments';
import type { createPrintableSourceDataResolver } from '@app/modules/workspace-shell/composables/createPrintableSourceDataResolver';

interface IWorkspacePdfShareOptions {
    share: ReturnType<typeof getDocumentPdfSharer>;
    fileName: Readonly<Ref<string | null>>;
    workingCopyPath: Readonly<Ref<TDocumentRef | null>>;
    activeTabId: Readonly<Ref<string | undefined>>;
    wasEncrypted: Readonly<Ref<boolean | undefined>>;
    prepareDrafts: () => Promise<boolean>;
    hasAnnotationDrafts: () => boolean;
    runWithDocumentOperationLease: TRunWithDocumentOperationLease;
    readMutationFrontier: () => string | null;
    createPrintableSourceBlob: ReturnType<typeof createPrintableSourceDataResolver>['createPrintableSourceBlob'];
    reportFailure: (cause: unknown) => void;
}

export function useWorkspacePdfShare(options: IWorkspacePdfShareOptions) {
    const { share, workingCopyPath } = options;
    // A password-protected file's working copy is decrypted. Neither opening
    // it nor acknowledging the Save warning permits sharing it in clear text.
    const sharePdfAvailable = computed(() => Boolean(share) && options.wasEncrypted.value === false);
    const active = shallowRef<AbortController | 'handed-off'>();
    const isSharingPdf = computed(() => active.value !== undefined);
    const canCancelSharePdf = computed(() => active.value instanceof AbortController);
    const cancelSharePdf = () => {
        if (active.value instanceof AbortController) {
            active.value.abort();
        }
    };
    // A tab can remain mounted with the same PDF after another tab takes focus.
    watch([workingCopyPath, options.activeTabId], cancelSharePdf, { flush: 'sync' });
    onScopeDispose(cancelSharePdf);

    async function handleSharePdf() {
        if (!share || !sharePdfAvailable.value || !workingCopyPath.value || !options.activeTabId.value || active.value) {
            return;
        }
        const name = options.fileName.value || 'document.pdf';
        active.value = new AbortController();
        const { signal } = active.value;
        try {
            await options.runWithDocumentOperationLease('share-pdf', async (holder) => {
                signal.throwIfAborted();
                // Flushing saves only the drafts present at its start. A clean
                // note can become dirty while a different note is saving.
                if (!(await options.prepareDrafts()) || options.hasAnnotationDrafts()) {
                    throw new Error('Could not prepare annotation drafts for sharing');
                }
                signal.throwIfAborted();
                const frontier = options.readMutationFrontier();
                const source = await options.createPrintableSourceBlob({ signal, holder });
                if (!source) {
                    throw new Error('Missing PDF snapshot for sharing');
                }
                try {
                    // The lease protects byte revisions. New note drafts and
                    // bookmark edits can still arrive while a large PDF streams.
                    const assertCurrent = async () => {
                        await source.assertCurrent?.();
                        signal.throwIfAborted();
                        if (!sharePdfAvailable.value || options.readMutationFrontier() !== frontier) {
                            throw new Error('PDF changed during sharing');
                        }
                    };
                    await assertCurrent();
                    const beforeHandoff = async () => {
                        await assertCurrent();
                        // Native verification and the chooser are one irreversible
                        // operation. Stop offering cancellation before starting it.
                        active.value = 'handed-off';
                    };
                    await share(name, source.blob, beforeHandoff, signal);
                } finally {
                    await source.dispose();
                }
            });
        } catch (error) {
            // Dismissing the chooser is not a transport error. A stale clean
            // revision can throw AbortError even though the user did not cancel.
            if (!signal.aborted) {
                options.reportFailure(error);
            }
        } finally {
            active.value = undefined;
        }
    }

    return { sharePdfAvailable, isSharingPdf, canCancelSharePdf, handleSharePdf, cancelSharePdf };
}
