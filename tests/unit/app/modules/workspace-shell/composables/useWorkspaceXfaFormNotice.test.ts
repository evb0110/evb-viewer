import type {IPdfConformanceProfile} from '@contracts/pdfConformance';
import type {TDocumentRef} from '@contracts/documentRef';
import type {IDocumentRevisionInfo, TDocumentRevisionToken} from '@contracts/documentRevision';
import type {IPdfDocument} from '@app/types/pdfDocument';
import type {TPdfDocumentAnnotations} from '@app/modules/pdf-viewer/public';
import type {useMetadataSession} from '@app/modules/workspace-shell/composables/useMetadataSession';
import {describe, expect, it, vi, afterEach} from 'vitest';
import {effectScope, nextTick, ref, shallowRef} from 'vue';
import {createPdfConformanceProfile} from '@pdf-core/pdfConformanceHelpers';
import {requireDocumentRef} from '@contracts/documentRef';
import {cast} from '@tests/helpers/cast';

const mocks = vi.hoisted(() => ({
    presentNoticeToast: vi.fn(),
    presentFailureToast: vi.fn(),
    toastAdd: vi.fn(),
    toastRemove: vi.fn(),
    onDocumentRevisionChanged: vi.fn(() => () => undefined),
    getDocumentRevision: vi.fn(async () => null),
}));

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string) => key,
    }),
}));

vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({
        presentNoticeToast: mocks.presentNoticeToast,
        presentFailureToast: mocks.presentFailureToast,
    }),
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentFilesCapability: () => ({
        getDocumentRevision: mocks.getDocumentRevision,
        onDocumentRevisionChanged: mocks.onDocumentRevisionChanged,
        replaceWorkingCopyFromPath: vi.fn(),
    }),
}));

vi.mock('@app/modules/ocr-panel/public/runtime', () => ({
    useOcrPopupPresenter: () => ({}),
}));

vi.stubGlobal('useToast', () => ({
    add: mocks.toastAdd,
    remove: mocks.toastRemove,
}));

import {
    readPdfDocumentHasAcroFormFields,
    resolveXfaFormNoticeKind,
    useWorkspaceDocumentLifecycleEffects,
} from '@app/modules/workspace-shell/composables/useWorkspaceDocumentLifecycleEffects';

function createMockPdfDocument(isAcroFormPresent: boolean): IPdfDocument {
    return cast<IPdfDocument>({
        numPages: 1,
        loadingTask: {destroy: vi.fn(async () => undefined)},
        getPage: vi.fn(),
        getPageLabels: vi.fn(async () => null),
        getDestination: vi.fn(async () => null),
        getPageIndex: vi.fn(async () => 0),
        cleanup: vi.fn(async () => undefined),
        getMetadata: vi.fn(async () => ({
            info: {
                IsAcroFormPresent: isAcroFormPresent,
                IsXFAPresent: true,
            },
        })),
    });
}

function createProfile(
    overrides: Partial<Pick<IPdfConformanceProfile, 'hasXfa' | 'hasAcroForm' | 'needsRendering'>>,
): IPdfConformanceProfile {
    return createPdfConformanceProfile({
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        hasAcroForm: overrides.hasAcroForm ?? false,
        hasXfa: overrides.hasXfa ?? false,
        ...(overrides.needsRendering === undefined ? {} : {needsRendering: overrides.needsRendering}),
    });
}

function mountLifecycleWithXfa(options: {
    workingCopyPath: TDocumentRef | null;
    profile: IPdfConformanceProfile | null;
    pdfDocument: IPdfDocument | null;
}) {
    const workingCopyPath = ref<TDocumentRef | null>(options.workingCopyPath);
    const pdfConformanceProfile = ref<IPdfConformanceProfile | null>(options.profile);
    const pdfDocument = shallowRef<IPdfDocument | null>(options.pdfDocument);
    const scope = effectScope();

    scope.run(() => {
        useWorkspaceDocumentLifecycleEffects({
            documentAnnotations: cast<TPdfDocumentAnnotations>({}),
            metadata: cast<ReturnType<typeof useMetadataSession>>({
                bookmarkState: {
                    bookmarkItems: ref(null),
                    bookmarksDirty: ref(false),
                    bookmarkEditMode: ref(false),
                },
                pageLabelState: {
                    pageLabels: ref(null),
                    pageLabelRanges: ref([]),
                    pageLabelsDirty: ref(false),
                },
                consumePreservedSourceReloadMetadata: vi.fn(() => false),
                runWithPreservedMetadataReload: vi.fn((fn: () => Promise<unknown>) => fn()),
            }),
            documentRevisionInfo: ref<IDocumentRevisionInfo | null>(null),
            documentRevisionToken: ref<TDocumentRevisionToken | null>(null),
            pdfConformanceProfile,
            pdfDocument,
            views: {
                viewPorts: ref(new Map()),
                prepareReload: vi.fn(),
            },
            pdfSrc: ref(null),
            totalPages: ref(1),
            workingCopyPath,
            pdfError: ref(null),
            clearViews: vi.fn(),
            annotationComments: ref([]),
            annotationActiveCommentStableKey: ref(null),
            annotationEditorState: ref({
                isEditing: false,
                isEmpty: true,
                hasSomethingToUndo: false,
                hasSomethingToRedo: false,
                hasSelectedEditor: false,
            }),
            resetAnnotationTracking: vi.fn(),
            resetSearchCache: vi.fn(),
            closeSearch: vi.fn(),
            closeContextMenus: vi.fn(),
            closeAllAnnotationNotes: vi.fn(),
            ocrCurrentPage: () => 1,
            isBusy: ref(false),
            clearOcrCache: vi.fn(),
            ensureHistoryBaselineForMutation: vi.fn(async () => true),
            reloadWorkingCopyIntoHistory: vi.fn(async () => null),
        });
    });

    return {
        workingCopyPath,
        pdfConformanceProfile,
        pdfDocument,
        stop: () => scope.stop(),
    };
}

