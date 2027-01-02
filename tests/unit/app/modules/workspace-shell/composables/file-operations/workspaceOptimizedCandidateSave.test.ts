import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { createDocumentPersistence } from '@app/modules/workspace-shell/composables/document-session/createDocumentPersistence';
import { cast } from '@tests/helpers/cast';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IPdfOptimizeCandidateResult, IPdfOptimizeResult, TPreparedPdfOptimizeCandidateSave } from '@contracts/electronApiDocuments';
import type { TRequestId } from '@contracts/shared';
import { createRequestId } from '@contracts/shared';
import type { IPdfPersistResult } from '@app/types/pdfUi';
import { setBrowserPlatformApi } from '@app/utils/platform';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import {
    createDeps,
    toastAddMock,
    useWorkspaceSaveServiceForTest,
} from '@tests/unit/app/modules/workspace-shell/composables/file-operations/workspaceSaveServiceFixture';
import type { IWorkspaceSaveDependencies } from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';

type TOptimizeCopyPersist = NonNullable<IWorkspaceSaveDependencies['persistence']['optimizeWorkingCopyAsCopy']>;

const SAVED_PATH = requireDocumentRef('browser://documents/scan-optimized.pdf');

const READY: Extract<IPdfOptimizeCandidateResult, { outcome: 'ready' }> = {
    outcome: 'ready',
    candidateId: 'candidate-1',
    validation: {
        isValid: true,
        tool: 'native',
        errors: [],
        warnings: [],
    },
    preset: 'balancedScanned',
    originalBytes: 2000,
    optimizedBytes: 1000,
    optimizedPages: 1,
    pageCount: 1,
};

function savedResult(): IPdfOptimizeResult {
    return {
        outcome: 'saved',
        path: SAVED_PATH,
        validation: READY.validation,
        preset: READY.preset,
        originalBytes: 2000,
        optimizedBytes: 1000,
        optimizedPages: 1,
        pageCount: 1,
    };
}

function installDocumentFiles(files: Record<string, unknown>) {
    setBrowserPlatformApi(
        createPlatformApiFixture({
            overrides: { documentFiles: files },
        }),
    );
}

/** The optimize-copy persistence: writes through the request's Optimize and adopts what it saved. */
function adoptingPersistence(
    adopt: (path: TDocumentRef) => IPdfPersistResult = (path) => ({
        success: true,
        outPath: path,
        saveMode: 'save_as_rewrite',
        didSaveAs: true,
    }),
) {
    return vi.fn<TOptimizeCopyPersist>(async (options, requestId, opts) => {
        const written = await opts.preparedOptimize!(requireDocumentRef('browser://documents/work.pdf'), options, requestId, undefined);
        opts.onResult?.(written);
        return written.path
            ? adopt(written.path)
            : {
                  success: false,
                  outPath: null,
                  saveMode: opts.saveMode,
                  didSaveAs: true,
                  abortReason: 'cancelled',
              };
    });
}

async function prepareReadyCandidate(
    service: ReturnType<typeof useWorkspaceSaveServiceForTest>,
    requestId: TRequestId = createRequestId('pdf-optimize'),
) {
    const outcome = await service.prepareOptimizedPdfCandidate({ preset: 'balancedScanned' }, requestId);
    if (outcome.status !== 'ready') {
        throw new Error(`Expected a ready candidate, got ${outcome.status}`);
    }
    return outcome.session;
}

beforeEach(() => {
    toastAddMock.mockReset();
});

