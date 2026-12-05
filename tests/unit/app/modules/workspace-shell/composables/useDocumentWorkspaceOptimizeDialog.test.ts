// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, createApp, defineComponent, nextTick, ref} from 'vue';
import {LOCALE_MESSAGES} from '@i18n-app';
import {formatTranslationLeaf, getNestedTranslationLeaf} from '@i18n-core';
import type {IPdfOptimizeCandidateResult, IPdfOptimizeInspection, IPdfOptimizeResult} from '@contracts/electronApiDocuments';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {createStaleRevisionError} from '@contracts/documentMutationErrors';
import type {TPdfOptimizeDraftOptions} from '@app/types/pdfOptimizeDraft';
import {
    formatPdfOptimizeReduction,
    readPdfOptimizeIneligibleReason,
    useDocumentWorkspaceOptimizeDialog,
} from '@app/modules/workspace-shell/composables/useDocumentWorkspaceOptimizeDialog';
import type {
    IOptimizedPdfCandidateSession,
    TOptimizedPdfCandidatePrepareOutcome,
    TOptimizedPdfCandidateSaveOutcome,
} from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';
import {createDeferred} from '@tests/unit/app/modules/workspace-shell/composables/file-operations/workspaceSaveServiceFixture';

const toastAdd = vi.fn();
vi.stubGlobal('useToast', () => ({add: toastAdd}));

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

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentMenuCapability: () => ({onPdfOptimizeProgress: () => () => undefined}),
}));

const encoder = vi.fn<(options: TPdfOptimizeDraftOptions) => Promise<Uint8Array | null>>();
vi.mock('@app/modules/workspace-shell/composables/pdfOptimizeDraftEncoder', () => ({
    createPdfOptimizeDraftEncoder: () => encoder,
}));

