import {getErrorMessage} from '@app/utils/error';
import {createAbortError, isAbortError} from '@contracts/isAbortError';
import {isBrowserLegacyDocumentRef} from '@contracts/documentRef';
import type {Ref} from 'vue';
import {useTimeoutFn} from '@vueuse/core';
import {
    BROWSER_PRINT_CLEANUP_TIMEOUT_MS,
    BROWSER_PRINT_LOAD_SETTLE_DELAY_MS,
    BROWSER_PRINT_LOAD_TIMEOUT_MS,
    PRINT_PREPARING_TOAST_DELAY_MS,
} from '@app/constants/timeouts';
import {getFailureReceipt, type ExpectedOutcome} from '@contracts/diagnostics/failureReceipt';
import {uniq} from 'es-toolkit/array';
import {createRequestId, type TPdfViewMode, type TRequestId} from '@contracts/shared';
import type {TPdfSource} from '@app/types/pdfUi';
import {
    buildBrowserPrintFrameMarkup,
    normalizePrintPageNumbers,
    type IBrowserPrintDocument,
    type TPrintOrientation,
} from '@app/utils/pdfPrintShared';
import {buildPrintSelectionFileName} from '@app/utils/buildPrintSelectionFileName';
import {getDocumentPdfCapability, isNativePrintCapabilityUnavailable} from '@app/utils/platformDocuments';
import type {TPageSelection} from '@pdf-core/pdfPageSelection';
import {IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES} from '@contracts/electronApiDocuments';
import {PDF_PATH_PRINT_LAYOUT_MAX_SOURCE_BYTES} from '@contracts/shared';
import {parseDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import {createExplicitPageSelection, materializePageSelection, pageSelectionCount} from '@pdf-core/pdfPageSelection';
import {BrowserLogger} from '@app/utils/browserLogger';
import {readDocumentBytesIfBelowLimit} from '@app/utils/documentBytes';
import {useFailureToast, type IFailurePresentation} from '@app/composables/useFailureToast';
import {isPathPdfSource} from '@app/modules/pdf-viewer/public';
import type {IPrintableSourceBlob, IPrintableSourcePath} from '@app/modules/workspace-shell/composables/createPrintableSourceDataResolver';
import type {TPreparedBrowserPrintPdf} from '@app/platform/browser-api/public';
import type {
    TWorkspaceDriverCommandResult,
    IWorkspaceDriverPrintRequest,
} from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';

const BROWSER_PRINT_FRAME_MIN_WIDTH_PX = 1280;
const BROWSER_PRINT_FRAME_MIN_HEIGHT_PX = 1600;
const NATIVE_PRINT_REQUIRED_REASON = 'requires-native-backend' as const;
const PRINT_LAYOUT_PAGE_COUNT_LIMIT = 5_000;
const PRINT_SELECTION_MATERIALIZATION_LIMIT = 100_000;
const HIGH_PAGE_COUNT_PRINT_LAYOUT_ERROR_KEY = 'print.highPageCountAdvancedLayout' as const;
function createNativePrintRequestId() {
    return createRequestId('print');
}

class NativePrintRequiredError extends Error {
    readonly code = 'native-print-required' as const;
    readonly unsupportedReason = NATIVE_PRINT_REQUIRED_REASON;

    constructor(message = 'Native PDF printing is required for this request') {
        super(message);
        this.name = 'NativePrintRequiredError';
    }
}

function isCrossOriginFrameAccessError(error: unknown) {
    if (!(error instanceof Error)) {
        return false;
    }

    return (
        error.name === 'SecurityError' ||
        getErrorMessage(error).includes('cross-origin frame') ||
        getErrorMessage(error).includes('Blocked a frame with origin')
    );
}

function createPrintAbortError() {
    return createAbortError('Print preparation was canceled');
}

function isNativePrintRequiredError(error: unknown): error is NativePrintRequiredError {
    return error instanceof NativePrintRequiredError;
}

function throwIfPrintAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw createPrintAbortError();
    }
}

function createPrintSignalOptions(signal: AbortSignal | undefined) {
    return signal ? {signal} : {};
}

function registerNativePrintCancellation(
    cancelPdfPrint: ((requestId: TRequestId) => Promise<{canceled: boolean}>) | undefined,
    requestId: TRequestId,
    signal: AbortSignal | undefined,
) {
    if (!cancelPdfPrint || !signal) {
        return () => undefined;
    }
    const cancelPendingNativePrint = () => {
        void cancelPdfPrint(requestId).catch(() => undefined);
    };
    signal.addEventListener('abort', cancelPendingNativePrint, {once: true});
    return () => signal.removeEventListener('abort', cancelPendingNativePrint);
}

/** What the view that starts a print offers it: its selected pages. */
export interface IPrintViewSelection {
    selectedPages: readonly number[];
    pageSelection: TPageSelection | null;
}