async function flushAsync() {
    for (let i = 0; i < 6; i += 1) {
        await nextTick();
        await Promise.resolve();
    }
}

afterEach(() => {
    vi.clearAllMocks();
});

describe('resolveXfaFormNoticeKind', () => {
    it('classifies pure XFA forms when /Fields is absent or /NeedsRendering is true', () => {
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: true,
                hasAcroFormFields: false,
            }),
        ).toBe('pure');
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: true,
                hasAcroFormFields: true,
                needsRendering: true,
            }),
        ).toBe('pure');
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: false,
                hasAcroFormFields: null,
            }),
        ).toBe('pure');
    });

    it('classifies hybrid XFA+AcroForm documents without claiming AcroForm fields are missing', () => {
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: true,
                hasAcroFormFields: true,
                needsRendering: false,
            }),
        ).toBe('hybrid');
    });

    it('returns null when structural hasXfa is false (including /XFA null after L-50)', () => {
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: false,
                hasAcroForm: true,
                hasAcroFormFields: true,
            }),
        ).toBeNull();
        expect(resolveXfaFormNoticeKind(null)).toBeNull();
    });
});

describe('readPdfDocumentHasAcroFormFields', () => {
    it('reads IsAcroFormPresent from PDF.js metadata when available', async () => {
        expect(await readPdfDocumentHasAcroFormFields(createMockPdfDocument(false))).toBe(false);
        expect(await readPdfDocumentHasAcroFormFields(createMockPdfDocument(true))).toBe(true);
        expect(await readPdfDocumentHasAcroFormFields(null)).toBeNull();
    });
});

describe('useWorkspaceDocumentLifecycleEffects XFA notice', () => {
    it('shows the pure XFA warning notice once for a pure XFA document and dismisses it on close', async () => {
        const path = requireDocumentRef('/tmp/xfa.pdf');
        const harness = mountLifecycleWithXfa({
            workingCopyPath: path,
            profile: createProfile({hasXfa: true, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(false),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaFormUnsupportedDescription',
                duration: Number.POSITIVE_INFINITY,
                progress: false,
            }),
        );
        const firstToastId = mocks.presentNoticeToast.mock.calls[0]?.[0]?.id;
        expect(typeof firstToastId).toBe('string');

        // Closing the document removes the notice toast.
        harness.workingCopyPath.value = null;
        harness.pdfConformanceProfile.value = null;
        await flushAsync();
        expect(mocks.toastRemove).toHaveBeenCalledWith(firstToastId);

        // Reopening gets a fresh toast ID so the toaster's removed-id filter never drops it.
        harness.workingCopyPath.value = path;
        harness.pdfConformanceProfile.value = createProfile({hasXfa: true, hasAcroForm: true});
        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(2);
        const secondToastId = mocks.presentNoticeToast.mock.calls[1]?.[0]?.id;
        expect(secondToastId).not.toBe(firstToastId);

        harness.stop();
    });

    it('shows the hybrid XFA warning notice when AcroForm fields are present', async () => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/hybrid-xfa.pdf'),
            profile: createProfile({hasXfa: true, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaHybridFormUnsupportedDescription',
            }),
        );

        harness.stop();
    });

    it('shows the pure XFA warning notice when conformance reports /NeedsRendering true even if IsAcroFormPresent is true', async () => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/needs-rendering-xfa.pdf'),
            profile: createProfile({hasXfa: true, hasAcroForm: true, needsRendering: true}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaFormUnsupportedDescription',
            }),
        );

        harness.stop();
    });

    it.each([false, null])('keeps the hybrid notice when conformance reports /NeedsRendering %s', async (needsRendering) => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef(`/tmp/needs-rendering-${String(needsRendering)}-xfa.pdf`),
            profile: createProfile({hasXfa: true, hasAcroForm: true, needsRendering}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                description: 'errors.file.xfaHybridFormUnsupportedDescription',
            }),
        );

        harness.stop();
    });

    it('shows no notice when structural hasXfa is false (such as /XFA null)', async () => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/xfa-null.pdf'),
            profile: createProfile({hasXfa: false, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).not.toHaveBeenCalled();

        harness.stop();
    });
});