const SAMPLE = {pageNumber: 1, width: 200, height: 300, dpi: 96, png: new Uint8Array([1])};
function quality(jpegQuality: number): TPdfOptimizeDraftOptions {
    return {jpegQuality, imageScale: 1, maxDpi: null, colorMode: 'original'};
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

const SIZES = {
    preset: 'lossless' as const,
    originalBytes: 3_000_000,
    optimizedBytes: 3_100_000,
    optimizedPages: 0,
    pageCount: 3,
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
                tool: 'qpdf',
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
            saveOptimizedPdfCandidate: vi.fn<TOptimizeSaveService['saveOptimizedPdfCandidate']>(async () => ({outcome: 'cancelled'})),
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
    return {state, unmount};
}

async function flush() {
    for (let index = 0; index < 4; index += 1) {
        await nextTick();
        await Promise.resolve();
    }
}

beforeEach(() => {
    toastAdd.mockReset();
    encoder.mockReset().mockImplementation(async ({jpegQuality}) => new Uint8Array([jpegQuality]));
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

describe('readPdfOptimizeIneligibleReason', () => {
    it('reads which kind of document the platform refused', () => {
        expect(readPdfOptimizeIneligibleReason(new Error('Optimize PDF does not rewrite a signed PDF: it would no longer be one.'))).toBe(
            'signed',
        );
        expect(
            readPdfOptimizeIneligibleReason(new Error('Optimize PDF does not rewrite an encrypted PDF: it would no longer be one.')),
        ).toBe('encrypted');
        expect(readPdfOptimizeIneligibleReason(new Error('Optimize PDF does not rewrite a PDF/A-2b PDF: it would no longer be one.'))).toBe(
            'pdfa',
        );
        expect(readPdfOptimizeIneligibleReason(new Error('Optimize PDF does not rewrite a XFA PDF: it would no longer be one.'))).toBe(
            'xfa',
        );
        expect(readPdfOptimizeIneligibleReason(new Error('disk full'))).toBeNull();
    });
});

describe('useDocumentWorkspaceOptimizeDialog', () => {
    it('inspects the document when it opens', async () => {
        const {service} = createSaveService();
        const {state} = mountDialogState(service);

        state.openOptimizePdfForInteractionDialog();
        expect(state.optimizeInspection.value.status).toBe('loading');
        await flush();

        expect(state.optimizeInspection.value).toStrictEqual({status: 'ready', data: INSPECTION, ineligibleReason: null});
    });

    it('marks a document Optimize refuses as ineligible', async () => {
        const {service} = createSaveService();
        service.inspectPdfForOptimization.mockRejectedValueOnce(
            new Error('Optimize PDF does not rewrite a signed PDF: it would no longer be one.'),
        );
        const {state} = mountDialogState(service);

        state.openOptimizePdfForInteractionDialog();
        await flush();

        expect(state.optimizeInspection.value.status).toBe('ineligible');
        expect(state.optimizeInspection.value.ineligibleReason).toBe('signed');
        await state.handleOptimizeDialogSubmit({preset: 'lossless'});
        expect(service.prepareOptimizedPdfCandidate).not.toHaveBeenCalled();
    });

    it('holds a ready candidate and discards it when the dialog closes', async () => {
        const {service} = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session: readySession()});
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();

        await state.handleOptimizeDialogSubmit({preset: 'highQuality'});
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
        const {service, current} = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session: readySession()});
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({preset: 'highQuality'});

        current.value = false;
        await flush();

        expect(state.optimizeCandidate.value).toBeNull();
        expect(service.discardOptimizedPdfCandidate).toHaveBeenCalledExactlyOnceWith('candidate-1');
        expect(state.optimizeNotice.value?.kind).toBe('documentChanged');
    });

    it('suggests compressing images when lossless found nothing to remove', async () => {
        const {service} = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({
            status: 'declined',
            result: {...SIZES, outcome: 'not-smaller', validation: null},
        });
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();

        await state.handleOptimizeDialogSubmit({preset: 'lossless'});

        expect(state.optimizeNotice.value).toMatchObject({
            kind: 'notSmaller',
            suggestion: 'switchToHighQuality',
            options: {preset: 'lossless'},
        });
    });

    it('blames linearization when the settings asked for it', async () => {
        const {service} = createSaveService();
        const declined: Exclude<IPdfOptimizeCandidateResult, {outcome: 'ready'}> = {
            ...SIZES,
            preset: 'custom',
            outcome: 'not-smaller',
            validation: null,
        };
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'declined', result: declined});
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();

        await state.handleOptimizeDialogSubmit({preset: 'custom', settings: {mode: 'lossless', linearize: true}});

        expect(state.optimizeNotice.value?.suggestion).toBe('disableLinearize');
    });

    it('cancels the running preparation by its request', async () => {
        const {service} = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidatePrepareOutcome>();
        service.prepareOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();

        const run = state.handleOptimizeDialogSubmit({preset: 'balancedScanned'});
        expect(state.isOptimizeDialogRunning.value).toBe(true);
        const requestId = service.prepareOptimizedPdfCandidate.mock.calls[0]?.[1];
        state.handleCancelOptimize();
        expect(service.cancelPdfOptimize).toHaveBeenCalledExactlyOnceWith(requestId);
        expect(state.isOptimizeDialogCancelling.value).toBe(true);

        pending.resolve({status: 'cancelled'});
        await run;
        expect(state.isOptimizeDialogRunning.value).toBe(false);
        expect(state.optimizeNotice.value).toBeNull();
    });

    it('starts the save inside the click and keeps the candidate when the picker is closed', async () => {
        const {service} = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session: readySession()});
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({preset: 'highQuality'});

        state.handleSaveOptimizedCopy();
        expect(service.saveOptimizedPdfCandidate).toHaveBeenCalledOnce();
        expect(state.isOptimizeDialogSaving.value).toBe(true);
        await flush();

        expect(state.isOptimizeDialogSaving.value).toBe(false);
        expect(state.optimizeCandidate.value?.candidate.candidateId).toBe('candidate-1');
        expect(state.optimizeDialogOpen.value).toBe(true);
        expect(service.discardOptimizedPdfCandidate).not.toHaveBeenCalled();
    });

    it('closes with a success toast once the copy is saved and opened', async () => {
        const {service} = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session: readySession()});
        service.saveOptimizedPdfCandidate.mockResolvedValueOnce({outcome: 'saved', result: savedResult(), adoptionFailed: false});
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({preset: 'highQuality'});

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

    it('says the copy was saved when the tab could not switch to it', async () => {
        const {service} = createSaveService();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session: readySession()});
        service.saveOptimizedPdfCandidate.mockResolvedValueOnce({outcome: 'saved', result: savedResult(), adoptionFailed: true});
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({preset: 'highQuality'});

        state.handleSaveOptimizedCopy();
        await flush();

        expect(state.optimizeDialogOpen.value).toBe(false);
        expect(toastAdd).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'warning',
                title: 'Optimized copy saved',
                description: expect.stringContaining('scan-optimized.pdf was saved'),
            }),
        );
    });

    it('cannot be closed while the copy is being written', async () => {
        const {service} = createSaveService();
        const pending = createDeferred<TOptimizedPdfCandidateSaveOutcome>();
        service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session: readySession()});
        service.saveOptimizedPdfCandidate.mockReturnValueOnce(pending.promise);
        const {state} = mountDialogState(service);
        state.openOptimizePdfForInteractionDialog();
        await flush();
        await state.handleOptimizeDialogSubmit({preset: 'highQuality'});

        state.handleSaveOptimizedCopy();
        state.handleSaveOptimizedCopy();
        state.handleOptimizeDialogOpenChange(false);

        expect(service.saveOptimizedPdfCandidate).toHaveBeenCalledOnce();
        expect(state.optimizeDialogOpen.value).toBe(true);
        pending.resolve({outcome: 'cancelled'});
        await flush();
    });
});

