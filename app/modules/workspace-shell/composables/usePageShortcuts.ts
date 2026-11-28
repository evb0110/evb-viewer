import type {Ref} from 'vue';
import {useEventListener} from '@vueuse/core';
import type {IScrollToPageOptions} from '@app/modules/pdf-viewer/public';
import type {TAnnotationTool} from '@app/types/annotations';
import type {TFitMode} from '@app/types/pdfContracts';
import type {TPdfSource} from '@app/types/pdfUi';
import type {TPdfViewMode} from '@contracts/shared';
import {getSpreadStartForPage, stepBySpread} from '@app/utils/pdfViewMode';
import {shouldHandleRendererMenuAccelerators} from '@app/utils/shouldHandleRendererMenuAccelerators';
import {hasCommandShortcutModifiers, hasNoShortcutModifiers, readShortcutKey} from '@app/utils/shortcutKey';
import {readPageAnnotationImageFileFromPasteData} from '@app/modules/workspace-shell/annotations/readPageAnnotationImageFileFromClipboard';

interface IPdfViewerForShortcuts {
    deleteSelectedShape: () => void;
    handleAnnotationEscape?: () => boolean;
}

interface IPageShortcutsDeps {
    isActive: Ref<boolean>;
    /**
     * Whether a document is open and interactive. Paging and the modifier
     * shortcuts key off this rather than `pdfSrc`, which is PDF-only and stays
     * null for DjVu.
     */
    hasInteractiveDocument: Ref<boolean>;
    /** The open PDF, for the shortcuts that only a PDF can service. */
    pdfSrc: Ref<TPdfSource | null>;
    canPrint: Ref<boolean>;
    canSave: Ref<boolean>;
    annotationTool: Ref<TAnnotationTool>;
    pdfViewerRef: Ref<IPdfViewerForShortcuts | null>;
    annotationContextMenuVisible: Ref<boolean>;
    pageContextMenuVisible: Ref<boolean>;
    closeAnnotationContextMenu: () => void;
    closePageContextMenu: () => void;
    openSearch: () => void;
    handleAnnotationToolChange: (tool: TAnnotationTool) => void;
    handleZoomIn: () => void;
    handleZoomOut: () => void;
    handleActualSize: () => void;
    handleFitMode: (mode: TFitMode) => void;
    /**
     * Page the keyboard steps from. It is the pending navigation target while a
     * previous command is still travelling, so held PageDown composes instead of
     * replaying the same step against a lagging current page.
     */
    navigationPage: Ref<number>;
    totalPages: Ref<number>;
    viewMode: Ref<TPdfViewMode>;
    handleGoToPage: (page: number, options?: IScrollToPageOptions) => void;
    handleSave: () => void;
    handlePrint: () => void;
    handleToggleSidebar: () => void;
    handleInsertImageFromFile: () => void;
    handlePasteImageFromClipboard: () => void;
    /** Places the image a user's paste event carried, which needs no clipboard permission. */
    handlePasteImageFile: (file: File) => void;
}

function isEditingText(target: EventTarget | null) {
    if (typeof HTMLElement === 'undefined' || !(target instanceof HTMLElement)) {
        return false;
    }
    return Boolean(
        target.isContentEditable === true ||
        Boolean(target.closest('[contenteditable="true"], [contenteditable=""]')) ||
        Boolean(target.closest('input, textarea, select')),
    );
}

function isZoomInKey(event: KeyboardEvent) {
    if (hasCommandShortcutModifiers(event)) {
        return event.key === '=' || event.key === '+' || event.code === 'NumpadAdd';
    }
    // US/ANSI layouts require Shift on the '=' key to produce '+'.
    return hasCommandShortcutModifiers(event, {shift: true}) && event.key === '+' && event.code !== 'NumpadAdd';
}

function isZoomOutKey(event: KeyboardEvent) {
    return hasCommandShortcutModifiers(event) && (event.key === '-' || event.code === 'NumpadSubtract');
}

