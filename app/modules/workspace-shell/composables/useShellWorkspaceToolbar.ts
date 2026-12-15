import type { Ref } from 'vue';
import { useEventListener, useResizeObserver, whenever } from '@vueuse/core';
import { pick } from 'es-toolkit/object';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IReaderToolbarBinding, IReaderToolbarState, IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import { createDefaultWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { TPdfViewMode } from '@contracts/shared';
import type {
    IWorkspaceDocumentController,
    IWorkspaceDocumentView,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

interface IUseShellWorkspaceToolbarOptions {
    activeDocumentSession: Readonly<Ref<IWorkspaceDocumentController | null>>;
    activeDocumentView: Readonly<Ref<IWorkspaceDocumentView | null>>;
    /** The window's reader toolbar element; its collapse probe sets the tier More tools reads. */
    readerToolbar: Readonly<Ref<HTMLElement | null>>;
    /** The toolbar's threshold set changes with the assistant toggle it shows. */
    assistantToggleShown: Readonly<Ref<boolean>>;
    /** The window's toolbar row is out of view: the shell is inactive, on a tool page or in zen mode. */
    isToolbarHidden: () => boolean;
}

const NO_READER_LISTENERS: IReaderToolbarBinding['listeners'] = {};
// The reader commands More tools shares with the reader toolbar.
const MORE_TOOLS_READER_EVENTS = [
    'save',
    'save-as',
    'print',
    'undo',
    'redo',
    'navigate-back',
    'navigate-forward',
    'export-docx',
    'fit-width',
    'fit-height',
    'toggle-text-review',
    'toggle-sidebar',
    'toggle-continuous-scroll',
    'enable-drag',
    'disable-drag',
    'capture-region',
    'crop',
    'quick-note',
    'open-scan-cleanup',
];
const VIEW_MODE_COMMANDS = {
    single: 'handleViewModeSingle',
    facing: 'handleViewModeFacing',
    'facing-first-single': 'handleViewModeFacingFirstSingle',
} as const satisfies Record<TPdfViewMode, string>;

export const useShellWorkspaceToolbar = (options: IUseShellWorkspaceToolbarOptions) => {
    // The window's menus: one each per window, whichever document is active.
    const shellToolbarOverflowMenuOpen = ref(false);
    const shellToolbarAppMenuOpen = ref(false);

    // An open is the tab controller's phase from the command that starts it;
    // the workspace fills in its toolbar snapshot only once it has mounted.
    const isActiveTabOpening = computed(() => options.activeDocumentSession.value?.snapshot.value.phase === 'opening');
    const shellToolbarSnapshot = computed<IWorkspaceToolbarSnapshot>(() => {
        return options.activeDocumentView.value?.toolbarSnapshot.value ?? createDefaultWorkspaceToolbarSnapshot();
    });
    const shellToolbarHasPdf = computed(() => shellToolbarSnapshot.value.toolbarHasPdf || isActiveTabOpening.value);
    const shellToolbarDocumentBusy = computed(() => shellToolbarSnapshot.value.documentBusy || isActiveTabOpening.value);
    const shellToolbarMutationLocked = computed(() => shellToolbarSnapshot.value.isMutationLocked);
    const shellToolbarOcrWorkingCopyPath = computed<TDocumentRef | null>(
        () => options.activeDocumentSession.value?.snapshot.value.identity.revisionInfo?.documentRef ?? null,
    );
    // Scan cleanup brings its own toolbar, without the window's menus.
    const showShellMenus = computed(() => options.activeDocumentView.value?.viewState.value.surfaceMode !== 'scan-cleanup');

    // The active view's mounted reader binds the window's one reader toolbar.
    // Until a view's workspace mounts, the toolbar shows the view's retained
    // snapshot and takes no reader commands.
    const activeWorkspace = computed(() => options.activeDocumentView.value?.mountedWorkspace.value ?? null);
    const readerToolbarState = computed<IReaderToolbarState>(
        () =>
            activeWorkspace.value?.readerToolbar.readState() ?? {
                snapshot: shellToolbarSnapshot.value,
                hasPdf: shellToolbarHasPdf.value,
                isOpeningDocument: isActiveTabOpening.value,
                ocrWorkingCopyPath: shellToolbarOcrWorkingCopyPath.value,
                ocrPopupOpen: false,
                zoomDropdownOpen: false,
                pageDropdownOpen: false,
            },
    );
    const readerToolbarListeners = computed(() => activeWorkspace.value?.readerToolbar.listeners ?? NO_READER_LISTENERS);
    // The window's menus run the same commands on the active view.
    const windowMenuListeners = computed(() => {
        const workspace = activeWorkspace.value;
        return {
            ...pick(readerToolbarListeners.value, MORE_TOOLS_READER_EVENTS),
            'open-ocr': () => workspace?.handleOpenOcr(),
            'print-current-page': () => workspace?.handlePrintCurrentPage(),
            'set-view-mode': (mode: TPdfViewMode) => workspace?.[VIEW_MODE_COMMANDS[mode]](),
            'convert-to-pdf': () => workspace?.handleConvertToPdf(),
        };
    });
    // A view that stops being the active one takes its open popovers with it.
    watch(activeWorkspace, (_next, previous) => previous?.closeAllDropdowns());

    // The reader toolbar's container queries decide which of its groups show,
    // so the prerendered page already has the final layout. More tools lists
    // what they hid; it reads the tier they set on the toolbar's probe.
    const shellToolbarCollapseTier = ref(0);
    const shellToolbarNavigationHistoryCollapsed = ref(false);
    function readCollapseTier() {
        const probe = options.readerToolbar.value?.querySelector('.toolbar-collapse-probe');
        const probeStyle = probe ? getComputedStyle(probe) : null;
        shellToolbarCollapseTier.value = probeStyle ? Number.parseInt(probeStyle.getPropertyValue('--toolbar-collapse-tier'), 10) || 0 : 0;
        shellToolbarNavigationHistoryCollapsed.value = probeStyle
            ? Number.parseInt(probeStyle.getPropertyValue('--toolbar-nav-history-collapsed'), 10) === 1
            : false;
    }
    // The tier changes with the toolbar's width (and its rem-based height when
    // the UI scale changes) or with the layout's threshold set, which can
    // switch without a resize when the assistant setting loads.
    useResizeObserver(options.readerToolbar, readCollapseTier);
    watch(options.assistantToggleShown, readCollapseTier, { flush: 'post' });

    // Opening one window menu closes the other and the active view's popovers.
    function updateShellMenuOpen(menu: Ref<boolean>, open: boolean) {
        menu.value = open;
        if (!open) {
            return;
        }
        for (const other of [shellToolbarAppMenuOpen, shellToolbarOverflowMenuOpen]) {
            if (other !== menu) {
                other.value = false;
            }
        }
        activeWorkspace.value?.closeAllDropdowns();
    }
    // The menus outlive tab, pane and document changes; they close only when
    // the row that holds their triggers leaves the screen.
    whenever(
        () => options.isToolbarHidden() || !showShellMenus.value,
        () => {
            shellToolbarAppMenuOpen.value = false;
            shellToolbarOverflowMenuOpen.value = false;
        },
    );
    // A dialog takes over from a window menu, whichever command or shortcut opened it.
    useEventListener('focusin', (event) => {
        const dialog = event.target instanceof Element ? event.target.closest('[role="dialog"], [role="alertdialog"]') : null;
        if (dialog && !dialog.classList.contains('compact-task-menu-dialog')) {
            shellToolbarAppMenuOpen.value = false;
            shellToolbarOverflowMenuOpen.value = false;
        }
    });

    return {
        shellToolbarAppMenuOpen: computed({
            get: () => shellToolbarAppMenuOpen.value,
            set: (open) => updateShellMenuOpen(shellToolbarAppMenuOpen, open),
        }),
        shellToolbarCollapseTier,
        shellToolbarNavigationHistoryCollapsed,
        shellToolbarDocumentBusy,
        shellToolbarMutationLocked,
        shellToolbarHasPdf,
        shellToolbarOcrWorkingCopyPath,
        shellToolbarOverflowMenuOpen: computed({
            get: () => shellToolbarOverflowMenuOpen.value,
            set: (open) => updateShellMenuOpen(shellToolbarOverflowMenuOpen, open),
        }),
        shellToolbarSnapshot,
        readerToolbarListeners,
        readerToolbarState,
        showShellMenus,
        windowMenuListeners,
    };
};
