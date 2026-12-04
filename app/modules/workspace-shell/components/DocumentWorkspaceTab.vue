<template>
    <div
        class="workspace-host"
        :data-workspace-active="isActive ? 'true' : 'false'"
        :data-workspace-render-active="isRenderActive ? 'true' : 'false'"
        :data-workspace-tab-id="tabId"
    >
        <!-- The workspace needs the browser (rendering sessions, frames), so the
        prerendered page holds only Start; the workspace mounts behind it once
        the page is live. -->
        <ClientOnly v-if="crashDescription === null">
            <DocumentWorkspace
                :key="renderKey"
                :tab-id="tabId"
                :is-active="isActive"
                :is-render-active="isRenderActive"
                :is-tab-transition-busy="isTabTransitionBusy"
                :document-session="documentSession"
                :is-fullscreen="isFullscreen"
                :fullscreen-supported="fullscreenSupported"
                :is-workspace-layout-resizing="isWorkspaceLayoutResizing"
                @open-in-new-tab="emit('open-in-new-tab', $event)"
                @request-close-tab="emit('request-close-tab')"
                @open-settings="emit('open-settings')"
                @toggle-fullscreen="emit('toggle-fullscreen')"
            />
        </ClientOnly>
        <DocumentWorkspaceFailurePanel
            v-else
            :description="crashDescription"
            @close="emit('request-close-tab')"
            @retry="retry"
        />
        <!-- The tab's only Start page. It is not part of the workspace chunk,
        so it paints while the workspace loads; every action on it goes through
        the tab's controller to the mounted workspace. The host owns its lifetime,
        so returning to Start restores its state without mounting it again. -->
        <div
            v-show="isStartVisible"
            class="workspace-host__start"
        >
            <PdfEmptyState
                :recent-files="recentFiles"
                :recent-files-resolved="recentFilesResolved"
                :recent-files-error="recentFilesError"
                :open-in-progress="isOpening"
                :is-recent-open-ready="isRecentOpenReady"
                :is-visible="isStartVisible && isRenderActive"
                :start-section="startSection"
                can-combine-files
                :open-combine-result="(result) => withWorkspace((workspace) => workspace.handleOpenFileWithResult(result))"
                @update:start-section="emit('update:start-section', $event)"
                @open-file="openPicked(() => platformDocuments.getDocumentPickerCapability().openDocumentDialog())"
                @press-recent="pressRecentFile"
                @open-recent="openRecentFile"
                @remove-recent="removeRecentFile"
                @reveal-recent="revealRecentFile"
                @clear-recent="clearRecentFiles"
                @retry-recent="retryRecentFiles"
            />
        </div>
        <div
            v-if="extensionLaunchCard"
            class="workspace-host__loading"
            data-testid="extension-launch-progress"
        >
            <PdfOpenBatchProgress
                :title="extensionLaunchCard.title"
                :subtitle="extensionLaunchCard.subtitle"
                :detail="extensionLaunchCard.detail"
                :percent="extensionLaunchCard.percent"
                :eta-text="extensionLaunchCard.etaText"
                :primary-action-label="extensionLaunchCard.canOpenInChrome ? t('browserExtension.openInChrome') : null"
                :primary-action-loading="extensionLaunchCard.isOpeningInChrome"
                :secondary-action-label="t('common.cancel')"
                @primary-action="handleExtensionLaunchOpenInChrome"
                @secondary-action="handleExtensionLaunchCancel"
            />
        </div>
        <div
            v-if="isOpening"
            class="workspace-host__opening-progress"
        >
            <AppProgressBar
                variant="edge"
                :aria-label="t('common.loading')"
            />
        </div>
        <div
            v-if="showOpeningIndicator"
            class="workspace-host__opening-indicator"
            data-testid="document-opening-indicator"
            role="status"
            aria-live="polite"
        >
            <div class="workspace-host__opening-card">
                <div class="workspace-host__opening-header">
                    <span
                        class="workspace-host__opening-spinner animate-spin motion-reduce:animate-none"
                        aria-hidden="true"
                    />
                    <span class="workspace-host__opening-label">{{ openingIndicatorLabel }}</span>
                </div>
                <div
                    class="workspace-host__opening-skeleton"
                    aria-hidden="true"
                >
                    <div class="workspace-host__opening-line workspace-host__opening-line--title" />
                    <div class="workspace-host__opening-line" />
                    <div class="workspace-host__opening-line" />
                    <div class="workspace-host__opening-line workspace-host__opening-line--short" />
                </div>
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import {captureFailureForPresentation} from '@app/utils/failureReporter';
import {useFailureToast} from '@app/composables/useFailureToast';
import {BrowserLogger} from '@app/utils/browserLogger';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TOpenFileResult} from '@contracts/electronApiDocuments';
import type {IRecentFile} from '@contracts/shared';
import type {TStartSection} from '@app/types/startSection';
import type {IWorkspaceExpose} from '@app/types/workspaceExpose';
import {PdfEmptyState, PdfOpenBatchProgress} from '@app/modules/pdf-viewer/public/component-exports/pdfEmptyState';
import {takePendingBrowserExtensionLaunch, type IBrowserExtensionLaunchHandle} from '@app/platform/browserExtensionLaunch';
import {formatBytes} from '@app/utils/formatters';
import {formatEtaDuration} from '@app/utils/progressFormatting';
import {describeDocumentTarget, describeOpenResult} from '@app/modules/workspace-shell/document-sessions/describeDocumentTarget';
import DocumentWorkspaceFailurePanel from '@app/modules/workspace-shell/components/DocumentWorkspaceFailurePanel.vue';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import {handleDocumentWorkspaceCrash} from '@app/modules/workspace-shell/checkpoint/handleDocumentWorkspaceCrash';
import {describeRefusedDocumentOpen} from '@app/modules/workspace-shell/composables/document-session/classifyDocumentOpenError';
import type {
    IWorkspaceDocumentController,
    IWorkspaceOpenRequest,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {useWorkspaceRestoreTracker} from '@app/modules/workspace-shell/composables/useWorkspaceRestoreTracker';
import {openRecentFileKey} from '@app/modules/workspace-shell/composables/useTabsShellBindings';
import {useRecentFiles} from '@app/composables/useRecentFiles';
import * as platformDocuments from '@app/utils/platformDocuments';
import {onDocumentPickerSelection} from '@app/utils/documentPickerSelection';
import {getErrorMessage} from '@app/utils/error';
import {
    readPdfPageShape,
    type IPdfPageShapeRead,
} from '@app/modules/workspace-shell/composables/document-session/resolvePdfOpeningGeometry';

const DocumentWorkspace = defineAsyncComponent(() => import('@app/modules/workspace-shell/components/DocumentWorkspace.vue'));

const {documentSession, tabId} = defineProps<{
    tabId: string;
    isActive: boolean;
    isRenderActive: boolean;
    isTabTransitionBusy: boolean;
    documentSession: IWorkspaceDocumentController;
    startSection: TStartSection;
    isFullscreen: boolean;
    fullscreenSupported: boolean;
    isWorkspaceLayoutResizing: boolean;
}>();
const emit = defineEmits<{
    'update:start-section': [section: TStartSection];
    'open-in-new-tab': [result: TDocumentRef | TOpenFileResult];
    'request-close-tab': [];
    'open-settings': [];
    'toggle-fullscreen': [];
}>();
const {t, locale} = useTypedI18n();
const {presentFailureToast} = useFailureToast();
const workspaceRestoreTracker = useWorkspaceRestoreTracker();
const {
    recentFiles,
    isResolved: recentFilesResolved,
    error: recentFilesError,
    loadRecentFiles,
    retryRecentFiles,
    removeRecentFile,
    clearRecentFiles,
} = useRecentFiles();
const openRecent = inject(openRecentFileKey, (_path: TDocumentRef, open: () => Promise<boolean>) => open());
const crashDescription = ref<string | null>(null);
const renderKey = ref(0);
const extensionLaunchOwner = Symbol('extension-launch-tab');
const activeExtensionLaunch = shallowRef<IBrowserExtensionLaunchHandle | null>(takePendingBrowserExtensionLaunch(extensionLaunchOwner));

const snapshot = computed(() => documentSession.snapshot.value);
const documentView = computed(() => documentSession.getView(tabId));
const extensionLaunchCard = computed(() => {
    const snap = activeExtensionLaunch.value?.snapshot.value;
    if (!snap || !snap.isDownloading) {
        return null;
    }
    const format = {t, locale: locale.value};
    const detail =
        snap.progress.totalBytes !== null
            ? t('browserExtension.downloadingProgress', {
                  received: formatBytes(snap.progress.receivedBytes, format),
                  total: formatBytes(snap.progress.totalBytes, format),
              })
            : snap.progress.receivedBytes > 0
              ? t('browserExtension.downloadingBytes', {
                    received: formatBytes(snap.progress.receivedBytes, format),
                })
              : t('browserExtension.connecting');
    const eta = formatEtaDuration(snap.progress.estimatedRemainingMs);
    return {
        title: t('browserExtension.downloadingTitle', {fileName: snap.fileName}),
        subtitle: snap.host,
        detail,
        percent: snap.progress.percent,
        etaText: eta ? t('emptyState.preparingBatchEta', {eta}) : null,
        canOpenInChrome: Boolean(snap.sourceUrl),
        isOpeningInChrome: snap.isOpeningInChrome,
    };
});

function handleExtensionLaunchCancel() {
    activeExtensionLaunch.value?.cancel();
}

function handleExtensionLaunchOpenInChrome() {
    void activeExtensionLaunch.value?.openInChrome();
}

if (activeExtensionLaunch.value) {
    const launch = activeExtensionLaunch.value;
    let launchTransactionId: string | null = null;
    let handedOffToWorkspace = false;

    watch(
        () => launch.snapshot.value.fileName,
        (fileName) => {
            if (launchTransactionId && snapshot.value.activeTransaction?.id === launchTransactionId) {
                documentSession.setOpeningLabel(fileName);
            }
        },
    );

    watch(
        () => snapshot.value.activeTransaction?.id,
        (activeId) => {
            if (launchTransactionId && !handedOffToWorkspace && activeId !== launchTransactionId) {
                activeExtensionLaunch.value = null;
                launch.abort(extensionLaunchOwner);
            }
        },
    );

    onUnmounted(() => {
        if (!handedOffToWorkspace) {
            launch.abort(extensionLaunchOwner);
        }
    });

    const initial = launch.snapshot.value;
    documentSession.runOpen(
        {
            kind: 'open',
            target: {
                originalPath: null,
                fileName: initial.fileName,
                isDjvu: initial.isDjvu,
            },
        },
        async (_shape, transactionId) => {
            launchTransactionId = transactionId;
            let documentRef: TDocumentRef | null;
            try {
                documentRef = await launch.document;
            } catch {
                activeExtensionLaunch.value = null;
                if (snapshot.value.activeTransaction?.id === transactionId) {
                    documentSession.markFailed({
                        title: t('browserExtension.openFailedTitle'),
                        message: t('browserExtension.openFailedDescription'),
                        fileName: launch.snapshot.value.fileName,
                        failure: null,
                    });
                }
                return null;
            }
            activeExtensionLaunch.value = null;
            if (!documentRef || snapshot.value.activeTransaction?.id !== transactionId) {
                if (documentRef) {
                    launch.markOpenFailed(documentRef, extensionLaunchOwner);
                }
                return null;
            }
            handedOffToWorkspace = true;
            const opened = await withWorkspace((workspace) =>
                snapshot.value.activeTransaction?.id === transactionId
                    ? workspace.handleOpenFileDirectWithPersist(documentRef)
                    : Promise.resolve(false),
            ).catch(() => false);
            if (opened) {
                launch.markOpened(documentRef, extensionLaunchOwner);
            } else {
                launch.markOpenFailed(documentRef, extensionLaunchOwner);
            }
            return null;
        },
    );
}
const isOpening = computed(() => {
    const transaction = snapshot.value.activeTransaction;
    return transaction !== null && transaction.kind !== 'close';
});
const showOpeningIndicator = computed(
    () => isOpening.value && !extensionLaunchCard.value && !documentView.value?.toolbarSnapshot.value.initialVisualReady,
);
const openingIndicatorLabel = computed(() => {
    const fileName = snapshot.value.openingLabel ?? snapshot.value.activeTransaction?.target?.fileName ?? null;
    return fileName ? t('emptyState.openingFile', {name: fileName}) : t('emptyState.openingDocument');
});
// Start belongs to a tab without a document on screen, including one whose
// open just failed. A tab that owns a document, is opening or closing one, or
// is about to receive a transferred document does not show it.
const isStartVisible = computed(() => {
    const phase = snapshot.value.phase;
    const toolbar = documentView.value?.toolbarSnapshot.value;
    return (
        (phase === 'empty' || phase === 'failed') &&
        !isOpening.value &&
        !toolbar?.hasPdf &&
        !toolbar?.isDjvuMode &&
        !workspaceRestoreTracker.has(tabId)
    );
});
function isRecentOpenReady(file: IRecentFile) {
    return snapshot.value.activeTransaction?.target?.originalPath !== file.originalPath;
}

// A mounted workspace runs the command in the click's own call, so page
// commands that follow it queue behind the open; otherwise the command waits
// for the workspace to mount.
function withWorkspace(run: (workspace: IWorkspaceExpose) => Promise<boolean>) {
    const workspace = documentView.value?.mountedWorkspace.value;
    return workspace
        ? run(workspace)
        : (documentView.value?.whenMounted() ?? Promise.resolve(null)).then((mounted) => (mounted ? run(mounted) : false));
}

// The page's shape is asked for when a Recent row is pressed; main answers a
// file it has read before before the button is released, so the open claims
// the tab with its page skeleton. Only the click of that press uses it.
let pressedRecentShape: IPdfPageShapeRead | null = null;

function pressRecentFile(file: IRecentFile) {
    pressedRecentShape = readPdfPageShape(file.originalPath);
}

function openRecentFile(file: IRecentFile, pressed: boolean, follow: (opening: Promise<boolean>) => void) {
    const pressedShape = pressed && pressedRecentShape?.path === file.originalPath ? pressedRecentShape : null;
    pressedRecentShape = null;
    follow(
        openRecent(file.originalPath, () => {
            const pageShape = pressedShape ?? readPdfPageShape(file.originalPath);
            return openInWorkspace(
                {
                    kind: 'open',
                    target: describeDocumentTarget(file.originalPath),
                    pageShape,
                },
                (workspace) => workspace.handleOpenFileDirectWithPersist(file.originalPath, pageShape),
            );
        }),
    );
}

// The picker is requested in the click's own call: a browser shows a file
// chooser only within the click's user activation, which can expire while the
// workspace chunk loads. Start has no document, so there is nothing to
// persist before picking.
async function openPicked(pick: () => Promise<TOpenFileResult | null>) {
    let claimedTransactionId: string | null = null;
    const stopObservingSelection = onDocumentPickerSelection(({fileName}) => {
        claimedTransactionId = documentSession.claimOpen({
            kind: 'open',
            target: fileName
                ? {
                      originalPath: null,
                      fileName,
                      isDjvu: /\.djvu?$/iu.test(fileName),
                  }
                : null,
        });
    });
    let result: TOpenFileResult | null;
    try {
        result = await pick();
    } catch (error) {
        // Main refused the chosen file before handing it over: this open
        // failed, the workspace did not crash.
        documentSession.markFailed(describeRefusedDocumentOpen(error, t));
        return false;
    } finally {
        stopObservingSelection();
    }
    if (!result) {
        if (claimedTransactionId !== null) {
            documentSession.cancelOpen(claimedTransactionId);
        }
        return false;
    }
    return openInWorkspace(describeOpenResult(result), (workspace) => workspace.handleOpenFileWithResult(result));
}

function openInWorkspace(request: IWorkspaceOpenRequest, open: (workspace: IWorkspaceExpose) => Promise<boolean>) {
    const mounted = documentView.value?.mountedWorkspace.value;
    if (mounted) {
        return open(mounted);
    }
    // The tab is opening from the click, not from when the workspace chunk
    // arrives; the workspace's own open replaces this transaction once
    // mounted, and the result is that open's. A claim lost before then is false.
    let opened = Promise.resolve(false);
    return documentSession
        .runOpen(request, () => withWorkspace((workspace) => (opened = open(workspace))).then(() => null))
        .finished.then(() => opened);
}

async function revealRecentFile(file: IRecentFile) {
    try {
        if (!(await platformDocuments.getDocumentWindowCapability().showItemInFolder(file.originalPath))) {
            throw new Error('File manager did not reveal the file');
        }
    } catch (error) {
        BrowserLogger.warn('workspace', 'Recent-file reveal failed', error);
        presentFailureToast({
            ...captureFailureForPresentation({
                code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                local: {source: 'workspace', message: 'Recent-file reveal failed', cause: error},
            }),
            title: t('errors.workspace.revealInFolderFailed'),
        });
    }
}

// A crash inside one tab's workspace is isolated to that tab: the tab offers a
// retry or close in place of the workspace, the toast reports it, and the
// other tabs keep working. Until Retry, one crash is reported once: other
// descendants can still fail in the render update that replaces the subtree.
onErrorCaptured((error, instance, info) => {
    if (crashDescription.value !== null) {
        return false;
    }
    const failure = handleDocumentWorkspaceCrash(error, instance?.$options.name ?? null, info, {tabId});
    documentSession.markFailed({
        message: getErrorMessage(error),
        failure,
        title: t('errors.workspace.loadTitle'),
    });
    crashDescription.value = t('errors.workspace.loadDescriptionWithMessage', {message: getErrorMessage(error)});
    return false;
});

function retry() {
    crashDescription.value = null;
    renderKey.value += 1;
}

onMounted(() => {
    void loadRecentFiles();
});
</script>

<style scoped>
.workspace-host {
    position: relative;
    display: flex;
    isolation: isolate;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
}

.workspace-host__start {
    position: absolute;
    inset: 0;
    z-index: var(--app-workspace-transition-overlay-z-index);
    display: flex;
    min-width: 0;
    min-height: 0;
    background: var(--app-window-bg);
}

.workspace-host__loading {
    position: absolute;
    inset: 0;
    z-index: var(--app-z-workspace-overlay);
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    background: var(--app-document-viewer-bg, var(--app-window-bg));
}

.workspace-host__opening-progress {
    position: absolute;
    inset: 0 0 auto;
    z-index: var(--app-workspace-transition-overlay-z-index);
    pointer-events: none;
}

.workspace-host__opening-indicator {
    position: absolute;
    inset: 0;
    z-index: var(--app-workspace-transition-overlay-z-index);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--app-space-6xl);
    pointer-events: none;
}