interface IWorkspacePrintDeps {
    totalPages: Readonly<Ref<number>>;
    sourcePdf: Readonly<Ref<TPdfSource | null>>;
    workingCopyPath: Readonly<Ref<string | null>>;
    printPath?: Readonly<Ref<TDocumentRef | null>>;
    fileName: Readonly<Ref<string | null>>;
    hasPendingUnsavedChanges: Readonly<Ref<boolean>>;
    hasPendingPrintSerializationChanges?: Readonly<Ref<boolean>>;
    ensurePrintReady?: () => Promise<boolean>;
    createPrintableSourcePath?: (options?: {signal?: AbortSignal}) => Promise<IPrintableSourcePath | null>;
    createPrintableSourceBlob?: (options?: {signal?: AbortSignal}) => Promise<IPrintableSourceBlob | null>;
    getPrintableSourceData: (options?: {signal?: AbortSignal}) => Promise<Uint8Array | null>;
    preparePrintSource?: (
        payload: IWorkspaceDriverPrintRequest,
        options?: {
            onNativePrintHandoffStart?: () => void;
            signal?: AbortSignal;
        },
    ) => Promise<TWorkspaceDriverCommandResult>;
}

interface IPrintDialogSubmitPayload {
    pageNumbers?: number[];
    pageSelection?: TPageSelection;
    viewMode: TPdfViewMode;
    orientation: TPrintOrientation;
}

interface IPrintRunOwner {
    readonly runId: number;
    readonly abortController: AbortController;
    readonly sourcePdf: TPdfSource | null;
    readonly workingCopyPath: string | null;
    readonly fileName: string | null;
    readonly totalPages: number;
}