function isActualSizeKey(event: KeyboardEvent) {
    return hasCommandShortcutModifiers(event) && (event.key === '0' || event.code === 'Digit0' || event.code === 'Numpad0');
}

function isFitWidthKey(event: KeyboardEvent) {
    return hasCommandShortcutModifiers(event) && (event.key === '1' || event.code === 'Digit1' || event.code === 'Numpad1');
}

function isFitHeightKey(event: KeyboardEvent) {
    return hasCommandShortcutModifiers(event) && (event.key === '2' || event.code === 'Digit2' || event.code === 'Numpad2');
}

function isPagingKey(event: KeyboardEvent) {
    return event.key === 'PageUp' || event.key === 'PageDown' || event.key === 'Home' || event.key === 'End';
}

function targetAsElement(target: EventTarget | null) {
    return typeof HTMLElement !== 'undefined' && target instanceof HTMLElement ? target : null;
}

export const usePageShortcuts = <TDeps extends IPageShortcutsDeps>(deps: TDeps) => {
    const {
        isActive,
        hasInteractiveDocument: interactiveDocument,
        pdfSrc,
        canPrint,
        annotationTool,
        annotationContextMenuVisible,
        pageContextMenuVisible,
        closeAnnotationContextMenu,
        closePageContextMenu,
        openSearch,
    } = deps;

    function handleEscape(isEditing = false) {
        const hadOpenMenu = annotationContextMenuVisible.value || pageContextMenuVisible.value;
        if (annotationContextMenuVisible.value) {
            closeAnnotationContextMenu();
        }
        if (pageContextMenuVisible.value) {
            closePageContextMenu();
        }
        if (hadOpenMenu || isEditing) {
            return;
        }
        if (deps.pdfViewerRef.value?.handleAnnotationEscape?.()) {
            return;
        }
        if (annotationTool.value !== 'none') {
            deps.handleAnnotationToolChange('none');
        }
    }

    function handleDeleteShortcut(event: KeyboardEvent) {
        if (
            (event.key !== 'Delete' && event.key !== 'Backspace') ||
            !hasNoShortcutModifiers(event) ||
            !interactiveDocument.value ||
            !pdfSrc.value
        ) {
            return false;
        }
        event.preventDefault();
        deps.pdfViewerRef.value?.deleteSelectedShape();
        return true;
    }

    function handlePrintShortcut(event: KeyboardEvent, key: string, shouldHandleRendererAccelerators: boolean) {
        if (key !== 'p' || !hasCommandShortcutModifiers(event) || !shouldHandleRendererAccelerators) {
            return false;
        }
        event.preventDefault();
        if (!canPrint.value) {
            return true;
        }
        deps.handlePrint();
        return true;
    }

    function handleSaveShortcut(event: KeyboardEvent, key: string, shouldHandleRendererAccelerators: boolean) {
        if (key !== 's' || !hasCommandShortcutModifiers(event) || !shouldHandleRendererAccelerators || !pdfSrc.value) {
            return false;
        }
        event.preventDefault();
        if (!deps.canSave.value) {
            return true;
        }
        deps.handleSave();
        return true;
    }

    function handleSearchShortcut(event: KeyboardEvent, key: string) {
        if (key !== 'f' || !hasCommandShortcutModifiers(event)) {
            return false;
        }
        event.preventDefault();
        openSearch();
        return true;
    }

    function handleSidebarShortcut(event: KeyboardEvent, key: string) {
        if (key !== 'b' || !hasCommandShortcutModifiers(event)) {
            return false;
        }
        event.preventDefault();
        if (!event.repeat) {
            deps.handleToggleSidebar();
        }
        return true;
    }

    function preventSaveShortcutDefault(event: KeyboardEvent, key: string, shouldHandleRendererAccelerators: boolean) {
        if (key === 's' && hasCommandShortcutModifiers(event) && shouldHandleRendererAccelerators) {
            event.preventDefault();
        }
    }

    // Web-only: the desktop Edit menu owns these accelerators.
    function handleImageShortcut(event: KeyboardEvent, key: string, shouldHandleRendererAccelerators: boolean) {
        if (!hasCommandShortcutModifiers(event, {shift: true}) || !shouldHandleRendererAccelerators || (key !== 'i' && key !== 'v')) {
            return false;
        }
        event.preventDefault();
        if (key === 'i') {
            deps.handleInsertImageFromFile();
        } else {
            deps.handlePasteImageFromClipboard();
        }
        return true;
    }

    function handleZoomShortcut(event: KeyboardEvent, shouldHandleRendererAccelerators: boolean) {
        if (!shouldHandleRendererAccelerators) {
            return false;
        }
        if (isZoomInKey(event)) {
            event.preventDefault();
            deps.handleZoomIn();
            return true;
        }
        if (isZoomOutKey(event)) {
            event.preventDefault();
            deps.handleZoomOut();
            return true;
        }
        if (isActualSizeKey(event)) {
            event.preventDefault();
            deps.handleActualSize();
            return true;
        }
        if (isFitWidthKey(event)) {
            event.preventDefault();
            deps.handleFitMode('width');
            return true;
        }
        if (isFitHeightKey(event)) {
            event.preventDefault();
            deps.handleFitMode('height');
            return true;
        }
        return false;
    }

    function resolvePagingTargetPage(event: KeyboardEvent, totalPages: number) {
        if (event.key === 'Home') {
            return 1;
        }
        if (event.key === 'End') {
            return totalPages;
        }
        const viewMode = deps.viewMode.value;
        const sourcePage = Math.min(Math.max(Math.trunc(deps.navigationPage.value) || 1, 1), totalPages);
        const targetPage = stepBySpread(sourcePage, viewMode, totalPages, event.key === 'PageDown' ? 1 : -1);
        // stepBySpread returns a spread start; the boundary spread returns the
        // spread the source page already sits in, which must not navigate
        // backwards to that spread's first page.
        return targetPage === getSpreadStartForPage(sourcePage, viewMode, totalPages) ? null : targetPage;
    }

    function handlePagingShortcut(event: KeyboardEvent) {
        if (!isPagingKey(event) || !hasNoShortcutModifiers(event)) {
            return false;
        }
        // A closed document leaves the last one's page count behind, so the count
        // alone must never authorise paging. Without an interactive document,
        // the keys belong to the browser's own scrolling.
        if (!interactiveDocument.value) {
            return false;
        }
        const totalPages = Math.trunc(deps.totalPages.value);
        if (!Number.isFinite(totalPages) || totalPages <= 0) {
            return false;
        }
        event.preventDefault();
        const targetPage = resolvePagingTargetPage(event, totalPages);
        if (targetPage !== null) {
            deps.handleGoToPage(targetPage, {navigationSource: 'toolbar'});
        }
        return true;
    }

    function suppressBrowserDefaultForConflictingAccelerator(event: KeyboardEvent) {
        // Web-only: stop Chromium's built-in handlers (Save Page As, Print,
        // Open File) from hijacking these accelerators. On Electron the
        // OS menu accelerator delivers these shortcuts via menu:save / menu:print
        // IPC and we MUST NOT preventDefault here — doing so suppresses
        // the menu accelerator and makes Cmd+S a no-op in the desktop app.
        if (!shouldHandleRendererMenuAccelerators() || !hasCommandShortcutModifiers(event)) {
            return;
        }
        const key = readShortcutKey(event);
        if (key === 's' || key === 'p' || key === 'o') {
            event.preventDefault();
        }
    }

    // A dialog owns the keys pressed in it; the document behind it does not act.
    function isInDialog(target: EventTarget | null) {
        return (
            typeof Element !== 'undefined' && target instanceof Element && target.closest('[role="dialog"], [role="alertdialog"]') !== null
        );
    }

    function handleCapturedWebMenuAccelerator(event: KeyboardEvent) {
        if (!shouldHandleRendererMenuAccelerators() || event.isComposing || isInDialog(event.target)) {
            return;
        }
        if (!hasCommandShortcutModifiers(event)) {
            return;
        }

        const key = readShortcutKey(event);
        if (key !== 's' && key !== 'p') {
            return;
        }

        event.preventDefault();
        event.stopPropagation();

        if (!isActive.value) {
            return;
        }

        if (key === 's') {
            if (!pdfSrc.value || !deps.canSave.value) {
                return;
            }
            deps.handleSave();
            return;
        }
        if (key === 'p') {
            if (!canPrint.value) {
                return;
            }
            deps.handlePrint();
        }
    }

    function handleKeyboardShortcut(event: KeyboardEvent) {
        if (event.defaultPrevented || event.isComposing) {
            return;
        }
        if (isInDialog(event.target)) {
            return;
        }
        suppressBrowserDefaultForConflictingAccelerator(event);

        if (!isActive.value) {
            return;
        }

        if (event.key === 'Escape' && hasNoShortcutModifiers(event)) {
            handleEscape(isEditingText(event.target));
            return;
        }

        const hasCommandMod = hasCommandShortcutModifiers(event) || hasCommandShortcutModifiers(event, {shift: true});
        const key = readShortcutKey(event);
        const shouldHandleRendererAccelerators = shouldHandleRendererMenuAccelerators();
        if (hasCommandMod) {
            if (handleSaveShortcut(event, key, shouldHandleRendererAccelerators)) {
                return;
            }
            if (handlePrintShortcut(event, key, shouldHandleRendererAccelerators)) {
                return;
            }
        }

        if (!hasCommandMod || !interactiveDocument.value) {
            if (isEditingText(event.target)) {
                return;
            }
            if (handleDeleteShortcut(event)) {
                return;
            }
            if (handlePagingShortcut(event)) {
                return;
            }
            return;
        }

        if (handleSearchShortcut(event, key)) {
            return;
        }

        if (isEditingText(event.target)) {
            return;
        }

        if (handleImageShortcut(event, key, shouldHandleRendererAccelerators)) {
            return;
        }
        if (handleSidebarShortcut(event, key)) {
            return;
        }
        preventSaveShortcutDefault(event, key, shouldHandleRendererAccelerators);
        handleZoomShortcut(event, shouldHandleRendererAccelerators);
    }

    function handleImagePaste(event: ClipboardEvent) {
        if (
            !isActive.value ||
            !interactiveDocument.value ||
            event.defaultPrevented ||
            isEditingText(event.target) ||
            isInDialog(event.target)
        ) {
            return;
        }
        const file = readPageAnnotationImageFileFromPasteData(event.clipboardData);
        if (!file) {
            return;
        }
        event.preventDefault();
        deps.handlePasteImageFile(file);
    }

    // Pointerdown — close menus on outside clicks
    function handleGlobalPointerDown(event: PointerEvent) {
        if (!isActive.value) {
            return;
        }

        const target = targetAsElement(event.target);

        if (annotationContextMenuVisible.value && !target?.closest('.annotation-context-menu')) {
            closeAnnotationContextMenu();
        }
        if (pageContextMenuVisible.value && !target?.closest('.page-context-menu')) {
            closePageContextMenu();
        }
    }

    const windowTarget = typeof window !== 'undefined' && typeof window.addEventListener === 'function' ? window : null;
    useEventListener(windowTarget, 'keydown', handleKeyboardShortcut, {passive: false});
    useEventListener(windowTarget, 'pointerdown', handleGlobalPointerDown);
    useEventListener(windowTarget, 'keydown', handleCapturedWebMenuAccelerator, {capture: true});
    useEventListener(windowTarget, 'paste', handleImagePaste);
};
