// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IDocumentTextCatalogPage } from '@contracts/documentTextCatalog';
import type { TRunWithDocumentOperationLease } from '@app/types/documentOperationKind';
import { computed, createApp, nextTick, ref, shallowRef, type App } from 'vue';
import type { IOcrUiProgress } from '@app/utils/ocr/ocrTypes';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { EMPTY_SOURCE_CAPABILITIES } from '@app/modules/workspace-shell/document-sessions/useDocumentSourceSession';
import { createDocumentContext } from '@app/modules/workspace-shell/documentContext';
import * as pageOpsHandlers from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import type * as TWorkspaceDocumentDriverModule from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';
import type * as TUseDjvuModule from '@app/composables/useDjvu';
import { createDefaultWorkspaceViewerCapabilities } from '@app/types/workspaceExpose';
import { cast } from '@tests/helpers/cast';

// The document's OCR run, as `useOcr` reports it; the presenter's own apply phase is covered with it.
const ocrProgress = vi.hoisted(() => ({ current: null as null | { value: IOcrUiProgress } }));
vi.mock('@app/composables/useOcr', async () => {
    const { ref: vueRef, computed: vueComputed } = await import('vue');
    return {
        useOcr: () => {
            const progress = vueRef<IOcrUiProgress>({
                isRunning: false,
                phase: 'preparing',
                currentPage: 0,
                totalPages: 0,
                processedCount: 0,
                phaseProgress: null,
            });
            ocrProgress.current = progress;
            const results = vueRef({ pages: new Map(), languages: [], completedAt: null, searchablePdfResult: null });
            return {
                settings: vueRef({
                    pageRange: 'current',
                    customRange: '',
                    selectedLanguages: ['eng'],
                    qualityProfile: 'balanced',
                    preprocessingMode: 'off',
                    pageSegmentationMode: null,
                    supersessionPolicy: 'missing-only',
                }),
                activeRunSettings: vueRef(null),
                lastCompletedRunSettings: vueRef(null),
                progress,
                results,
                error: vueRef(null),
                lastRunReport: vueRef(null),
                hasResults: vueComputed(() => false),
                progressPercent: vueComputed(() => 0),
                availableLanguages: vueRef([]),
                loadLanguages: async () => undefined,
                runOcr: async () => undefined,
                cancelOcr: async () => ({ canceled: true }),
                clearResults: () => undefined,
                clearLastRunReport: () => undefined,
                clearRunSettingsHistory: () => undefined,
            };
        },
    };
});
// The DjVu conversion's state, as the converter reports it.
const djvuConversion = vi.hoisted(() => ({ converting: null as null | { value: boolean } }));
vi.mock('@app/composables/useDjvu', async (importOriginal) => {
    const actual = await importOriginal<typeof TUseDjvuModule>();
    const { ref: vueRef, computed: vueComputed } = await import('vue');
    return {
        ...actual,
        useDjvu: (...args: Parameters<typeof actual.useDjvu>) => {
            const djvu = actual.useDjvu(...args);
            const converting = vueRef(false);
            djvuConversion.converting = converting;
            return {
                ...djvu,
                conversionState: vueComputed(() => ({ ...djvu.conversionState.value, isConverting: converting.value })),
            };
        },
    };
});
// A PDF whose source allows page edits, so the page-operation entry is decided by the lock alone.
vi.mock('@app/modules/workspace-shell/viewers/workspaceDocumentDriver', async (importOriginal) => {
    const actual = await importOriginal<typeof TWorkspaceDocumentDriverModule>();
    return {
        ...actual,
        useWorkspaceDocumentDriver: (options: Parameters<typeof actual.useWorkspaceDocumentDriver>[0]) => ({
            ...actual.useWorkspaceDocumentDriver(options),
            activeDocumentDriver: computed(() =>
                cast<TWorkspaceDocumentDriverModule.IWorkspaceDocumentDriver>({
                    id: 'pdf',
                    source: { kind: 'pdf', path: '/tmp/locked.pdf' },
                    view: { defaultSourceCapabilities: { ...EMPTY_SOURCE_CAPABILITIES, pageEdits: true } },
                    capabilities: createDefaultWorkspaceViewerCapabilities(),
                    operations: { export: { imageTarget: null, multiPageTiffTarget: null }, print: { path: null } },
                }),
            ),
        }),
    };
});