export const useWorkspacePrint = (deps: IWorkspacePrintDeps) => {
    const {t} = useTypedI18n();
    const toast = useToast();
    const {presentFailureToast} = useFailureToast();
    const printDialogOpen = ref(false);
    const printDialogSelectedPages = ref<number[]>([]);
    const printDialogPageSelection = shallowRef<TPageSelection | null>(null);
    const isPreparingPrint = ref(false);
    const activePrintAction = ref<'default' | 'current-page' | null>(null);
    const activePrintFrame = ref<HTMLIFrameElement | null>(null);
    const printStatus = computed(() => (isPreparingPrint.value ? t('print.preparing') : null));
    const isPreparingCurrentPagePrint = computed(() => isPreparingPrint.value && activePrintAction.value === 'current-page');
    let removeAfterPrintListener: (() => void) | null = null;
    let browserPrintCleanupTimer: number | null = null;
    let activePrintAbortController: AbortController | null = null;
    let activePrintResourceOwner: number | null = null;
    let nextPrintRunId = 0;
    let printScopeDisposed = false;
    let closeDialogForSystemPrint = false;
    let preparingPrintToastId: string | number | null = null;
    const {
        isPending: isPreparingPrintToastScheduled,
        start: startPreparingPrintToastDelay,
        stop: stopPreparingPrintToastDelay,
    } = useTimeoutFn(
        () => {
            if (!isPreparingPrint.value) {
                return;
            }
            showPreparingPrintToast();
        },
        PRINT_PREPARING_TOAST_DELAY_MS,
        {immediate: false},
    );

    const supportsAdvancedPrintOptions = computed(() => {
        const sourcePdf = deps.sourcePdf.value;
        return (
            deps.totalPages.value <= PRINT_LAYOUT_PAGE_COUNT_LIMIT &&
            (!isPathPdfSource(sourcePdf) || sourcePdf.size <= PDF_PATH_PRINT_LAYOUT_MAX_SOURCE_BYTES)
        );
    });
    const supportsFirstPageSinglePrintLayout = computed(() => supportsAdvancedPrintOptions.value);

    function requiresNativePrintForHighPageCountLayout(payload: IPrintDialogSubmitPayload) {
        if (deps.totalPages.value <= PRINT_LAYOUT_PAGE_COUNT_LIMIT || Boolean(payload.pageNumbers?.length)) {
            return false;
        }

        return payload.viewMode !== 'single' || payload.orientation !== 'auto';
    }

    function clearBrowserPrintCleanupTimer() {
        if (browserPrintCleanupTimer === null || typeof window === 'undefined') {
            return;
        }

        window.clearTimeout(browserPrintCleanupTimer);
        browserPrintCleanupTimer = null;
    }

    function cleanupPrintFrame(expectedOwner?: number) {
        if (expectedOwner !== undefined && activePrintResourceOwner !== expectedOwner) {
            return;
        }
        if (typeof window !== 'undefined' && removeAfterPrintListener) {
            removeAfterPrintListener();
            removeAfterPrintListener = null;
        }

        if (typeof window !== 'undefined') {
            clearBrowserPrintCleanupTimer();
        }

        if (activePrintFrame.value) {
            activePrintFrame.value.remove();
            activePrintFrame.value = null;
        }
        activePrintResourceOwner = null;
    }

    function clearPreparingPrintToast() {
        stopPreparingPrintToastDelay();

        if (preparingPrintToastId !== null) {
            toast.remove(preparingPrintToastId);
            preparingPrintToastId = null;
        }
    }

    function showPreparingPrintToast() {
        if (preparingPrintToastId !== null || !isPreparingPrint.value) {
            return;
        }
        stopPreparingPrintToastDelay();
        const preparingToast = toast.add({
            close: false,
            color: 'neutral',
            description: t('print.systemDialogHint'),
            duration: 0,
            icon: 'i-ph-circle-notch',
            title: t('print.preparing'),
        });
        preparingPrintToastId = preparingToast.id;
    }

    function schedulePreparingPrintToast() {
        if (typeof window === 'undefined' || isPreparingPrintToastScheduled.value || preparingPrintToastId !== null) {
            return;
        }

        startPreparingPrintToastDelay();
    }

    function cancelActivePrintPreparation() {
        activePrintAbortController?.abort();
        clearPreparingPrintToast();
        cleanupPrintFrame();
        isPreparingPrint.value = false;
        activePrintAction.value = null;
    }

    function beginPrintRun(intent: IPrintDialogSubmitPayload, action: 'default' | 'current-page' = 'default'): IPrintRunOwner | null {
        if (printScopeDisposed) {
            return null;
        }
        if (isPreparingPrint.value) {
            showPreparingPrintToast();
            return null;
        }

        const abortController = new AbortController();
        const sourcePdf = deps.sourcePdf.value;
        const owner: IPrintRunOwner = {
            runId: ++nextPrintRunId,
            abortController,
            sourcePdf: isPathPdfSource(sourcePdf) ? {...sourcePdf} : sourcePdf,
            workingCopyPath: deps.workingCopyPath.value,
            fileName: deps.fileName.value,
            totalPages: deps.totalPages.value,
        };
        activePrintAbortController = abortController;
        closeDialogForSystemPrint = false;
        isPreparingPrint.value = true;
        activePrintAction.value = action;
        if (!printDialogOpen.value) {
            schedulePreparingPrintToast();
        }
        return owner;
    }

    function isSamePrintSource(owner: IPrintRunOwner) {
        const currentSource = deps.sourcePdf.value;
        if (owner.sourcePdf === null || currentSource === null) {
            return (
                owner.sourcePdf === currentSource &&
                owner.workingCopyPath === deps.workingCopyPath.value &&
                owner.fileName === deps.fileName.value &&
                owner.totalPages === deps.totalPages.value
            );
        }
        if (isPathPdfSource(owner.sourcePdf) && isPathPdfSource(currentSource)) {
            return (
                owner.sourcePdf.path === currentSource.path &&
                owner.sourcePdf.size === currentSource.size &&
                owner.sourcePdf.revision === currentSource.revision &&
                owner.workingCopyPath === deps.workingCopyPath.value &&
                owner.fileName === deps.fileName.value &&
                owner.totalPages === deps.totalPages.value
            );
        }
        return (
            owner.sourcePdf === currentSource &&
            owner.workingCopyPath === deps.workingCopyPath.value &&
            owner.fileName === deps.fileName.value &&
            owner.totalPages === deps.totalPages.value
        );
    }

    function isPrintRunCurrent(owner: IPrintRunOwner) {
        return (
            !printScopeDisposed &&
            activePrintAbortController === owner.abortController &&
            !owner.abortController.signal.aborted &&
            isSamePrintSource(owner)
        );
    }

    function assertPrintRunCurrent(owner: IPrintRunOwner) {
        if (!isPrintRunCurrent(owner)) {
            owner.abortController.abort();
            throw createPrintAbortError();
        }
    }

    function reportPrintError(error: unknown, reopenDialogOnError: boolean | undefined, owner: IPrintRunOwner) {
        if (!isPrintRunCurrent(owner) || isAbortError(error)) {
            return;
        }
        const localizedError =
            error instanceof Error && getErrorMessage(error)
                ? t('print.failedWithReason', {reason: getErrorMessage(error)})
                : t('print.failed');
        if (isNativePrintRequiredError(error)) {
            BrowserLogger.warn('workspace-print', 'Print needs an unavailable native backend', {
                kind: 'expected',
                code: 'temporarily-unavailable',
            } satisfies ExpectedOutcome);
            toast.add({
                color: 'warning',
                title: t('print.failed'),
                description: localizedError,
            });
            return;
        }
        const failure = BrowserLogger.error(
            'workspace-print',
            'Document print failed',
            error,
            getFailureReceipt(error) ?? {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
        );
        const presentation: IFailurePresentation = {
            failure,
            title: t('print.failed'),
            description: localizedError,
        };
        presentFailureToast(presentation);
        if (reopenDialogOnError !== false) {
            printDialogOpen.value = true;
        }
    }

    function finishPrintRun(owner: IPrintRunOwner) {
        if (activePrintAbortController !== owner.abortController) {
            return;
        }
        activePrintAbortController = null;
        clearPreparingPrintToast();
        isPreparingPrint.value = false;
        activePrintAction.value = null;
        closeDialogForSystemPrint = false;
    }

    function invalidateActivePrintRun() {
        const activeOwner = activePrintAbortController;
        if (!activeOwner) {
            return;
        }
        activeOwner.abort();
        activePrintAbortController = null;
        clearPreparingPrintToast();
        cleanupPrintFrame();
        isPreparingPrint.value = false;
        activePrintAction.value = null;
        closeDialogForSystemPrint = false;
    }

    function closePrintDialogForSystemDialog() {
        closeDialogForSystemPrint = true;
        printDialogOpen.value = false;
    }

    function normalizeSelectedPages(view: IPrintViewSelection) {
        return uniq(view.selectedPages)
            .filter((page) => Number.isInteger(page) && page >= 1 && page <= deps.totalPages.value)
            .sort((left, right) => left - right);
    }

    function resolveCurrentPageSelection(view: IPrintViewSelection) {
        if (view.pageSelection?.pageCount === deps.totalPages.value) {
            return view.pageSelection;
        }
        return createExplicitPageSelection(deps.totalPages.value, normalizeSelectedPages(view));
    }

    function resolveBrowserPrintTitle(payload: IPrintDialogSubmitPayload, fileName = deps.fileName.value) {
        return buildPrintSelectionFileName({
            fileName,
            pageNumbers: payload.pageNumbers,
            totalPages: deps.totalPages.value,
            formatPage: (page) => t('print.fileNamePage', {page}),
            formatPages: (pages) => t('print.fileNamePages', {pages}),
            formatSelection: (selection) => t('print.fileNamePageSelection', selection),
        });
    }

    /** Opens the print dialog with the selection of the view that asks. */
    function handlePrint(view: IPrintViewSelection) {
        closeDialogForSystemPrint = false;
        printDialogSelectedPages.value = normalizeSelectedPages(view);
        printDialogPageSelection.value = resolveCurrentPageSelection(view);
        printDialogOpen.value = true;
    }

    /** Prints `page`, the page of the view that asks. */
    async function handlePrintCurrentPage(page: number) {
        if (!Number.isInteger(page) || page < 1 || page > deps.totalPages.value) {
            return;
        }
        const currentPrintPage = page;

        await handlePrintDialogSubmit(
            {
                pageNumbers: [currentPrintPage],
                viewMode: 'single',
                orientation: 'auto',
            },
            {
                action: 'current-page',
                reopenDialogOnError: false,
            },
        );
    }

    function handlePrintDialogOpenChange(isOpen: boolean) {
        printDialogOpen.value = isOpen;
        if (!isOpen) {
            if (closeDialogForSystemPrint) {
                closeDialogForSystemPrint = false;
                return;
            }

            if (isPreparingPrint.value) {
                cancelActivePrintPreparation();
            }
        } else {
            closeDialogForSystemPrint = false;
        }
    }

    function createHiddenPrintFrame(owner: number) {
        if (typeof window === 'undefined' || typeof document === 'undefined' || typeof window.print !== 'function') {
            throw new Error('Window printing is unavailable');
        }

        cleanupPrintFrame();
        activePrintResourceOwner = owner;

        const frame = document.createElement('iframe');
        const frameWidth = Math.max(window.innerWidth || 0, BROWSER_PRINT_FRAME_MIN_WIDTH_PX);
        const frameHeight = Math.max(window.innerHeight || 0, BROWSER_PRINT_FRAME_MIN_HEIGHT_PX);
        frame.setAttribute('aria-hidden', 'true');
        frame.tabIndex = -1;
        frame.style.position = 'fixed';
        frame.style.left = `-${frameWidth + 200}px`;
        frame.style.top = '0';
        frame.style.width = `${frameWidth}px`;
        frame.style.height = `${frameHeight}px`;
        frame.style.opacity = '0.001';
        frame.style.pointerEvents = 'none';
        frame.style.border = '0';
        document.body.append(frame);
        activePrintFrame.value = frame;

        return frame;
    }

    function waitForPrintFrameLoad(frame: HTMLIFrameElement, signal?: AbortSignal) {
        if (typeof window === 'undefined') {
            return Promise.reject(new Error('Window printing is unavailable'));
        }

        return new Promise<void>((resolve, reject) => {
            const onLoad = () => {
                cleanup();
                resolve();
            };
            const onError = () => {
                cleanup();
                reject(new Error('Failed to load the printable PDF'));
            };
            const onAbort = () => {
                cleanup();
                reject(createPrintAbortError());
            };
            const timeoutId = window.setTimeout(() => {
                cleanup();
                reject(new Error('Timed out while preparing the printable PDF'));
            }, BROWSER_PRINT_LOAD_TIMEOUT_MS);
            const cleanup = () => {
                frame.removeEventListener('load', onLoad);
                frame.removeEventListener('error', onError);
                signal?.removeEventListener('abort', onAbort);
                window.clearTimeout(timeoutId);
            };

            if (signal?.aborted) {
                cleanup();
                reject(createPrintAbortError());
                return;
            }

            frame.addEventListener('load', onLoad, {once: true});
            frame.addEventListener('error', onError, {once: true});
            signal?.addEventListener('abort', onAbort, {once: true});
        });
    }

    async function waitForPrintFrameReady(targetWindow: Window, signal?: AbortSignal) {
        throwIfPrintAborted(signal);
        try {
            const {waitForPrintPaint} = await import('@app/utils/pdfPrint');
            await waitForPrintPaint(targetWindow);
        } catch (error) {
            if (!isCrossOriginFrameAccessError(error)) {
                throw error;
            }
        }
        throwIfPrintAborted(signal);

        if (typeof window === 'undefined') {
            return;
        }

        await new Promise<void>((resolve) => {
            window.setTimeout(resolve, BROWSER_PRINT_LOAD_SETTLE_DELAY_MS);
        });
        throwIfPrintAborted(signal);
    }

    function installAfterPrintCleanup(frameWindow: Window, owner: number) {
        const afterPrint = () => {
            cleanupPrintFrame(owner);
        };
        window.addEventListener('afterprint', afterPrint, {once: true});
        removeAfterPrintListener = () => {
            window.removeEventListener('afterprint', afterPrint);
        };
        try {
            frameWindow.addEventListener('afterprint', afterPrint, {once: true});
            removeAfterPrintListener = () => {
                window.removeEventListener('afterprint', afterPrint);
                frameWindow.removeEventListener('afterprint', afterPrint);
            };
        } catch (error) {
            if (!isCrossOriginFrameAccessError(error)) {
                cleanupPrintFrame(owner);
                throw error;
            }
        }
        browserPrintCleanupTimer = window.setTimeout(afterPrint, BROWSER_PRINT_CLEANUP_TIMEOUT_MS);
    }

    async function printRenderedContentInHiddenFrame(
        renderContent: (targetDocument: IBrowserPrintDocument, signal: AbortSignal | undefined) => Promise<void>,
        printTitle: string,
        signal?: AbortSignal,
        owner = 0,
        printRunOwner?: IPrintRunOwner,
        assertBeforeHandoff?: () => Promise<void>,
    ) {
        const frame = createHiddenPrintFrame(owner);
        // A frame that fails before printing goes with the page images it holds.
        try {
            const frameLoad = waitForPrintFrameLoad(frame, signal);
            frame.srcdoc = buildBrowserPrintFrameMarkup(printTitle);
            await frameLoad;
            throwIfPrintAborted(signal);

            const frameWindow = frame.contentWindow;
            if (!frameWindow) {
                throw new Error('Missing print frame window');
            }

            await renderContent(frameWindow.document, signal);
            if (printRunOwner) {
                assertPrintRunCurrent(printRunOwner);
            } else {
                throwIfPrintAborted(signal);
            }

            await waitForPrintFrameReady(frameWindow, signal);
            await assertBeforeHandoff?.();
            if (printRunOwner) {
                assertPrintRunCurrent(printRunOwner);
            }
            installAfterPrintCleanup(frameWindow, owner);
            closePrintDialogForSystemDialog();
            frameWindow.focus();
            throwIfPrintAborted(signal);
            frameWindow.print();
        } catch (error) {
            cleanupPrintFrame(owner);
            throw error;
        }
    }

    async function printPdfInHiddenFrame(
        printablePdf: Blob | Uint8Array,
        printTitle: string,
        signal?: AbortSignal,
        owner = 0,
        printRunOwner?: IPrintRunOwner,
        pageNumbers?: number[],
        assertBeforeHandoff?: () => Promise<void>,
    ) {
        await printRenderedContentInHiddenFrame(
            async (targetDocument, renderSignal) => {
                const {renderPdfPagesForBrowserPrint} = await import('@app/utils/pdfPrint');
                await renderPdfPagesForBrowserPrint(targetDocument, printablePdf, {
                    ...createPrintSignalOptions(renderSignal),
                    ...(pageNumbers ? {pageNumbers} : {}),
                    onDpiAdjusted: (adjustment) => {
                        if (printRunOwner && !isPrintRunCurrent(printRunOwner)) {
                            return;
                        }
                        toast.add({
                            color: 'warning',
                            title: t('print.reducedResolutionTitle'),
                            description: t('print.reducedResolutionDescription', {
                                pages: adjustment.pageCount,
                            }),
                        });
                    },
                });
            },
            printTitle,
            signal,
            owner,
            printRunOwner,
            assertBeforeHandoff,
        );
    }

    async function printPdfDataWithNativeHandoff(
        printablePdf: Blob | Uint8Array,
        printTitle: string,
        signal?: AbortSignal,
        owner = 0,
        printRunOwner?: IPrintRunOwner,
        assertBeforeHandoff?: () => Promise<void>,
    ) {
        if (printRunOwner) {
            assertPrintRunCurrent(printRunOwner);
        } else {
            throwIfPrintAborted(signal);
        }
        const documentPdfCapability = getDocumentPdfCapability();
        const printPdfData = documentPdfCapability.printPdfData;
        // Only bytes in hand cross to a native dialog; a browser store document prints in the page.
        if (
            typeof printPdfData === 'function' &&
            printablePdf instanceof Uint8Array &&
            printablePdf.byteLength <= IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES
        ) {
            const requestId = createNativePrintRequestId();
            const stopNativeDialogOpenedListener = documentPdfCapability.onNativePrintDialogOpened?.((event) => {
                if (event.requestId === requestId && (!printRunOwner || isPrintRunCurrent(printRunOwner))) {
                    clearPreparingPrintToast();
                }
            });
            const stopNativePrintCancellation = registerNativePrintCancellation(documentPdfCapability.cancelPdfPrint, requestId, signal);
            closePrintDialogForSystemDialog();
            showPreparingPrintToast();
            if (printRunOwner) {
                assertPrintRunCurrent(printRunOwner);
            }
            try {
                let result;
                try {
                    result = await printPdfData(printablePdf, printRunOwner?.fileName ?? deps.fileName.value ?? undefined, {requestId});
                } catch (error) {
                    throwIfPrintAborted(signal);
                    throw error;
                }
                if (printRunOwner) {
                    assertPrintRunCurrent(printRunOwner);
                } else {
                    throwIfPrintAborted(signal);
                }
                if (result.success || result.canceled) {
                    return true;
                }
                if (!isNativePrintCapabilityUnavailable(result)) {
                    throw new Error(result.error ?? 'Failed to open the native print dialog');
                }
            } finally {
                stopNativePrintCancellation();
                stopNativeDialogOpenedListener?.();
            }
            clearPreparingPrintToast();
        }

        try {
            await printPdfInHiddenFrame(printablePdf, printTitle, signal, owner, printRunOwner, undefined, assertBeforeHandoff);
            return true;
        } catch (error) {
            throwIfPrintAborted(signal);
            throw error;
        }
    }

    function hasPendingPrintSerializationChanges() {
        return deps.hasPendingPrintSerializationChanges?.value ?? deps.hasPendingUnsavedChanges.value;
    }

    function hasPendingPathPrintChanges() {
        return deps.hasPendingUnsavedChanges.value || hasPendingPrintSerializationChanges();
    }

    function resolveOriginalSizeBrowserPrintSelection(payload: IPrintDialogSubmitPayload): {pageNumbers?: number[]} | null {
        if (payload.viewMode !== 'single' || payload.orientation !== 'auto') {
            return null;
        }
        if (!payload.pageNumbers?.length) {
            return deps.totalPages.value > PRINT_LAYOUT_PAGE_COUNT_LIMIT ? {} : null;
        }
        if (hasPendingPrintSerializationChanges()) {
            return null;
        }
        const pageNumbers = normalizePrintPageNumbers(payload.pageNumbers, deps.totalPages.value);
        return pageNumbers.length === 1 ? {pageNumbers} : null;
    }

    async function resolvePrintableSourceBlob(signal: AbortSignal): Promise<IPrintableSourceBlob | null> {
        if (deps.createPrintableSourceBlob) {
            return deps.createPrintableSourceBlob({signal});
        }
        const sourceData = await deps.getPrintableSourceData({signal});
        if (!sourceData) {
            return null;
        }
        return {
            blob: new Blob(
                [sourceData.buffer instanceof ArrayBuffer ? (sourceData as Uint8Array<ArrayBuffer>) : new Uint8Array(sourceData)],
                {type: 'application/pdf'},
            ),
            dispose: async () => undefined,
        };
    }

    function resolveNativePathPrintPageNumbers(payload: IPrintDialogSubmitPayload) {
        if (!payload.pageNumbers?.length) {
            return undefined;
        }

        const pageNumbers = normalizePrintPageNumbers(payload.pageNumbers, deps.totalPages.value);
        if (pageNumbers.length === 0) {
            return null;
        }

        const totalPages = deps.totalPages.value;
        if (totalPages > 0 && pageNumbers.length === totalPages && pageNumbers.every((pageNumber, index) => pageNumber === index + 1)) {
            return undefined;
        }

        return pageNumbers;
    }

    async function tryPrintPathInNativeDialog(payload: IPrintDialogSubmitPayload, signal: AbortSignal, printRunOwner?: IPrintRunOwner) {
        const sourcePdf = deps.sourcePdf.value;
        const isPathSource = isPathPdfSource(sourcePdf);
        const requiresLayoutComposition = payload.viewMode !== 'single' || payload.orientation !== 'auto';
        const managedPrintPath =
            deps.printPath?.value ?? (isPathSource ? sourcePdf.path : requiresLayoutComposition ? deps.workingCopyPath.value : null);
        // A browser document of any size prints through the browser's own
        // print path; only a native file goes to the platform dialog.
        if (!managedPrintPath || isBrowserLegacyDocumentRef(managedPrintPath)) {
            return false;
        }

        const pageNumbers = resolveNativePathPrintPageNumbers(payload);
        if (pageNumbers === null) {
            throw new NativePrintRequiredError('Native PDF printing is required because the selected path-backed pages are invalid');
        }

        const documentPdfCapability = getDocumentPdfCapability();
        const printPdfPath = documentPdfCapability.printPdfPath;
        if (typeof printPdfPath !== 'function') {
            throw new NativePrintRequiredError('Native PDF printing is required because path printing is unavailable');
        }

        let snapshot: IPrintableSourcePath | null = null;
        try {
            if (hasPendingPathPrintChanges()) {
                throwIfPrintAborted(signal);
                snapshot = (await deps.createPrintableSourcePath?.({signal})) ?? null;
                if (!snapshot) {
                    throw new NativePrintRequiredError(
                        'Native PDF printing is required because the dirty document could not be materialized as a path',
                    );
                }
            }
            const printPath = snapshot?.path ?? managedPrintPath;
            if (printRunOwner) {
                assertPrintRunCurrent(printRunOwner);
            } else {
                throwIfPrintAborted(signal);
            }
            const documentRef = parseDocumentRef(printPath);
            if (documentRef === null) {
                throw new NativePrintRequiredError('Native PDF printing is required because the print path is invalid');
            }
            closePrintDialogForSystemDialog();
            showPreparingPrintToast();
            const requestId = createNativePrintRequestId();
            let reportedOmittedAnnotations = false;
            const notifyOmittedAnnotations = (omittedAnnotationCount: number) => {
                if (reportedOmittedAnnotations || omittedAnnotationCount <= 0) {
                    return;
                }
                reportedOmittedAnnotations = true;
                toast.add({
                    color: 'warning',
                    title: t('print.omittedAnnotationsTitle'),
                    description: t('print.omittedAnnotationsDescription', {
                        count: omittedAnnotationCount,
                    }),
                });
            };
            const stopNativeDialogOpenedListener = documentPdfCapability.onNativePrintDialogOpened?.((event) => {
                if (event.requestId === requestId && (!printRunOwner || isPrintRunCurrent(printRunOwner))) {
                    clearPreparingPrintToast();
                }
            });
            const stopPrintLayoutReportListener = documentPdfCapability.onPrintLayoutReport?.((event) => {
                if (event.requestId === requestId && (!printRunOwner || isPrintRunCurrent(printRunOwner))) {
                    notifyOmittedAnnotations(event.layoutReport.omittedAnnotationCount);
                }
            });
            const stopNativePrintCancellation = registerNativePrintCancellation(documentPdfCapability.cancelPdfPrint, requestId, signal);
            let result;
            try {
                if (printRunOwner) {
                    assertPrintRunCurrent(printRunOwner);
                }
                try {
                    result = await printPdfPath(documentRef, printRunOwner?.fileName ?? deps.fileName.value ?? undefined, {
                        viewMode: payload.viewMode,
                        orientation: payload.orientation,
                        requestId,
                        ...(pageNumbers === undefined ? {} : {pageNumbers}),
                    });
                } catch (error) {
                    throwIfPrintAborted(signal);
                    throw error;
                }
            } finally {
                stopNativePrintCancellation();
                stopPrintLayoutReportListener?.();
                stopNativeDialogOpenedListener?.();
            }
            if (printRunOwner) {
                assertPrintRunCurrent(printRunOwner);
            } else {
                throwIfPrintAborted(signal);
            }
            if (result.success) {
                if (result.layoutReport && result.layoutReport.omittedAnnotationCount > 0) {
                    notifyOmittedAnnotations(result.layoutReport.omittedAnnotationCount);
                }
                return true;
            }
            if (result.canceled) {
                return true;
            }

            if (isNativePrintCapabilityUnavailable(result)) {
                if (!isPathSource) {
                    clearPreparingPrintToast();
                    return false;
                }
                throw new NativePrintRequiredError(
                    result.error ?? 'Native PDF printing requires a native backend for this path-backed document',
                );
            }

            throw new Error(result.error ?? 'Failed to open the native print dialog');
        } finally {
            await snapshot?.dispose().catch((error: unknown) => {
                BrowserLogger.warn('workspace-print', 'Failed to release the detached print snapshot', {error: getErrorMessage(error)});
            });
        }
    }

    async function handlePrintDialogSubmit(
        payload: IPrintDialogSubmitPayload,
        options: {
            action?: 'default' | 'current-page';
            reopenDialogOnError?: boolean;
        } = {},
    ) {
        const printOwner = beginPrintRun(payload, options.action ?? 'default');
        if (!printOwner) {
            return;
        }
        const printRunId = printOwner.runId;
        const {signal} = printOwner.abortController;

        try {
            if (payload.pageSelection) {
                const selection =
                    payload.pageSelection.pageCount === deps.totalPages.value
                        ? payload.pageSelection
                        : resolveCurrentPageSelection({
                              selectedPages: printDialogSelectedPages.value,
                              pageSelection: printDialogPageSelection.value,
                          });
                const selectedCount = pageSelectionCount(selection);
                if (selectedCount > PRINT_SELECTION_MATERIALIZATION_LIMIT) {
                    BrowserLogger.warn('workspace-print', 'Print selection was rejected', {
                        kind: 'expected',
                        code: 'validation-rejected',
                    } satisfies ExpectedOutcome);
                    toast.add({
                        color: 'warning',
                        title: t('print.selectionTooLarge'),
                    });
                    return;
                }
                payload = {
                    viewMode: payload.viewMode,
                    orientation: payload.orientation,
                    ...(selectedCount === deps.totalPages.value ? {} : {pageNumbers: materializePageSelection(selection)}),
                };
            }
            if (!isPathPdfSource(deps.sourcePdf.value) && requiresNativePrintForHighPageCountLayout(payload)) {
                throw new NativePrintRequiredError(t(HIGH_PAGE_COUNT_PRINT_LAYOUT_ERROR_KEY));
            }
            assertPrintRunCurrent(printOwner);
            if (deps.ensurePrintReady && !(await deps.ensurePrintReady())) {
                throw new Error('Annotation notes could not be persisted for printing');
            }
            assertPrintRunCurrent(printOwner);

            if (deps.preparePrintSource) {
                assertPrintRunCurrent(printOwner);
                const nativePrintHandoff: {started: boolean} = {started: false};
                const driverResult = await deps.preparePrintSource(payload, {
                    signal,
                    onNativePrintHandoffStart: () => {
                        if (!isPrintRunCurrent(printOwner)) {
                            return;
                        }
                        nativePrintHandoff.started = true;
                        closePrintDialogForSystemDialog();
                    },
                });
                if (driverResult.status === 'printable-pdf') {
                    // The lease is this run's from here, superseded or not: it is released once, after preparation and
                    // PDF.js disposal settle. A browser store document is printed from its file by range; the frame
                    // then holds its own page images, so the document can go once the handoff returns.
                    try {
                        assertPrintRunCurrent(printOwner);
                        const documentRef = driverResult.documentRef;
                        let printablePdf: Blob | Uint8Array;
                        let assertPrintableCurrent: (() => Promise<void>) | undefined;
                        if (isBrowserLegacyDocumentRef(documentRef)) {
                            const {openBrowserPrintableRevision} = await import('@app/platform/browser-api/public');
                            const revision = await openBrowserPrintableRevision(documentRef);
                            printablePdf = revision.blob;
                            assertPrintableCurrent = revision.assertCurrent;
                        } else {
                            // Bytes cross to a native dialog only within the direct IPC cap; a larger ref needs a path-native handoff.
                            const bytes = await readDocumentBytesIfBelowLimit(documentRef, IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES, {signal});
                            if (!bytes) {
                                throw new Error(
                                    `The prepared print PDF exceeds the ${IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES} byte direct print limit`,
                                );
                            }
                            printablePdf = bytes;
                        }
                        assertPrintRunCurrent(printOwner);
                        await printPdfDataWithNativeHandoff(
                            printablePdf,
                            resolveBrowserPrintTitle(payload, printOwner.fileName),
                            signal,
                            printRunId,
                            printOwner,
                            assertPrintableCurrent,
                        );
                    } finally {
                        await driverResult.release().catch((error: unknown) => {
                            BrowserLogger.warn('workspace-print', 'Failed to release the prepared print PDF', {
                                error: getErrorMessage(error),
                            });
                        });
                    }
                    return;
                }
                assertPrintRunCurrent(printOwner);
                if (driverResult.status === 'completed') {
                    if (nativePrintHandoff.started !== true) {
                        closePrintDialogForSystemDialog();
                    }
                    return;
                }
                if (driverResult.capability !== 'print') {
                    throw new Error('The active document driver cannot print');
                }
            }

            assertPrintRunCurrent(printOwner);
            if (await tryPrintPathInNativeDialog(payload, signal, printOwner)) {
                return;
            }

            const browserPrintTitle = resolveBrowserPrintTitle(payload, printOwner.fileName);
            const originalSizeSelection = resolveOriginalSizeBrowserPrintSelection(payload);
            const {preparePdfForBrowserPrint} = await import('@app/platform/browser-api/public');
            assertPrintRunCurrent(printOwner);

            let printableSourceBlob: IPrintableSourceBlob | null = null;
            let preparedPdf: TPreparedBrowserPrintPdf | null = null;
            try {
                printableSourceBlob = await resolvePrintableSourceBlob(signal);
                assertPrintRunCurrent(printOwner);
                if (!printableSourceBlob) {
                    throw new Error('Missing printable PDF source data');
                }
                preparedPdf = await preparePdfForBrowserPrint(
                    originalSizeSelection
                        ? {
                              mode: 'original-size',
                              source: printableSourceBlob.blob,
                              ...(originalSizeSelection.pageNumbers ? {pageNumbers: originalSizeSelection.pageNumbers} : {}),
                              signal,
                          }
                        : {
                              mode: 'composed',
                              source: printableSourceBlob.blob,
                              // Named pages, so single automatic sheets of every page are laid out, not original size.
                              pageNumbers: payload.pageNumbers?.length
                                  ? payload.pageNumbers
                                  : Array.from({length: deps.totalPages.value}, (_, index) => index + 1),
                              viewMode: payload.viewMode,
                              orientation: payload.orientation,
                              signal,
                          },
                );
                assertPrintRunCurrent(printOwner);
                await printableSourceBlob.assertCurrent?.();
                assertPrintRunCurrent(printOwner);

                if (preparedPdf.report && preparedPdf.report.omittedAnnotationCount > 0) {
                    toast.add({
                        color: 'warning',
                        title: t('print.omittedAnnotationsTitle'),
                        description: t('print.omittedAnnotationsDescription', {
                            count: preparedPdf.report.omittedAnnotationCount,
                        }),
                    });
                }

                if (preparedPdf.kind === 'source') {
                    await printPdfInHiddenFrame(
                        preparedPdf.blob,
                        browserPrintTitle,
                        signal,
                        printRunId,
                        printOwner,
                        preparedPdf.pageNumbers,
                        printableSourceBlob?.assertCurrent,
                    );
                } else {
                    await printPdfDataWithNativeHandoff(
                        preparedPdf.blob,
                        browserPrintTitle,
                        signal,
                        printRunId,
                        printOwner,
                        printableSourceBlob?.assertCurrent,
                    );
                }
            } finally {
                if (preparedPdf?.kind === 'composed') {
                    await preparedPdf.release().catch((error: unknown) => {
                        BrowserLogger.warn('workspace-print', 'Failed to release the laid-out print PDF', {
                            error: getErrorMessage(error),
                        });
                    });
                }
                await printableSourceBlob?.dispose().catch((error: unknown) => {
                    BrowserLogger.warn('workspace-print', 'Failed to release the detached print snapshot', {
                        error: getErrorMessage(error),
                    });
                });
            }
        } catch (error) {
            if (isAbortError(error)) {
                return;
            }
            reportPrintError(error, options.reopenDialogOnError, printOwner);
        } finally {
            finishPrintRun(printOwner);
        }
    }

    onScopeDispose(() => {
        printScopeDisposed = true;
        activePrintAbortController?.abort();
        activePrintAbortController = null;
        clearPreparingPrintToast();
        cleanupPrintFrame();
        printDialogOpen.value = false;
        printDialogSelectedPages.value = [];
        isPreparingPrint.value = false;
        activePrintAction.value = null;
        closeDialogForSystemPrint = false;
    });

    watch(
        [() => deps.sourcePdf.value, () => deps.workingCopyPath.value, () => deps.fileName.value, () => deps.totalPages.value],
        invalidateActivePrintRun,
        {flush: 'sync'},
    );

    return {
        printDialogOpen,
        printDialogSelectedPages,
        printDialogPageSelection,
        isPreparingPrint,
        isPreparingCurrentPagePrint,
        printStatus,
        supportsAdvancedPrintOptions,
        supportsFirstPageSinglePrintLayout,
        handlePrint,
        handlePrintCurrentPage,
        handlePrintDialogOpenChange,
        handlePrintDialogSubmit,
    };
};
