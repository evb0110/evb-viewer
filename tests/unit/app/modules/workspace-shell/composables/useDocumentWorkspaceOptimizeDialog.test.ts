// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, nextTick, ref } from 'vue';
import { LOCALE_MESSAGES } from '@i18n-app';
import { formatTranslationLeaf, getNestedTranslationLeaf } from '@i18n-core';
import type { IPdfOptimizeInspection, IPdfOptimizeResult } from '@contracts/electronApiDocuments';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import type { TPdfOptimizeDraftOptions } from '@app/types/pdfOptimizeDraft';
import {
    formatPdfOptimizeReduction,
    useDocumentWorkspaceOptimizeDialog,
} from '@app/modules/workspace-shell/composables/useDocumentWorkspaceOptimizeDialog';
import type {
    IOptimizedPdfCandidateSession,
    TOptimizedPdfCandidatePrepareOutcome,
    TOptimizedPdfCandidateSaveOutcome,
} from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';
import { createDeferred } from '@tests/unit/app/modules/workspace-shell/composables/file-operations/workspaceSaveServiceFixture';

const toastAdd = vi.fn();
vi.stubGlobal('useToast', () => ({ add: toastAdd }));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string | number>) => {
            const leaf = getNestedTranslationLeaf(LOCALE_MESSAGES.en, key);
            if (leaf === null) {
                throw new Error(`Unknown i18n key in test: "${key}"`);
            }
            return formatTranslationLeaf(leaf, params, 'en');
        },
        locale: ref('en'),
    }),
}));

const showItemInFolder = vi.fn(async () => true);
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentMenuCapability: () => ({ onPdfOptimizeProgress: () => () => undefined }),
    getDocumentWindowCapability: () => ({
        setWindowTitle: async () => undefined,
        showItemInFolder,
    }),
}));

const encoder = vi.fn<(options: TPdfOptimizeDraftOptions) => Promise<Uint8Array | null>>();
vi.mock('@app/modules/workspace-shell/composables/pdfOptimizeDraftEncoder', () => ({
    createPdfOptimizeDraftEncoder: () => encoder,
}));

const SAMPLE = { pageNumber: 1, width: 200, height: 300, dpi: 96, png: new Uint8Array([1]) };
function quality(jpegQuality: number): TPdfOptimizeDraftOptions {
    return { jpegQuality, imageScale: 1, maxDpi: null, colorMode: 'original' };
}

const INSPECTION: IPdfOptimizeInspection = {
    pageCount: 3,
    fileBytes: 3_000_000,
    isPartial: false,
    bytesBreakdown: {
        jpegImages: 2_000_000,
        flateOrRawImages: 500_000,
        monochromeImages: 0,
        otherImages: 0,
        fonts: 100_000,
        contentStreams: 100_000,
        thumbnails: 0,
        other: 300_000,
    },
    imageSummary: {
        imageCount: 3,
        jpegCount: 2,
        flateOrRawCount: 1,
        monochromeCount: 0,
        minDpi: 300,
        maxDpi: 600,
        medianDpi: 300,
    },
    pageSummary: {
        scannedEligiblePages: 3,
        mixedPages: 0,
        vectorOrTextOnlyPages: 0,
    },
};

function readySession(candidateId = 'candidate-1'): IOptimizedPdfCandidateSession {
    return {
        sessionKey: 'session-1',
        sessionPath: requireDocumentRef('browser://documents/work.pdf'),
        revisionToken: null,
        editGeneration: 0,
        candidate: {
            outcome: 'ready',
            candidateId,
            validation: {
                isValid: true,
                tool: 'native',
                errors: [],
                warnings: [],
            },
            preset: 'highQuality',
            originalBytes: 3_000_000,
            optimizedBytes: 2_990_000,
            optimizedPages: 1,
            pageCount: 3,
        },
    };
}

function savedResult(): IPdfOptimizeResult {
    return {
        outcome: 'saved',
        path: requireDocumentRef('browser://documents/scan-optimized.pdf'),
        validation: null,
        preset: 'highQuality',
        originalBytes: 3_000_000,
        optimizedBytes: 2_990_000,
        optimizedPages: 1,
        pageCount: 3,
    };
}

type TOptimizeSaveService = Parameters<typeof useDocumentWorkspaceOptimizeDialog>[0];

