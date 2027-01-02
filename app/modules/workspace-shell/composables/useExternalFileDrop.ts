import { useEventListener } from '@vueuse/core';
import type { TDocumentRef } from '@contracts/documentRef';
import { classifyDocumentOpenError } from '@app/modules/workspace-shell/composables/document-session/classifyDocumentOpenError';
import { getDocumentWorkingCopyCapability } from '@app/utils/platformDocuments';
import { getDocumentKindFromPath, isSupportedWorkspaceDocumentPath } from '@app/utils/supportedDocumentPaths';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getFailureReceipt, type IExpectedOutcome } from '@contracts/diagnostics/failureReceipt';
import { useFailureToast } from '@app/composables/useFailureToast';

interface IUseExternalFileDropOptions {
    openPathsInAppropriateTab: (paths: TDocumentRef[]) => Promise<void>;
}

function hasExternalFilePayload(dataTransfer: DataTransfer | null) {
    if (!dataTransfer) {
        return false;
    }
    return Array.from(dataTransfer.types).includes('Files');
}

function isSoleCopyDrop(dataTransfer: DataTransfer | null) {
    if (!dataTransfer) {
        return false;
    }
    const types = Array.from(dataTransfer.types);
    if (types.includes('text/html')) {
        return true;
    }
    if (types.includes('text/uri-list')) {
        const raw = typeof dataTransfer.getData === 'function' ? dataTransfer.getData('text/uri-list') : '';
        const uris = raw
            .split(/\r?\n/u)
            .map((line) => line.trim())
            .filter((line) => line.length > 0 && !line.startsWith('#'));
        return uris.length === 0 || uris.some((uri) => !/^file:\/\//iu.test(uri));
    }
    return false;
}

function isSidebarDropArea(event: DragEvent) {
    if (typeof Element === 'undefined') {
        return false;
    }
    const target = event.target;
    if (!(target instanceof Element)) {
        return false;
    }
    return Boolean(target.closest('[data-pdf-thumbnail-drop-target]'));
}

function isToolDropArea(event: DragEvent) {
    if (typeof Element === 'undefined') {
        return false;
    }
    const target = event.target;
    if (!(target instanceof Element)) {
        return false;
    }
    return Boolean(target.closest('[data-combine-page]'));
}

async function getDroppedDocumentPaths(
    droppedFiles: File[],
    soleCopy: boolean,
    notifyRegistrationFailure: (error: unknown) => void,
    canRegister: () => boolean,
) {
    const paths: TDocumentRef[] = [];
    const ownedPaths = new Set<TDocumentRef>();
    const seen = new Set<TDocumentRef>();

    for (const file of droppedFiles) {
        if (!canRegister()) {
            break;
        }

        let droppedPaths: Array<{
            path: TDocumentRef;
            owned: boolean;
        }>;
        try {
            const { browserDocumentStore } = await import('@app/platform/browserDocumentStore');
            const kind = getDocumentKindFromPath(file.name);
            const unsavedSoleImage =
                soleCopy &&
                (kind === 'image' ||
                    (kind === 'document' && file.type.startsWith('image/') && !file.type.toLocaleLowerCase().includes('djvu')));
            const registered = unsavedSoleImage
                ? await browserDocumentStore.registerFileWithOwnership(file, { unsaved: true })
                : await browserDocumentStore.registerFileWithOwnership(file);
            droppedPaths = [
                {
                    path: registered.ref,
                    owned: registered.created,
                },
            ];
        } catch (error) {
            notifyRegistrationFailure(error);
            continue;
        }

        for (const { path, owned } of droppedPaths) {
            if (!path || seen.has(path)) {
                continue;
            }

            if (isSupportedWorkspaceDocumentPath(path)) {
                seen.add(path);
                paths.push(path);
                if (owned) {
                    ownedPaths.add(path);
                }
            } else {
                BrowserLogger.warn('external-file-drop', 'Dropped file type is unsupported', {
                    kind: 'expected',
                    code: 'unsupported-input',
                } satisfies IExpectedOutcome);
                await getDocumentWorkingCopyCapability()
                    .cleanupFile(path)
                    .catch(() => undefined);
            }
        }
    }

    return {
        paths,
        ownedPaths,
    };
}

export const useExternalFileDrop = (options: IUseExternalFileDropOptions) => {
    const { openPathsInAppropriateTab } = options;
    const { t } = useTypedI18n();
    const { presentFailureToast } = useFailureToast();
    let queue: Promise<void> = Promise.resolve();
    let lifecycleToken = 0;
    let disposed = false;

    function notifyRegistrationFailure(error: unknown) {
        const failure = BrowserLogger.error(
            'external-file-drop',
            'Failed to register dropped file',
            error,
            getFailureReceipt(error) ?? { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
        );
        presentFailureToast({
            failure,
            title: t('errors.file.open'),
            description: classifyDocumentOpenError(error, null, t),
        });
    }

    async function processDroppedPaths(paths: TDocumentRef[], ownedPaths: Set<TDocumentRef>, tokenAtSchedule: number) {
        if (disposed || tokenAtSchedule !== lifecycleToken) {
            return;
        }

        try {
            await openPathsInAppropriateTab(paths);
        } catch (error) {
            await Promise.allSettled(Array.from(ownedPaths, (path) => getDocumentWorkingCopyCapability().cleanupFile(path)));
            throw error;
        }
    }

    function shouldHandleDropEvent(event: DragEvent) {
        if (disposed) {
            return false;
        }
        if (isSidebarDropArea(event)) {
            return false;
        }
        if (isToolDropArea(event)) {
            return false;
        }
        return hasExternalFilePayload(event.dataTransfer);
    }

    function enqueueDroppedFiles(files: File[], soleCopy: boolean) {
        if (files.length === 0) {
            return;
        }

        const tokenAtSchedule = lifecycleToken;
        queue = queue
            .catch(() => {
                // Keep the queue flowing after a single file-open failure.
            })
            .then(async () => {
                const registration = await getDroppedDocumentPaths(
                    files,
                    soleCopy,
                    notifyRegistrationFailure,
                    () => !disposed && tokenAtSchedule === lifecycleToken,
                );
                if (disposed || tokenAtSchedule !== lifecycleToken) {
                    await Promise.allSettled(
                        Array.from(registration.ownedPaths, (path) => getDocumentWorkingCopyCapability().cleanupFile(path)),
                    );
                    return;
                }
                if (registration.paths.length === 0) {
                    return;
                }
                await processDroppedPaths(registration.paths, registration.ownedPaths, tokenAtSchedule);
            })
            .catch((error) => {
                const failure = BrowserLogger.error(
                    'external-file-drop',
                    'Failed to process dropped files',
                    error,
                    getFailureReceipt(error) ?? { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
                );
                presentFailureToast({
                    failure,
                    title: t('errors.file.open'),
                    description: classifyDocumentOpenError(error, null, t),
                });
            });
    }

    const stopDragOver = useEventListener(
        typeof window !== 'undefined' ? window : undefined,
        'dragover',
        (event: DragEvent) => {
            if (!shouldHandleDropEvent(event)) {
                return;
            }

            event.preventDefault();
            if (event.dataTransfer) {
                event.dataTransfer.dropEffect = 'copy';
            }
        },
        { capture: true },
    );

    const stopDrop = useEventListener(
        typeof window !== 'undefined' ? window : undefined,
        'drop',
        (event: DragEvent) => {
            if (!shouldHandleDropEvent(event)) {
                return;
            }

            event.preventDefault();
            enqueueDroppedFiles(Array.from(event.dataTransfer?.files ?? []), isSoleCopyDrop(event.dataTransfer));
        },
        { capture: true },
    );

    function cleanup() {
        if (disposed) {
            return;
        }
        disposed = true;
        lifecycleToken += 1;
        queue = Promise.resolve();
        stopDragOver();
        stopDrop();
    }

    return { cleanup };
};
