import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { ref } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TPdfSource } from '@app/types/pdfUi';
import { usePageStatusBar } from '@app/modules/workspace-shell/composables/usePageStatusBar';

const { showItemInFolderMock, statFileMock } = vi.hoisted(() => ({
    showItemInFolderMock: vi.fn(async () => true),
    statFileMock: vi.fn(async () => ({ size: 0 })),
}));

const platformApi = createPlatformApiFixture({
    overrides: {
        documentWindow: { showItemInFolder: showItemInFolderMock },
        documentFiles: {
            statFile: statFileMock,
        },
    },
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));

function documentPathRef(path: string) {
    return ref<TDocumentRef | null>(requireDocumentRef(path));
}

function pathPdfSource(path: string, size: number): TPdfSource {
    return {
        kind: 'path',
        path: requireDocumentRef(path),
        size,
    };
}

function createDeps(overrides: Partial<Parameters<typeof usePageStatusBar>[0]> = {}): Parameters<typeof usePageStatusBar>[0] {
    return {
        hasDocument: ref(true),
        pdfSrc: ref<TPdfSource | null>(null),
        pdfData: ref<Uint8Array | null>(null),
        originalPath: ref<TDocumentRef | null>(null),
        workingCopyPath: ref<TDocumentRef | null>(null),
        effectiveZoom: ref(1),
        canSave: ref(false),
        hasSaveFailure: ref(false),
        isAnySaving: ref(false),
        isHistoryBusy: ref(false),
        handleSave: vi.fn(async () => {}),
        ...overrides,
    };
}

describe('usePageStatusBar', () => {
    beforeEach(() => {
        showItemInFolderMock.mockClear();
        statFileMock.mockClear();
        statFileMock.mockResolvedValue({ size: 0 });
    });

    it('presents a failed save instead of a clean document', () => {
        vi.stubGlobal('useTypedI18n', () => ({
            locale: { value: 'en' },
            t: (key: string) => key,
        }));
        const hasSaveFailure = ref(true);
        const statusBar = usePageStatusBar(
            createDeps({
                pdfSrc: ref<TPdfSource | null>(pathPdfSource('/tmp/example.pdf', 1024)),
                canSave: ref(false),
                hasSaveFailure,
            }),
        );

        expect(statusBar.statusSaveDotState.value).toBe('failed');
        expect(statusBar.statusSaveDotTooltip.value).toBe('status.saveFailed');
        expect(statusBar.statusSaveDotAriaLabel.value).toBe('status.saveFailed');
        expect(statusBar.statusSaveDotCanSave.value).toBe(true);

        hasSaveFailure.value = false;

        expect(statusBar.statusSaveDotState.value).toBe('clean');
        expect(statusBar.statusSaveDotTooltip.value).toBe('status.allSaved');
    });

    it('holds size, zoom, and save state quiet until initial visual paint settles', async () => {
        vi.stubGlobal('useTypedI18n', () => ({
            locale: { value: 'en' },
            t: (key: string, params?: Record<string, unknown>) => (params ? `${key}:${JSON.stringify(params)}` : key),
        }));
        const isDocumentVisualPending = ref(true);
        const statusBar = usePageStatusBar(
            createDeps({
                pdfSrc: ref<TPdfSource | null>(pathPdfSource('/tmp/example.pdf', 2048)),
                originalPath: documentPathRef('/tmp/example.pdf'),
                workingCopyPath: documentPathRef('/tmp/work.pdf'),
                effectiveZoom: ref(1.24),
                isDocumentVisualPending,
                canSave: ref(true),
            }),
        );

        expect(statusBar.statusFilePath.value).toBe('/tmp/example.pdf');
        expect(statusBar.statusFileSizeLabel.value).toBe('');
        expect(statusBar.statusZoomLabel.value).toBe('');
        expect(statusBar.statusSaveDotState.value).toBe('idle');
        expect(statusBar.statusSaveDotCanSave.value).toBe(false);
        expect(statFileMock).not.toHaveBeenCalled();

        isDocumentVisualPending.value = false;

        expect(statusBar.statusFileSizeLabel.value).toContain('status.fileSizeValue');
        expect(statusBar.statusZoomLabel.value).toBe('status.zoomValue:{"zoom":124}');
        expect(statusBar.statusSaveDotState.value).toBe('dirty');
        expect(statusBar.statusSaveDotCanSave.value).toBe(true);
    });

    it('shows unsaved without offering Save when only non-saveable drafts are open', () => {
        vi.stubGlobal('useTypedI18n', () => ({
            locale: { value: 'en' },
            t: (key: string) => key,
        }));
        const statusBar = usePageStatusBar(
            createDeps({
                pdfSrc: ref<TPdfSource | null>(pathPdfSource('/tmp/example.pdf', 1024)),
                canSave: ref(false),
                hasUnsavedChanges: ref(true),
            }),
        );

        expect(statusBar.statusSaveDotState.value).toBe('dirty');
        expect(statusBar.statusSaveDotCanSave.value).toBe(false);
        expect(statusBar.statusSaveDotTooltip.value).toBe('status.unsavedChanges');
        expect(statusBar.statusSaveDotAriaLabel.value).toBe('status.unsavedChanges');
    });
});

// The status-bar reveal button must acknowledge a shell failure (I1).
it.each(['reject', 'false'])('#1608 reports a failed status-bar show-in-folder action (%s)', async (outcome) => {
    const messages: string[] = [];
    vi.stubGlobal('useToast', () => ({
        add: (notice: { title: string; description?: string }) => {
            messages.push([notice.title, notice.description].filter(Boolean).join(' '));
        },
    }));
    vi.stubGlobal('useTypedI18n', () => ({ locale: ref('en'), t: (key: string) => key }));
    if (outcome === 'false') {
        showItemInFolderMock.mockResolvedValueOnce(false);
    } else {
        showItemInFolderMock.mockRejectedValueOnce(new Error('File manager unavailable'));
    }
    try {
        await usePageStatusBar(createDeps({ originalPath: documentPathRef('/docs/a.pdf') })).handleStatusShowInFolderClick();
        expect(messages.join(' ')).toMatch(/folder|reveal/i);
    } finally {
        vi.unstubAllGlobals();
    }
});

beforeEach(() => {
    vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
});