function createSaveService() {
    const current = ref(true);
    const source = ref({
        sessionKey: 'session-1',
        sessionPath: requireDocumentRef('browser://documents/work.pdf'),
        revisionToken: requireDocumentRevisionToken('rev-1'),
    });
    const editGeneration = ref(0);
    return {
        current,
        source,
        editGeneration,
        service: {
            canSave: computed(() => false),
            optimizeDraftSource: computed(() => source.value),
            optimizeCandidateEditGeneration: editGeneration,
            capturePdfOptimizeDraftSample: vi.fn<TOptimizeSaveService['capturePdfOptimizeDraftSample']>(async () => SAMPLE),
            isOptimizedPdfCandidateCurrent: vi.fn<TOptimizeSaveService['isOptimizedPdfCandidateCurrent']>(() => current.value),
            inspectPdfForOptimization: vi.fn<TOptimizeSaveService['inspectPdfForOptimization']>(async () => INSPECTION),
            prepareOptimizedPdfCandidate: vi.fn<TOptimizeSaveService['prepareOptimizedPdfCandidate']>(async () => ({
                status: 'unavailable',
            })),
            cancelPdfOptimize: vi.fn<TOptimizeSaveService['cancelPdfOptimize']>(),
            discardOptimizedPdfCandidate: vi.fn<TOptimizeSaveService['discardOptimizedPdfCandidate']>(),
            renderOptimizedPdfPreviewPair: vi.fn<TOptimizeSaveService['renderOptimizedPdfPreviewPair']>(async () => null),
            saveOptimizedPdfCandidate: vi.fn<TOptimizeSaveService['saveOptimizedPdfCandidate']>(async () => ({ outcome: 'cancelled' })),
        } satisfies TOptimizeSaveService,
    };
}

const activeUnmounts = new Set<() => void>();

