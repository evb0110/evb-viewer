// @vitest-environment happy-dom
import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, ref, shallowRef, type App} from 'vue';
import {createDocumentOpenSurfaceSession} from '@app/modules/document-viewer/public';
import type {TDocumentContext} from '@app/modules/workspace-shell/documentContext';
import type {TDocumentViewContext} from '@app/modules/workspace-shell/documentViewContext';
import {useWorkspacePresentation} from '@app/modules/workspace-shell/composables/useWorkspacePresentation';
import {createDefaultWorkspaceViewerCapabilities} from '@app/types/workspaceExpose';
import {cast} from '@tests/helpers/cast';

const mounted: Array<{app: App; host: HTMLElement}> = [];

afterEach(() => {
    mounted.splice(0).forEach(({app, host}) => {
        app.unmount();
        host.remove();
    });
});

/** A presented PDF's workspace, with the owner states the presentation reads. */
function mountPresentation() {
    const owners = {
        isMutationLocked: ref(false),
        ocrActive: ref(false),
        isConverting: ref(false),
    };
    const nuxtState = new Map<string, unknown>();
    vi.stubGlobal('useState', (key: string, initialValue?: () => unknown) => {
        if (!nuxtState.has(key)) {
            nuxtState.set(key, shallowRef(initialValue?.()));
        }
        return nuxtState.get(key);
    });
    const document = cast<TDocumentContext>({
        file: {
            initFromStorage: vi.fn(),
            djvuOpeningPath: ref(null),
            hasPdf: ref(true),
            conversionState: ref({
                get isConverting() {
                    return owners.isConverting.value;
                },
            }),
            pdfError: ref(null),
            djvuError: ref(null),
            djvuShowBanner: ref(false),
            optimizeWorkingCopyAsCopy: vi.fn(),
            workingCopyPath: ref('/tmp/presented.pdf'),
            originalPath: ref('/tmp/presented.pdf'),
        },
        save: {isAnySaving: ref(false)},
        history: {isHistoryBusy: ref(false)},
        isOpeningDocument: ref(false),
        isMoving: ref(false),
        isMutationLocked: owners.isMutationLocked,
        ocr: {isActive: owners.ocrActive},
        pendingDjvuDocumentOpen: ref(false),
        viewerCapabilities: ref({
            ...createDefaultWorkspaceViewerCapabilities(),
            sidebar: true,
            repairSave: true,
            optimizePdf: true,
        }),
        driver: {activeDocumentDriver: ref({view: {showPdfSidebar: true, showDjvuSource: false}})},
        metadata: {pageLabelState: {pageLabelModel: ref(null), pageLabels: ref(null), pageLabelsResolved: ref(true)}},
    });
    const viewContext = cast<TDocumentViewContext>({
        tabId: 'presented',
        openSurface: createDocumentOpenSurfaceSession(),
        view: {isLoading: ref(false), showSidebar: ref(true), totalPages: ref(3), currentPage: ref(1)},
        search: {cleanupSidebarResizeListeners: vi.fn()},
        statusBar: {statusZoomLabel: ref('100%')},
    });
    let presentation!: ReturnType<typeof useWorkspacePresentation>;
    const app = createApp({
        setup() {
            presentation = useWorkspacePresentation(document, viewContext);
            return () => null;
        },
    });
    const host = globalThis.document.createElement('div');
    globalThis.document.body.append(host);
    app.mount(host);
    mounted.push({app, host});
    return {presentation, owners};
}

describe('workspace presentation under the mutation lock', () => {
    it('keeps reading controls live while OCR holds the document, and turns off commits and new jobs', () => {
        const {presentation, owners} = mountPresentation();
        expect(presentation.canRepairSave.value).toBe(true);
        expect(presentation.canOptimizePdf.value).toBe(true);
        expect(presentation.ocrActionDisabled.value).toBe(false);

        owners.ocrActive.value = true;
        owners.isMutationLocked.value = true;
        // Zoom, fit, view mode, paging and the sidebar read these.
        expect(presentation.toolbarDocumentBusyForDisplay.value).toBe(false);
        expect(presentation.toolbarControlsDisabled.value).toBe(false);
        expect(presentation.canToggleSidebar.value).toBe(true);
        // Repair, Optimize, a second OCR and Scan Cleanup wait for the run.
        expect(presentation.canRepairSave.value).toBe(false);
        expect(presentation.canOptimizePdf.value).toBe(false);
        expect(presentation.ocrActionDisabled.value).toBe(true);
        expect(presentation.scanCleanupDisabled.value).toBe(true);
        // The running OCR's dialog still opens.
        expect(presentation.ocrTriggerDisabled.value).toBe(false);

        owners.ocrActive.value = false;
        owners.isMutationLocked.value = false;
        expect(presentation.canRepairSave.value).toBe(true);
        expect(presentation.ocrTriggerDisabled.value).toBe(false);
    });

    it('still holds every control while a DjVu converts', () => {
        const {presentation, owners} = mountPresentation();
        owners.isConverting.value = true;
        owners.isMutationLocked.value = true;
        expect(presentation.toolbarDocumentBusyForDisplay.value).toBe(true);
        expect(presentation.toolbarControlsDisabled.value).toBe(true);
        expect(presentation.canToggleSidebar.value).toBe(false);
    });
});