/* Yield the exact frame an exact-geometry opening page shell takes over the viewport.
   Live page/skeleton hiding is driven reactively by initialVisualReady so Blink never
   evaluates :has() against scrolling .page_container mutations. */
.workspace-host:has(.document-viewer-chassis__opening-page) .workspace-host__opening-indicator {
    display: none;
}

.workspace-host__opening-card {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-5xl);
    width: min(100%, var(--app-content-width-sm));
    padding: var(--app-space-6xl);
    border: 1px solid var(--ui-border);
    border-radius: var(--app-radius-xl);
    background: var(--ui-bg);
    box-shadow: var(--shadow-popup);
}

.workspace-host__opening-header {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
}

.workspace-host__opening-spinner {
    flex: 0 0 auto;
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    border: var(--app-space-3xs) solid color-mix(in oklab, var(--ui-primary) 24%, transparent);
    border-top-color: var(--ui-primary);
    border-radius: var(--app-radius-full);
}

.workspace-host__opening-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ui-text);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
}

.workspace-host__opening-skeleton {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-2xl);
    animation: workspace-opening-pulse 1.2s ease-in-out infinite;
}

.workspace-host__opening-line {
    width: 100%;
    height: var(--app-space-2xl);
    border-radius: var(--app-radius-full);
    background: color-mix(in oklab, var(--ui-text-muted) 18%, var(--ui-bg-muted) 82%);
}

.workspace-host__opening-line--title {
    width: 62%;
    height: var(--app-space-3xl);
    background: color-mix(in oklab, var(--ui-text-muted) 24%, var(--ui-bg-muted) 76%);
}

.workspace-host__opening-line--short {
    width: 74%;
}

@keyframes workspace-opening-pulse {
    0%,
    100% {
        opacity: 0.65;
    }

    50% {
        opacity: 1;
    }
}

html.app-low-graphics .workspace-host__opening-skeleton,
html.app-low-graphics .workspace-host__opening-spinner {
    animation: none;
}

@media (prefers-reduced-motion: reduce) {
    .workspace-host__opening-skeleton,
    .workspace-host__opening-spinner {
        animation: none;
    }
}
</style>