function mountDialogState(service: ReturnType<typeof createSaveService>['service'], readEditState = () => '') {
    let state!: ReturnType<typeof useDocumentWorkspaceOptimizeDialog>;
    const host = document.createElement('div');
    const app = createApp(
        defineComponent({
            setup() {
                state = useDocumentWorkspaceOptimizeDialog(service, readEditState);
                return () => null;
            },
        }),
    );
    app.mount(host);
    const unmount = () => {
        app.unmount();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return { state, unmount };
}

async function flush() {
    for (let index = 0; index < 4; index += 1) {
        await nextTick();
        await Promise.resolve();
    }
}

beforeEach(() => {
    toastAdd.mockReset();
    showItemInFolder.mockReset().mockResolvedValue(true);
    encoder.mockReset().mockImplementation(async ({ jpegQuality }) => new Uint8Array([jpegQuality]));
});

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

describe('formatPdfOptimizeReduction', () => {
    it('never rounds a saving under one percent up to one', () => {
        expect(formatPdfOptimizeReduction(1000, 995)).toBe('<1%');
        expect(formatPdfOptimizeReduction(1000, 999)).toBe('<1%');
        expect(formatPdfOptimizeReduction(1000, 990)).toBe('1%');
        expect(formatPdfOptimizeReduction(1000, 300)).toBe('70%');
        expect(formatPdfOptimizeReduction(1000, 1000)).toBe('0%');
    });
});

describe('useDocumentWorkspaceOptimizeDialog', () => {
    it('marks a document Optimize refuses as ineligible', async () => {
        const { service } = createSaveService();
        service.inspectPdfForOptimization.mockRejectedValueOnce(
            new Error('Optimize PDF does not rewrite a signed PDF: it would no longer be one.'),
        );
        const { state } = mountDialogState(service);

        state.openOptimizeDialog();
        await flush();

        expect(state.optimizeInspection.value.status).toBe('ineligible');
        expect(state.optimizeInspection.value.ineligibleReason).toBe('signed');
        await state.handleOptimizeDialogSubmit({ preset: 'lossless' });
        expect(service.prepareOptimizedPdfCandidate).not.toHaveBeenCalled();
    });

    it('keeps a PDF/A document inspectable and surfaces its pdfaLevel for opt-in removal', async () => {
        const { service } = createSaveService();
        service.inspectPdfForOptimization.mockResolvedValueOnce({ ...INSPECTION, pdfaLevel: 'PDF/A-3B' });
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        const { state } = mountDialogState(service);

        state.openOptimizeDialog();
        await flush();

        expect(state.optimizeInspection.value.status).toBe('ready');
        expect(state.optimizeInspection.value.ineligibleReason).toBeNull();
        expect(state.optimizeInspection.value.pdfaLevel).toBe('PDF/A-3B');

        await state.handleOptimizeDialogSubmit({ preset: 'balancedScanned', removePdfa: true });
        expect(service.prepareOptimizedPdfCandidate).toHaveBeenCalledWith(
            { preset: 'balancedScanned', removePdfa: true },
            expect.any(String),
        );
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('candidate-1');
    });

    it('surfaces a PDF/A refusal during submit as opt-in pdfaLevel rather than hard ineligibility', async () => {
        const { service } = createSaveService();
        service.inspectPdfForOptimization.mockRejectedValueOnce(new Error('transient inspect failure'));
        service.prepareOptimizedPdfCandidate.mockRejectedValueOnce(
            new Error('Optimize PDF does not rewrite a PDF/A-2B PDF: it would no longer be one.'),
        );
        const { state } = mountDialogState(service);

        state.openOptimizeDialog();
        await flush();
        expect(state.optimizeInspection.value.status).toBe('error');

        await state.handleOptimizeDialogSubmit({ preset: 'lossless' });
        expect(state.optimizeInspection.value.status).toBe('error');
        expect(state.optimizeInspection.value.ineligibleReason).toBeNull();
        expect(state.optimizeInspection.value.pdfaLevel).toBe('PDF/A-2B');
        expect(state.optimizeNotice.value).toBeNull();
    });

    it('holds a ready candidate and discards it when the dialog closes', async () => {
        const { service } = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();

        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('candidate-1');
        expect(state.optimizeReadySizes.value).toStrictEqual({
            original: '2.86 MB',
            optimized: '2.85 MB',
            percent: '<1%',
        });

        state.handleOptimizeDialogOpenChange(false);
        expect(state.optimizeDialogOpen.value).toBe(false);
        expect(state.optimizeCandidate.value).toBeNull();
        expect(service.discardOptimizedPdfCandidate).toHaveBeenCalledExactlyOnceWith('candidate-1');
    });

    it('drops the candidate when the document changes under it', async () => {
        const { service, current } = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });

        current.value = false;
        await flush();

        expect(state.optimizeCandidate.value).toBeNull();
        expect(service.discardOptimizedPdfCandidate).toHaveBeenCalledExactlyOnceWith('candidate-1');
        expect(state.optimizeNotice.value?.kind).toBe('documentChanged');
    });

    it('cancels the running preparation by its request', async () => {
        const { service } = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidatePrepareOutcome>();
        service.prepareOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();

        const run = state.handleOptimizeDialogSubmit({ preset: 'balancedScanned' });
        expect(state.isOptimizeDialogRunning.value).toBe(true);
        const requestId = service.prepareOptimizedPdfCandidate.mock.calls[0]?.[1];
        state.handleCancelOptimize();
        expect(service.cancelPdfOptimize).toHaveBeenCalledExactlyOnceWith(requestId);
        expect(state.isOptimizeDialogCancelling.value).toBe(true);

        pending.resolve({ status: 'cancelled' });
        await run;
        expect(state.isOptimizeDialogRunning.value).toBe(false);
        expect(state.optimizeNotice.value).toBeNull();
    });

    it('closes with a success toast once the copy is saved and opened', async () => {
        const { service } = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        service.saveOptimizedPdfCandidate.mockResolvedValueOnce({ outcome: 'saved', result: savedResult(), adoptionFailed: false });
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });

        state.handleSaveOptimizedCopy();
        await flush();

        expect(state.optimizeDialogOpen.value).toBe(false);
        expect(toastAdd).toHaveBeenCalledExactlyOnceWith({
            color: 'success',
            title: 'Optimized PDF saved',
            description: '2.86 MB → 2.85 MB (<1% smaller)',
        });
        // The platform removed the saved candidate itself.
        expect(service.discardOptimizedPdfCandidate).not.toHaveBeenCalled();
    });

    it('adds a Reveal in Folder action on desktop when an optimized copy is saved or adoption fails', async () => {
        const { service } = createSaveService();
        const desktopPath = requireDocumentRef('/Users/tester/Documents/scan-optimized.pdf');
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        service.saveOptimizedPdfCandidate.mockResolvedValueOnce({
            outcome: 'saved',
            result: { ...savedResult(), path: desktopPath },
            adoptionFailed: true,
        });
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });

        state.handleSaveOptimizedCopy();
        await flush();

        expect(toastAdd).toHaveBeenCalledOnce();
        const payload = toastAdd.mock.calls[0]![0] as {
            color: string;
            duration?: number;
            actions?: Array<{ label: string; icon?: string; onClick: () => void }>;
        };
        expect(payload.color).toBe('warning');
        expect(payload.duration).toBe(8_000);
        expect(payload.actions).toHaveLength(2);
        expect(payload.actions![1]).toMatchObject({
            label: 'Reveal in Folder',
            icon: 'i-ph-folder-open',
        });

        payload.actions![1]!.onClick();
        await vi.waitFor(() => {
            expect(showItemInFolder).toHaveBeenCalledExactlyOnceWith(desktopPath);
        });
    });

    it('cannot be closed while the copy is being written', async () => {
        const { service } = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidateSaveOutcome>();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        service.saveOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });

        state.handleSaveOptimizedCopy();
        state.handleSaveOptimizedCopy();
        state.handleOptimizeDialogOpenChange(false);

        expect(service.saveOptimizedPdfCandidate).toHaveBeenCalledOnce();
        expect(state.optimizeDialogOpen.value).toBe(true);
        pending.resolve({ outcome: 'cancelled' });
        await flush();
    });
});