describe('live Optimize draft', () => {
    it.each(['reply', 'error'])('drops an obsolete encode %s and encodes only the latest queued quality', async (completion) => {
        const {service} = createSaveService();
        const {state} = mountDialogState(service);
        const sample = createDeferred<typeof SAMPLE>();
        const first = createDeferred<Uint8Array>();
        service.capturePdfOptimizeDraftSample.mockReturnValueOnce(sample.promise);
        encoder.mockReturnValueOnce(first.promise);
        state.openOptimizePdfForInteractionDialog();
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
        expect(state.optimizeDraft.value).toMatchObject({status: 'ready', frame: {jpeg: new Uint8Array([65])}});
        state.handleOptimizeDraftOptions(quality(55));
        expect(state.optimizeDraft.value?.frame).toBeNull();
        await flush();
        expect(state.optimizeDraft.value?.frame?.jpeg).toEqual(new Uint8Array([55]));
    });

    it.each(['revision', 'edit', 'close and reopen', 'Ready'])('invalidates an in-flight draft on %s', async (event) => {
        const {service, source, editGeneration} = createSaveService();
        const {state} = mountDialogState(service);
        const first = createDeferred<Uint8Array>();
        encoder.mockReturnValueOnce(first.promise);
        state.openOptimizePdfForInteractionDialog();
        await flush();
        state.handleOptimizeDraftOptions(quality(80));
        await flush();
        const [, , signal] = service.capturePdfOptimizeDraftSample.mock.calls[0]!;

        if (event === 'revision') {
            source.value = {...source.value, revisionToken: requireDocumentRevisionToken('rev-2')};
        } else if (event === 'edit') {
            editGeneration.value += 1;
        } else if (event === 'close and reopen') {
            state.handleOptimizeDialogOpenChange(false);
            state.openOptimizePdfForInteractionDialog();
            await flush();
            state.handleOptimizeDraftOptions(quality(45));
            await flush();
        } else {
            const session = readySession('staged-copy');
            service.prepareOptimizedPdfCandidate.mockResolvedValueOnce({status: 'ready', session});
            await state.handleOptimizeDialogSubmit({preset: 'highQuality'});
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
        const {service} = createSaveService();
        const {state} = mountDialogState(service);
        service.capturePdfOptimizeDraftSample.mockRejectedValueOnce(createStaleRevisionError({}));
        state.openOptimizePdfForInteractionDialog();
        await flush();
        state.handleOptimizeDraftOptions(quality(80));
        await flush();
        expect(state.optimizeDraft.value).toBeNull();
        expect(state.optimizeNotice.value?.kind).toBe('documentChanged');
    });
});