describe('optimized PDF candidates in the save service', () => {
    it('discards a candidate an edit overtook while it was prepared', async () => {
        const discard = vi.fn(async () => true);
        const { deps } = createDeps();
        installDocumentFiles({
            prepareOptimizedPdfCandidate: vi.fn(async () => {
                deps.annotationDirty.value = true;
                return READY;
            }),
            discardOptimizedPdfCandidate: discard,
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(
            service.prepareOptimizedPdfCandidate({ preset: 'balancedScanned' }, createRequestId('pdf-optimize')),
        ).resolves.toStrictEqual({
            status: 'stale',
        });
        expect(discard).toHaveBeenCalledExactlyOnceWith('candidate-1');
    });

    it('saves the candidate and continues the document from the copy', async () => {
        const write = vi.fn<TPreparedPdfOptimizeCandidateSave>(async () => savedResult());
        installDocumentFiles({
            prepareOptimizedPdfCandidate: vi.fn(async () => READY),
            prepareSaveOptimizedPdfCandidate: vi.fn(async () => write),
        });
        const optimizeWorkingCopyAsCopy = adoptingPersistence();
        const { deps } = createDeps({ optimizeWorkingCopyAsCopy });
        const service = useWorkspaceSaveServiceForTest(deps);
        const session = await prepareReadyCandidate(service);

        const first = service.saveOptimizedPdfCandidate(session);
        await expect(service.saveOptimizedPdfCandidate(session)).resolves.toStrictEqual({ outcome: 'busy' });

        await expect(first).resolves.toStrictEqual({ outcome: 'saved', result: savedResult(), adoptionFailed: false });
        expect(write).toHaveBeenCalledExactlyOnceWith('browser://documents/work.pdf', 'candidate-1', undefined);
        expect(toastAddMock).not.toHaveBeenCalled();
    });

    it('keeps the tab on its edits when one arrives while the copy is written', async () => {
        const { deps } = createDeps();
        const write = vi.fn<TPreparedPdfOptimizeCandidateSave>(async () => {
            deps.annotationDirty.value = true;
            return savedResult();
        });
        installDocumentFiles({
            prepareOptimizedPdfCandidate: vi.fn(async () => READY),
            prepareSaveOptimizedPdfCandidate: vi.fn(async () => write),
        });
        const adopt = vi.fn((path: TDocumentRef): IPdfPersistResult => ({
            success: true,
            outPath: path,
            saveMode: 'save_as_rewrite',
            didSaveAs: true,
        }));
        deps.optimizeWorkingCopyAsCopy = adoptingPersistence(adopt);
        const service = useWorkspaceSaveServiceForTest(deps);
        const session = await prepareReadyCandidate(service);

        await expect(service.saveOptimizedPdfCandidate(session)).resolves.toStrictEqual({
            outcome: 'saved',
            result: savedResult(),
            adoptionFailed: true,
        });
        expect(adopt).not.toHaveBeenCalled();
    });

    it('refuses inspection and preparation for password-unlocked documents before flushing dirty edits', async () => {
        const inspect = vi.fn();
        const prepare = vi.fn();
        installDocumentFiles({
            inspectPdfForOptimization: inspect,
            prepareOptimizedPdfCandidate: prepare,
        });
        const annotationDirty = ref(true);
        const { deps } = createDeps({ wasEncrypted: ref(true), annotationDirty });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.inspectPdfForOptimization()).rejects.toThrow('Optimize PDF does not rewrite an encrypted PDF');
        await expect(service.prepareOptimizedPdfCandidate({ preset: 'lossless' }, createRequestId('pdf-optimize'))).rejects.toThrow(
            'Optimize PDF does not rewrite an encrypted PDF',
        );
        expect(inspect).not.toHaveBeenCalled();
        expect(prepare).not.toHaveBeenCalled();
        expect(annotationDirty.value).toBe(true);
    });

    it('keeps a clean document clean and the Ready candidate valid when Save Copy fails before writing', async () => {
        const write = vi
            .fn<TPreparedPdfOptimizeCandidateSave>()
            .mockRejectedValueOnce(new Error('No space left on device'))
            .mockResolvedValueOnce(savedResult());
        installDocumentFiles({
            prepareOptimizedPdfCandidate: vi.fn(async () => READY),
            prepareSaveOptimizedPdfCandidate: vi.fn(async () => write),
        });
        const { deps } = createDeps({ optimizeWorkingCopyAsCopy: adoptingPersistence() });
        const service = useWorkspaceSaveServiceForTest(deps);
        const session = await prepareReadyCandidate(service);

        await expect(service.saveOptimizedPdfCandidate(session)).resolves.toStrictEqual({ outcome: 'failed' });
        expect(toastAddMock).toHaveBeenCalledTimes(1);
        expect(service.hasSaveFailure.value).toBe(false);
        expect(service.canSave.value).toBe(false);
        expect(service.isOptimizedPdfCandidateCurrent(session)).toBe(true);

        await expect(service.saveOptimizedPdfCandidate(session)).resolves.toStrictEqual({
            outcome: 'saved',
            result: savedResult(),
            adoptionFailed: false,
        });
    });
});

describe('optimized copy adoption', () => {
    it('reports a copy written to disk when the document cannot switch to it', async () => {
        const workingPath = requireDocumentRef('browser://documents/work.pdf');
        setBrowserPlatformApi(
            createPlatformApiFixture({
                overrides: {
                    documentWorkingCopy: {
                        createWorkingCopyFromPath: vi.fn(async () => {
                            throw new Error('working copy storage full');
                        }),
                        cleanupFile: vi.fn(async () => undefined),
                    },
                },
            }),
        );
        const persistence = createDocumentPersistence(
            cast({
                workingCopyPath: ref(workingPath),
                originalPath: ref(requireDocumentRef('browser://documents/source.pdf')),
                documentRevisionToken: ref(null),
                isActiveWorkingCopy: (path: string) => path === workingPath,
            }),
            cast({ captureHistoryCleanState: () => vi.fn(async () => undefined) }),
        );
        const onResult = vi.fn();

        const persisted = await persistence.optimizeWorkingCopyAsCopy({ preset: 'balancedScanned' }, undefined, {
            onResult,
            preparedOptimize: vi.fn(async () => savedResult()),
        });

        expect(onResult).toHaveBeenCalledExactlyOnceWith(savedResult());
        expect(persisted).toMatchObject({
            success: false,
            failure: {
                reason: 'refresh-failed',
                phase: 'adopt-copy',
                externalWriteCommitted: true,
                message: 'working copy storage full',
            },
        });
    });

    function createAdoptionFailureHarness() {
        const previousWorkingPath = requireDocumentRef('browser://documents/work.pdf');
        const originalSignedPath = requireDocumentRef('browser://documents/signed-original.pdf');
        const saveAsPath = requireDocumentRef('browser://documents/signed-copy.pdf');
        const nextWorkingPath = requireDocumentRef('browser://documents/work-copy.pdf');
        const cleanupFile = vi.fn(async () => undefined);
        const writeOptimized = vi.fn<TPreparedPdfOptimizeCandidateSave>(async () => savedResult());
        setBrowserPlatformApi(
            createPlatformApiFixture({
                overrides: {
                    documentFiles: {
                        savePdfAs: vi.fn(async () => saveAsPath),
                        prepareOptimizedPdfCandidate: vi.fn(async () => READY),
                        prepareSaveOptimizedPdfCandidate: vi.fn(async () => writeOptimized),
                    },
                    documentWorkingCopy: {
                        createWorkingCopyFromPath: vi.fn(async () => nextWorkingPath),
                        cleanupFile,
                    },
                },
            }),
        );

        const workingCopyPath = ref(previousWorkingPath);
        const originalPath = ref(originalSignedPath);
        const requiresSaveAsOnFirstSave = ref(true);
        const documentRevisionToken = ref<string | null>('rev-1');
        const persistence = createDocumentPersistence(
            cast({
                workingCopyPath,
                originalPath,
                requiresSaveAsOnFirstSave,
                documentRevisionToken,
                pdfSrc: ref<null | Blob>(null),
                pdfReloadSrc: ref<null | Blob>(null),
                pdfData: ref<Uint8Array | null>(null),
                lastSaveMode: ref(null),
                isActiveWorkingCopy: (path: string) => workingCopyPath.value === path,
            }),
            cast({
                captureHistoryCleanState: () => vi.fn(async () => undefined),
                readPdfStateFromPath: vi.fn(async () => ({ pdfData: new Uint8Array([37, 80, 68, 70]), pdfSrc: new Blob() })),
                refreshDocumentRevisionToken: vi.fn(async () => {
                    throw new Error('revision lookup failed');
                }),
                deferPdfConformanceProfile: vi.fn(),
                toPdfBlob: () => new Blob(),
            }),
        );

        const { deps } = createDeps({
            workingCopyPath,
            originalPath,
            documentRevisionToken: cast(documentRevisionToken),
            saveWorkingCopyAs: persistence.saveWorkingCopyAs,
            optimizeWorkingCopyAsCopy: persistence.optimizeWorkingCopyAsCopy,
        });
        return {
            service: useWorkspaceSaveServiceForTest(deps),
            previousWorkingPath,
            originalSignedPath,
            nextWorkingPath,
            workingCopyPath,
            originalPath,
            requiresSaveAsOnFirstSave,
            cleanupFile,
        };
    }

    it('keeps original path, Save As protection, and working copy when Save As adoption fails', async () => {
        const harness = createAdoptionFailureHarness();

        await expect(harness.service.handleSaveAs()).resolves.toBe(false);
        expect(harness.workingCopyPath.value).toBe(harness.previousWorkingPath);
        expect(harness.originalPath.value).toBe(harness.originalSignedPath);
        expect(harness.requiresSaveAsOnFirstSave.value).toBe(true);
        expect(harness.cleanupFile).toHaveBeenCalledWith(harness.nextWorkingPath);
        expect(harness.cleanupFile).not.toHaveBeenCalledWith(harness.previousWorkingPath);
    });

    it('keeps original path, Save As protection, and working copy when Optimize Copy adoption fails', async () => {
        const harness = createAdoptionFailureHarness();

        const session = await prepareReadyCandidate(harness.service);
        await expect(harness.service.saveOptimizedPdfCandidate(session)).resolves.toStrictEqual({
            outcome: 'saved',
            result: savedResult(),
            adoptionFailed: true,
        });
        expect(harness.workingCopyPath.value).toBe(harness.previousWorkingPath);
        expect(harness.originalPath.value).toBe(harness.originalSignedPath);
        expect(harness.requiresSaveAsOnFirstSave.value).toBe(true);
        expect(harness.cleanupFile).toHaveBeenCalledWith(harness.nextWorkingPath);
        expect(harness.cleanupFile).not.toHaveBeenCalledWith(harness.previousWorkingPath);
    });
});