describe('Optimize hide and reveal', () => {
    it('hides on Esc during a run without cancelling it, and reveals the same run', async () => {
        const { service } = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidatePrepareOutcome>();
        service.prepareOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        const session = state.optimizeSession.value;
        const run = state.handleOptimizeDialogSubmit({ preset: 'balancedScanned' });
        const requestId = service.prepareOptimizedPdfCandidate.mock.calls[0]?.[1];

        state.handleOptimizeDialogOpenChange(false);
        expect(state.optimizeDialogOpen.value).toBe(false);
        expect(state.isOptimizeDialogRunning.value).toBe(true);
        expect(service.cancelPdfOptimize).not.toHaveBeenCalled();

        state.openOptimizeDialog();
        expect(state.optimizeDialogOpen.value).toBe(true);
        expect(state.isOptimizeDialogRunning.value).toBe(true);
        expect(state.optimizeSession.value).toBe(session);
        expect(service.inspectPdfForOptimization).toHaveBeenCalledOnce();

        // The explicit Cancel is the only way to end the run.
        state.handleCancelOptimize();
        expect(service.cancelPdfOptimize).toHaveBeenCalledExactlyOnceWith(requestId);
        pending.resolve({ status: 'cancelled' });
        await run;
    });

    it('keeps a candidate that finished behind the hidden dialog and reveals it without starting over', async () => {
        const { service } = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidatePrepareOutcome>();
        service.prepareOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        const session = state.optimizeSession.value;
        const run = state.handleOptimizeDialogSubmit({ preset: 'highQuality' });
        state.handleOptimizeDialogOpenChange(false);

        pending.resolve({ status: 'ready', session: readySession() });
        await run;
        expect(state.optimizeDialogOpen.value).toBe(false);
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('candidate-1');

        // The menu command and the activity row's Details both land here.
        state.openOptimizeDialog();
        expect(state.optimizeDialogOpen.value).toBe(true);
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('candidate-1');
        expect(state.optimizeSession.value).toBe(session);
        expect(service.discardOptimizedPdfCandidate).not.toHaveBeenCalled();
        expect(service.inspectPdfForOptimization).toHaveBeenCalledOnce();

        // Closing a shown candidate still ends the session.
        state.handleOptimizeDialogOpenChange(false);
        expect(state.optimizeCandidate.value).toBeNull();
        expect(service.discardOptimizedPdfCandidate).toHaveBeenCalledExactlyOnceWith('candidate-1');
    });

    it('opening again while the dialog shows a candidate keeps that candidate', async () => {
        const { service } = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession() });
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });

        state.openOptimizeDialog();
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('candidate-1');
        expect(service.discardOptimizedPdfCandidate).not.toHaveBeenCalled();
    });

    it('starts a fresh session once a hidden run ends with nothing to show', async () => {
        const { service } = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidatePrepareOutcome>();
        service.prepareOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        const session = state.optimizeSession.value;
        const run = state.handleOptimizeDialogSubmit({ preset: 'highQuality' });
        state.handleOptimizeDialogOpenChange(false);
        state.handleCancelOptimize();
        pending.resolve({ status: 'cancelled' });
        await run;

        state.openOptimizeDialog();
        await flush();
        expect(state.optimizeSession.value).not.toBe(session);
        expect(service.inspectPdfForOptimization).toHaveBeenCalledTimes(2);
    });
});