describe('the document mutation lock', () => {
    let controller!: ReturnType<typeof createWorkspaceDocumentController>;
    let runExclusive!: MockInstance<TRunWithDocumentOperationLease>;
    let context!: ReturnType<typeof createDocumentContext>;
    let canMutatePages!: NonNullable<pageOpsHandlers.IPageOpsHandlersDeps['canMutatePages']>;
    let app!: App;
    let host!: HTMLElement;

    // The app test setup installs the platform and color mode before each test, so each test's document starts there.
    beforeEach(() => {
        const nuxtState = new Map<string, unknown>();
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key, locale: ref('en') }));
        vi.stubGlobal('useToast', () => ({ add: vi.fn(), remove: vi.fn(), update: vi.fn() }));
        vi.stubGlobal('useState', (key: string, initialValue?: () => unknown) => {
            if (!nuxtState.has(key)) {
                nuxtState.set(key, shallowRef(initialValue?.()));
            }
            return nuxtState.get(key);
        });
        vi.stubGlobal('useCookie', (_key: string, options?: { default?: () => unknown }) => shallowRef(options?.default?.() ?? null));
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { analyticsEnabled: false, landingUrl: '', siteUrl: '' } }));
        vi.stubGlobal('useRoute', () => ({ path: '/' }));
        const createPageOpsHandlers = pageOpsHandlers.usePageOpsHandlers;
        vi.spyOn(pageOpsHandlers, 'usePageOpsHandlers').mockImplementation((deps) => {
            canMutatePages = deps.canMutatePages!;
            return createPageOpsHandlers(deps);
        });
        controller = createWorkspaceDocumentController({ tabId: 'locked' });
        runExclusive = vi.spyOn(controller.operationLease, 'runExclusive');
        app = createApp({
            setup() {
                context = createDocumentContext({ controller });
                return () => null;
            },
        });
        host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
    });

    afterEach(() => {
        app.unmount();
        host.remove();
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    function setOcrRunning(isRunning: boolean) {
        ocrProgress.current!.value = { ...ocrProgress.current!.value, isRunning };
    }

    function startedKinds() {
        return runExclusive.mock.calls.map(([kind]) => kind);
    }

    it('preserves Text Review on Save As but not when another document opens in the same tab', () => {
        const source = requireDocumentRef('/working/source.pdf');
        const saved = requireDocumentRef('/working/saved.pdf');
        controller.commitFile({ originalPath: source, workingCopyPath: source });
        const page: IDocumentTextCatalogPage = {
            pageNumber: requirePageNumber(1),
            text: 'Original',
            source: 'pdf-native',
            contentDigest: 'same-page',
        };
        const draft = context.textReview.draft(page);
        draft.edit(draft.paragraphs[0]!, 'Corrected');

        controller.commitFile({ originalPath: saved, workingCopyPath: saved });
        expect(context.textReview.snapshot()(page).text).toBe('Corrected');

        const target = { originalPath: source, workingCopyPath: source };
        controller.commitFile(target, controller.claimOpen({ kind: 'open', target }));
        expect(context.textReview.snapshot()(page).text).toBe('Original');
    });

    it('locks commits while OCR recognizes and refuses Save, Undo, Redo and page operations without queueing them', async () => {
        context.file.markDirty();
        await nextTick();
        expect(context.isMutationLocked.value).toBe(false);
        expect(canMutatePages.value).toBe(true);
        expect(context.editState.value).toMatchObject({ canSave: true, isMutationLocked: false });

        setOcrRunning(true);
        expect(context.ocr.isActive.value).toBe(true);
        expect(context.isMutationLocked.value).toBe(true);
        expect(canMutatePages.value).toBe(false);
        expect(context.editState.value).toMatchObject({ canSave: false, canUndo: false, canRedo: false, isMutationLocked: true });
        // The unsaved work is still there to save once the run ends.
        expect(context.save.hasPendingUnsavedChanges.value).toBe(true);

        runExclusive.mockClear();
        await expect(context.saveService.handleSave()).resolves.toBe(false);
        await expect(context.saveService.handleSaveAs()).resolves.toBe(false);
        await expect(context.history.handleUndo()).resolves.toBe(false);
        await expect(context.history.handleRedo()).resolves.toBe(false);
        const pageOps = context.pageOps.forView(cast({}));
        await expect(pageOps.handlePageRotate([1], 90)).resolves.toBe(false);
        await expect(pageOps.pageOpsDelete([1], 3)).resolves.toBe(false);
        await expect(pageOps.pageOpsReorder([2, 1, 3])).resolves.toBe(false);
        expect(startedKinds()).toEqual([]);

        setOcrRunning(false);
        expect(context.isMutationLocked.value).toBe(false);
        expect(canMutatePages.value).toBe(true);
        expect(context.editState.value).toMatchObject({ canSave: true, isMutationLocked: false });
    });

    it('locks commits while a DjVu converts', () => {
        djvuConversion.converting!.value = true;
        expect(context.file.conversionState.value.isConverting).toBe(true);
        expect(context.isMutationLocked.value).toBe(true);
        expect(canMutatePages.value).toBe(false);
        djvuConversion.converting!.value = false;
        expect(context.isMutationLocked.value).toBe(false);
    });

    it('locks commits while a DOCX export holds the lease', async () => {
        const finished = Promise.withResolvers<undefined>();
        const running = controller.operationLease.runExclusive('docx-export', () => finished.promise);
        await vi.waitFor(() => {
            expect(controller.operationLease.activeKind.value).toBe('docx-export');
        });
        expect(context.isMutationLocked.value).toBe(true);
        expect(context.editState.value.isMutationLocked).toBe(true);
        finished.resolve(undefined);
        await running;
        expect(context.isMutationLocked.value).toBe(false);
    });

    // A raster export holds the lease only while it pins the revision it renders; its short turn queues like Save's.
    it.each(['raster-export', 'page-operation'] as const)(
        'leaves the document unlocked while a %s turn holds the lease, which queues later turns itself',
        async (kind) => {
            const finished = Promise.withResolvers<undefined>();
            const running = controller.operationLease.runExclusive(kind, () => finished.promise);
            await vi.waitFor(() => {
                expect(controller.operationLease.activeKind.value).toBe(kind);
            });
            expect(context.isMutationLocked.value).toBe(false);
            finished.resolve(undefined);
            await running;
        },
    );
});