describe('live Optimize draft', () => {
    it.each(['reply', 'error'])('drops an obsolete encode %s and encodes only the latest queued quality', async (completion) => {
        const { service } = createSaveService();
        const { state } = mountDialogState(service);
        const sample = createDeferred<typeof SAMPLE>();
        const first = createDeferred<Uint8Array>();
        service.capturePdfOptimizeDraftSample.mockReturnValueOnce(sample.promise);
        encoder.mockReturnValueOnce(first.promise);
        state.openOptimizeDialog();
        await flush();

        state.handleOptimizeDraftOptions(quality(80));
        sample.resolve(SAMPLE);
        await flush();
        expect(encoder).toHaveBeenCalledExactlyOnceWith(quality(80));
        state.handleOptimizeDraftOptions(quality(45));
        state.handleOptimizeDraftOptions(quality(65));
        state.handleSaveOptimizedCopy();
        expect(state.optimizeDraft.value?.frame).toBeNull();
        expect(service.saveOptimizedPdfCandidate).not.toHaveBeenCalled();
        expect(service.capturePdfOptimizeDraftSample).toHaveBeenCalledOnce();

        if (completion === 'reply') {
            first.resolve(new Uint8Array([80]));
        } else {
            first.reject(new Error('obsolete'));
        }
        await flush();
        expect(encoder.mock.calls).toEqual([[quality(80)], [quality(65)]]);
        expect(state.optimizeDraft.value).toMatchObject({ status: 'ready', frame: { jpeg: new Uint8Array([65]) } });
        // The page's last frame stays under the loading indicator until the new quality replaces it.
        state.handleOptimizeDraftOptions(quality(55));
        expect(state.optimizeDraft.value).toMatchObject({ status: 'loading', frame: { jpeg: new Uint8Array([65]) } });
        await flush();
        expect(state.optimizeDraft.value?.frame?.jpeg).toEqual(new Uint8Array([55]));
    });

    it.each(['revision', 'edit', 'close and reopen', 'Ready'])('invalidates an in-flight draft on %s', async (event) => {
        const { service, source, editGeneration } = createSaveService();
        const { state } = mountDialogState(service);
        const first = createDeferred<Uint8Array>();
        encoder.mockReturnValueOnce(first.promise);
        state.openOptimizeDialog();
        await flush();
        state.handleOptimizeDraftOptions(quality(80));
        await flush();
        const [, , signal] = service.capturePdfOptimizeDraftSample.mock.calls[0]!;

        if (event === 'revision') {
            source.value = { ...source.value, revisionToken: requireDocumentRevisionToken('rev-2') };
        } else if (event === 'edit') {
            editGeneration.value += 1;
        } else if (event === 'close and reopen') {
            state.handleOptimizeDialogOpenChange(false);
            state.openOptimizeDialog();
            await flush();
            state.handleOptimizeDraftOptions(quality(45));
            await flush();
        } else {
            const session = readySession('staged-copy');
            service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session });
            await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });
            state.handleSaveOptimizedCopy();
            expect(service.saveOptimizedPdfCandidate).toHaveBeenCalledExactlyOnceWith(session);
        }

        expect(signal.aborted).toBe(true);
        first.resolve(new Uint8Array([80]));
        await flush();
        if (event === 'close and reopen') {
            expect(state.optimizeDraft.value?.frame?.jpeg).toEqual(new Uint8Array([45]));
        } else {
            expect(state.optimizeDraft.value).toBeNull();
        }
        if (event === 'revision' || event === 'edit') {
            expect(state.optimizeNotice.value?.kind).toBe('documentChanged');
        }
    });

    it('reports a stale platform revision as document changed', async () => {
        const { service } = createSaveService();
        const { state } = mountDialogState(service);
        service.capturePdfOptimizeDraftSample.mockRejectedValueOnce(createStaleRevisionError({}));
        state.openOptimizeDialog();
        await flush();
        state.handleOptimizeDraftOptions(quality(80));
        await flush();
        expect(state.optimizeDraft.value).toBeNull();
        expect(state.optimizeNotice.value?.kind).toBe('documentChanged');
    });

    it('preserves a candidate that settles concurrently with an explicit Hide click', async () => {
        const { service } = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({ status: 'ready', session: readySession('race-candidate') });
        const { state } = mountDialogState(service);
        state.openOptimizeDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({ preset: 'highQuality' });
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('race-candidate');

        state.handleHideOptimizeDialog();
        expect(state.optimizeDialogOpen.value).toBe(false);
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('race-candidate');
        expect(service.discardOptimizedPdfCandidate).not.toHaveBeenCalled();
    });
});
