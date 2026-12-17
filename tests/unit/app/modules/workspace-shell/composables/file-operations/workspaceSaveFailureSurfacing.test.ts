import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, ref } from 'vue';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import { requireEpochMs } from '@contracts/timestamps';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageIndex } from '@contracts/pageNumbers';
import { BrowserLogger } from '@app/utils/browserLogger';
import {
    createDeps,
    createShapeAnnotation,
    expectWorkspaceSaveNotMarked,
    toastAddMock,
    type TPdfNativeMutationSave,
    useWorkspaceSaveServiceForTest,
} from '@tests/unit/app/modules/workspace-shell/composables/file-operations/workspaceSaveServiceFixture';
import { toastDescriptionContaining } from '@tests/helpers/toastDescription';

type TSaveFixtureDeps = ReturnType<typeof createDeps>['deps'];

/** The user opened a different file while a save was still running. */
function replaceOpenDocument(deps: TSaveFixtureDeps) {
    deps.originalPath.value = requireDocumentRef('/tmp/other-source.pdf');
    deps.workingCopyPath.value = requireDocumentRef('/tmp/other-work.pdf');
    deps.documentRevisionToken.value = requireDocumentRevisionToken('rev-other');
}

/** The same document session moved to a new revision without reopening. */
function reopenSameDocument(deps: TSaveFixtureDeps) {
    deps.documentSessionKey.value = 'document-session-2';
    deps.documentRevisionToken.value = requireDocumentRevisionToken('rev-2');
}

/** An unsaved shape edit, which Save writes through the native mutation path. */
function unsavedShapeEdit() {
    return {
        totalPages: ref(2),
        hasShapeChanges: vi.fn(() => true),
        getAllShapes: vi.fn(() => [createShapeAnnotation()]),
    };
}

describe('workspace save failure surfacing', () => {
    beforeEach(() => {
        toastAddMock.mockClear();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('reports the revision committed by a successful save', async () => {
        const committed = requireDocumentRevisionToken('rev-own-save');
        const revision = ref(requireDocumentRevisionToken('rev-before-save'));
        const receipts: Array<typeof committed> = [];
        const { deps } = createDeps({
            documentRevisionToken: revision,
            hasPendingUnsavedChanges: computed(() => true),
            saveWorkingCopy: async () => {
                revision.value = committed;
                return {
                    success: true,
                    documentRevision: {
                        version: 1,
                        token: committed,
                        documentRef: requireDocumentRef('/tmp/work.pdf'),
                        authority: 'electron-working-copy',
                        contentRevision: 2,
                        mintedAt: requireEpochMs(1),
                    },
                    outPath: requireDocumentRef('/tmp/work.pdf'),
                    saveMode: 'rewrite',
                    didSaveAs: false,
                };
            },
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave((token) => receipts.push(token))).resolves.toBe(true);
        expect(receipts).toEqual([committed]);
        expect(revision.value).toBe(committed);
    });

    it('saves dirty changes before optimizing the PDF for interaction', async () => {
        const saveCalls: string[] = [];
        const shapesDirty = ref(true);
        const { deps } = createDeps({
            ...unsavedShapeEdit(),
            hasShapeChanges: vi.fn(() => shapesDirty.value),
            optimizeWorkingCopy: vi.fn(async () => {
                saveCalls.push('optimize');
                return {
                    success: true,
                    outPath: requireDocumentRef('/tmp/work.pdf'),
                    saveMode: 'rewrite' as const,
                    didSaveAs: false,
                };
            }),
            trySavePdfNativeMutations: vi.fn(async () => {
                saveCalls.push('save');
                shapesDirty.value = false;
                return {
                    success: true,
                    outPath: requireDocumentRef('/tmp/work.pdf'),
                    saveMode: 'rewrite' as const,
                    didSaveAs: false,
                };
            }),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleOptimizePdfForInteraction()).resolves.toBe(true);

        expect(saveCalls).toEqual(['save', 'optimize']);
    });

    it('reports a validation rejection instead of returning a silent false', async () => {
        const { deps } = createDeps({
            validatePdfPath: vi.fn(async () => ({
                isValid: false,
                tool: 'native' as const,
                errors: ['xref table is damaged'],
                warnings: [],
            })),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);

        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining('errors.save.validation'),
            }),
        );
        expect(service.hasSaveFailure.value).toBe(true);
        expectWorkspaceSaveNotMarked(deps);
    });

    it('reports a failed open-note persistence', async () => {
        const { deps } = createDeps({
            annotationDirty: ref(true),
            annotationNoteWindowsCount: ref(1),
            persistAllAnnotationNotes: vi.fn(async () => false),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);

        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining('errors.save.openNotes'),
            }),
        );
        expect(service.hasSaveFailure.value).toBe(true);
        expect(deps.trySavePdfNativeMutations).not.toHaveBeenCalled();
    });

    it.each(['ENOSPC: recovery volume is full', 'Recovery capture rejected the accepted text'])(
        'retains dirty work and the original after preparation fails: %s',
        async (cause) => {
            vi.spyOn(console, 'error').mockImplementation(() => undefined);
            const annotationDirty = ref(true);
            let published = 'original bytes';
            const preparation = vi.fn(async (): Promise<void> => {
                throw new Error(cause);
            });
            const { deps } = createDeps({
                annotationDirty,
                commitPdfEditorsForSave: preparation,
                markAnnotationSaved: vi.fn(() => {
                    annotationDirty.value = false;
                }),
                hasShapeChanges: () => true,
                getAllShapes: () => [createShapeAnnotation()],
                trySavePdfNativeMutations: vi.fn(async () => {
                    published = 'accepted text';
                    return {
                        success: true,
                        outPath: requireDocumentRef('/tmp/source.pdf'),
                        saveMode: 'rewrite' as const,
                        didSaveAs: false,
                    };
                }),
            });
            const service = useWorkspaceSaveServiceForTest(deps);

            await expect(service.handleSave()).resolves.toBe(false);
            expect(published).toBe('original bytes');
            expect(annotationDirty.value).toBe(true);
            expect(service.hasSaveFailure.value).toBe(true);
            expect(service.isAnySaving.value).toBe(false);

            preparation.mockResolvedValue(undefined);
            await expect(service.handleSave()).resolves.toBe(true);
            expect(published).toBe('accepted text');
            expect(annotationDirty.value).toBe(false);
            expect(service.hasSaveFailure.value).toBe(false);
        },
    );

    it('says nothing about a replaced document when the persist of the old one was refused', async () => {
        const { deps } = createDeps(unsavedShapeEdit());
        deps.trySavePdfNativeMutations = vi.fn(async () => {
            replaceOpenDocument(deps);
            return {
                success: false,
                outPath: null,
                saveMode: 'rewrite' as const,
                didSaveAs: false,
            };
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);

        expect(toastAddMock).not.toHaveBeenCalled();
        expect(service.hasSaveFailure.value).toBe(false);
    });

    it('stages dirty Repair edits into the working copy before invoking the repair writer', async () => {
        const trySavePdfNativeMutations = vi.fn(async (_mutations: unknown, options: Parameters<TPdfNativeMutationSave>[1]) => {
            expect(options.workingCopyOnly).toBe(true);
            return {
                success: true,
                outPath: requireDocumentRef('/tmp/work.pdf'),
                saveMode: 'rewrite' as const,
                didSaveAs: false,
            };
        });
        const repairWorkingCopy = vi.fn(async (options: Parameters<NonNullable<TSaveFixtureDeps['repairWorkingCopy']>>[0]) => {
            expect(options.expectedDocumentRevisionToken).toBe(requireDocumentRevisionToken('rev-1'));
            return {
                success: true,
                outPath: requireDocumentRef('/tmp/source.pdf'),
                saveMode: 'rewrite' as const,
                didSaveAs: false,
            };
        });
        const { deps } = createDeps({
            annotationDirty: ref(true),
            pageLabelsDirty: ref(true),
            pageLabelRanges: ref([
                {
                    startPage: 1,
                    style: 'D',
                    prefix: 'pending-',
                    startNumber: 1,
                },
            ]),
            bookmarksDirty: ref(true),
            bookmarkItems: ref([
                {
                    title: 'Pending bookmark',
                    pageIndex: requirePageIndex(0),
                    namedDest: null,
                    bold: false,
                    italic: false,
                    color: null,
                    items: [],
                },
            ]),
            trySavePdfNativeMutations,
            repairWorkingCopy,
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleRepairSave()).resolves.toBe(true);
        expect(trySavePdfNativeMutations).toHaveBeenCalledOnce();
        expect(repairWorkingCopy).toHaveBeenCalledOnce();
        expect(deps.markBookmarksSaved).toHaveBeenCalledOnce();
        expect(deps.markPageLabelsSaved).toHaveBeenCalledOnce();
        expect(deps.saveWorkingCopy).not.toHaveBeenCalled();
        expect(deps.saveWorkingCopyAs).not.toHaveBeenCalled();
    });

    it('keeps dirty Repair edits after the repair writer refuses the staged working copy', async () => {
        const trySavePdfNativeMutations = vi.fn(async () => ({
            success: true,
            outPath: requireDocumentRef('/tmp/work.pdf'),
            saveMode: 'rewrite' as const,
            didSaveAs: false,
        }));
        const repairWorkingCopy = vi.fn(async () => ({
            success: false,
            outPath: null,
            saveMode: 'rewrite' as const,
            didSaveAs: false,
        }));
        const { deps } = createDeps({
            annotationDirty: ref(true),
            bookmarksDirty: ref(true),
            bookmarkItems: ref([
                {
                    title: 'Pending bookmark',
                    pageIndex: requirePageIndex(0),
                    namedDest: null,
                    bold: false,
                    italic: false,
                    color: null,
                    items: [],
                },
            ]),
            trySavePdfNativeMutations,
            repairWorkingCopy,
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleRepairSave()).resolves.toBe(false);

        expectWorkspaceSaveNotMarked(deps);
        expect(service.hasSaveFailure.value).toBe(true);
    });

    it('does not acknowledge metadata edited after the Repair frontier was captured', async () => {
        const annotationSaveState = ref('annotation-frontier-before');
        const bookmarkSaveState = ref('bookmark-frontier-before');
        const pageLabelSaveState = ref('page-label-frontier-before');
        const trySavePdfNativeMutations = vi.fn(async () => ({
            success: true,
            outPath: requireDocumentRef('/tmp/work.pdf'),
            saveMode: 'rewrite' as const,
            didSaveAs: false,
        }));
        const repairWorkingCopy = vi.fn(async () => {
            annotationSaveState.value = 'annotation-frontier-after';
            bookmarkSaveState.value = 'bookmark-frontier-after';
            pageLabelSaveState.value = 'page-label-frontier-after';
            return {
                success: true,
                outPath: requireDocumentRef('/tmp/source.pdf'),
                saveMode: 'rewrite' as const,
                didSaveAs: false,
            };
        });
        const { deps } = createDeps({
            annotationDirty: ref(true),
            bookmarksDirty: ref(true),
            pageLabelsDirty: ref(true),
            bookmarkItems: ref([
                {
                    title: 'Pending bookmark',
                    pageIndex: requirePageIndex(0),
                    namedDest: null,
                    bold: false,
                    italic: false,
                    color: null,
                    items: [],
                },
            ]),
            trySavePdfNativeMutations,
            repairWorkingCopy,
            getAnnotationSaveStateToken: () => annotationSaveState.value,
            getBookmarksSaveStateToken: () => bookmarkSaveState.value,
            getPageLabelsSaveStateToken: () => pageLabelSaveState.value,
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleRepairSave()).resolves.toBe(true);

        expect(deps.markAnnotationSaved).not.toHaveBeenCalled();
        // Metadata is acknowledged as the values the Repair wrote, captured at
        // its frontier; their owner keeps the later edits unsaved against them.
        expect(deps.markBookmarksSaved).toHaveBeenCalledWith([expect.objectContaining({ title: 'Pending bookmark' })]);
        expect(deps.markPageLabelsSaved).toHaveBeenCalledWith(deps.pageLabelRanges.value);
    });

    it.each([false, true])('the changed-original Save As action belongs to its document (replaced: %s)', async (replaced) => {
        let publishedPath = '';
        const { deps } = createDeps({
            ...unsavedShapeEdit(),
            trySavePdfNativeMutations: vi
                .fn<TPdfNativeMutationSave>()
                .mockResolvedValueOnce({
                    success: false,
                    outPath: null,
                    saveMode: 'rewrite' as const,
                    didSaveAs: false,
                    failure: {
                        channel: 'file:saveStructured',
                        operation: 'saveFileStructured',
                        phase: 'publish-original',
                        reason: 'original-changed' as const,
                    },
                })
                .mockResolvedValue({
                    success: true,
                    outPath: null,
                    saveMode: 'save_as_rewrite' as const,
                    didSaveAs: false,
                }),
            saveWorkingCopyAs: vi.fn(async () => {
                publishedPath = '/tmp/recovered.pdf';
                return {
                    success: true,
                    outPath: requireDocumentRef(publishedPath),
                    saveMode: 'save_as_rewrite' as const,
                    didSaveAs: true,
                };
            }),
        });
        const service = useWorkspaceSaveServiceForTest(deps);
        await expect(service.handleSave()).resolves.toBe(false);
        const action = toastAddMock.mock.calls[0]?.[0].actions[0];
        expect(action.label).toBe('toolbar.saveAs');
        if (replaced) {
            reopenSameDocument(deps);
        }
        action.onClick();
        if (replaced) {
            // Let any incorrectly queued save finish before checking its output.
            await service.handleSave();
            expect(publishedPath).toBe('');
        } else {
            await vi.waitFor(() => expect(publishedPath).toBe('/tmp/recovered.pdf'));
        }
    });

    it('still reports a validation rejection when the same revision is still open', async () => {
        // The pre-write revision match must not reject a save whose document
        // never moved, or every ordinary validation failure would go silent.
        const { deps } = createDeps({
            validatePdfPath: vi.fn(async () => ({
                isValid: false,
                tool: 'native' as const,
                errors: ['xref table is damaged'],
                warnings: [],
            })),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);

        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining('errors.save.validation'),
            }),
        );
        expect(service.hasSaveFailure.value).toBe(true);
        expect(deps.documentRevisionToken.value).toBe('rev-1');
    });

    it('still reports a refused persist whose own write moved the revision', async () => {
        // A write moves the revision by design. Matching it after the fact
        // would drop the refusal of the very save that caused the move.
        const { deps } = createDeps({ annotationDirty: ref(true) });
        deps.saveWorkingCopy = vi.fn(async () => {
            deps.documentRevisionToken.value = requireDocumentRevisionToken('rev-2');
            return {
                success: false,
                outPath: null,
                saveMode: 'rewrite' as const,
                didSaveAs: false,
            };
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);

        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining('errors.save.notCompleted'),
            }),
        );
        expect(service.hasSaveFailure.value).toBe(true);
    });

    it.each([
        ['io', 'EACCES: permission denied', 'errors.save.permissionDenied'],
        ['io', 'ENOSPC: no space left on device', 'errors.save.diskFull'],
        ['io', 'I/O error while writing the PDF', 'errors.save.writeFailed'],
        ['corrupt-xref', 'The PDF cross-reference table is damaged', 'errors.save.validation'],
        ['native-failure', 'Native appearance writer rejected the font', 'errors.save.nativeFailure'],
    ] as const)('retains the %s native cause and dirty edits (%s)', async (code, message, expectedDescription) => {
        const annotationDirty = ref(true);
        const previousNavigator = globalThis.navigator;
        const clipboard = vi.fn(async (_text: string) => undefined);
        vi.stubGlobal('navigator', { clipboard: { writeText: clipboard } });
        try {
            const { deps } = createDeps({
                totalPages: ref(2),
                annotationDirty,
                markAnnotationSaved: vi.fn(() => {
                    annotationDirty.value = false;
                }),
                hasShapeChanges: vi.fn(() => true),
                getAllShapes: vi.fn(() => [createShapeAnnotation()]),
                trySavePdfNativeMutations: vi.fn(async () => ({
                    success: false,
                    outPath: null,
                    saveMode: 'rewrite' as const,
                    didSaveAs: false,
                    failure: {
                        channel: 'native',
                        operation: 'persist',
                        phase: 'mutation',
                        reason: 'write-failed' as const,
                        message,
                        cause: {
                            code,
                            message,
                        },
                    },
                })),
            });
            const service = useWorkspaceSaveServiceForTest(deps);
            await expect(service.handleSave()).resolves.toBe(false);
            expect(annotationDirty.value).toBe(true);
            expect(service.hasSaveFailure.value).toBe(true);
            expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
                expect.objectContaining({ description: toastDescriptionContaining(expectedDescription) }),
            );
            const toast = toastAddMock.mock.calls[0]?.[0];
            await toast.actions.find((action: { label: string }) => action.label === 'errors.runtime.copy').onClick();
            expect(clipboard).toHaveBeenCalledWith(expect.stringContaining(message));
        } finally {
            vi.stubGlobal('navigator', previousNavigator);
        }
    });

    it.each(['handleSave', 'handleRepairSave'] as const)(
        'says a file too large for the native writer cannot take the edit (%s)',
        async (command) => {
            const trySavePdfNativeMutations = vi.fn(async () => ({
                success: false,
                outPath: null,
                saveMode: 'rewrite' as const,
                didSaveAs: false,
                nativeRefusalCode: 'too-large' as const,
            }));
            const repairWorkingCopy = vi.fn(async () => ({
                success: true,
                outPath: requireDocumentRef('/tmp/source.pdf'),
                saveMode: 'rewrite' as const,
                didSaveAs: false,
            }));
            const { deps } = createDeps({
                totalPages: ref(2),
                hasShapeChanges: vi.fn(() => true),
                getAllShapes: vi.fn(() => [createShapeAnnotation()]),
                trySavePdfNativeMutations,
                repairWorkingCopy,
            });
            const service = useWorkspaceSaveServiceForTest(deps);

            await expect(service[command]()).resolves.toBe(false);

            expect(trySavePdfNativeMutations).toHaveBeenCalledOnce();
            expect(repairWorkingCopy).not.toHaveBeenCalled();
            expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
                expect.objectContaining({
                    color: 'error',
                    title: 'errors.file.save',
                    description: toastDescriptionContaining('errors.save.tooLargeForEdit'),
                }),
            );
            expect(service.hasSaveFailure.value).toBe(true);
            expect(deps.documentRevisionToken.value).toBe('rev-1');
            expectWorkspaceSaveNotMarked(deps);
        },
    );

    it('tells a revision conflict once, without retrying, and keeps the edit unsaved', async () => {
        const trySavePdfNativeMutations = vi.fn(async () => {
            throw createStaleRevisionError({ message: 'The working copy changed' });
        });
        const { deps } = createDeps({
            ...unsavedShapeEdit(),
            trySavePdfNativeMutations,
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);

        expect(trySavePdfNativeMutations).toHaveBeenCalledOnce();
        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                description: toastDescriptionContaining('errors.save.documentChanged'),
            }),
        );
        expectWorkspaceSaveNotMarked(deps);
    });

    it('decodes serialized desktop Save As publication outcome across IPC without exposing the envelope prefix', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const errorSpy = vi.spyOn(BrowserLogger, 'error');
        const cleanMessage = 'Saved copy "copy.pdf" was written, but document adoption failed: ENOSPC';
        const ipcError = new Error(
            `Error invoking remote method 'file:savePdfAs': Error: ${encodeSerializableErrorEnvelope({
                code: 'save-publication-outcome',
                message: cleanMessage,
                details: { externalWriteCommitted: true },
            })}`,
        );
        const { deps } = createDeps({
            saveWorkingCopyAs: vi.fn(async () => ({
                success: false,
                outPath: null,
                saveMode: 'save_as_rewrite' as const,
                didSaveAs: true,
                failure: {
                    channel: 'persist',
                    operation: 'persist',
                    phase: 'write',
                    reason: 'write-failed' as const,
                    message: ipcError.message,
                    cause: ipcError,
                },
            })),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSaveAs()).resolves.toBe(false);

        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining(cleanMessage),
            }),
        );
        expect(toastAddMock.mock.calls[0]?.[0].description).not.toContain('EVB_SERIALIZABLE_ERROR:');
        expect(errorSpy).toHaveBeenCalledWith(
            'workspace',
            'Workspace save failed',
            expect.objectContaining({
                diagnostics: expect.objectContaining({
                    externalWriteCommitted: true,
                    reason: 'refresh-failed',
                    message: cleanMessage,
                }),
            }),
            expect.anything(),
        );
    });

    it('explains that the copy may already exist when desktop Save As fails with externalWriteCommitted=null', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const errorSpy = vi.spyOn(BrowserLogger, 'error');
        const unconfirmedMessage = 'Saved copy "copy.pdf" may have been written before an error interrupted confirmation: EIO';
        const ipcError = new Error(
            `Error invoking remote method 'file:savePdfAs': Error: ${encodeSerializableErrorEnvelope({
                code: 'save-publication-outcome',
                message: unconfirmedMessage,
                details: { externalWriteCommitted: null },
            })}`,
        );
        const { deps } = createDeps({
            saveWorkingCopyAs: vi.fn(async () => ({
                success: false,
                outPath: null,
                saveMode: 'save_as_rewrite' as const,
                didSaveAs: true,
                failure: {
                    channel: 'persist',
                    operation: 'persist',
                    phase: 'write',
                    reason: 'write-failed' as const,
                    message: ipcError.message,
                    cause: ipcError,
                },
            })),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSaveAs()).resolves.toBe(false);

        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining(unconfirmedMessage),
            }),
        );
        expect(toastAddMock.mock.calls[0]?.[0].description).not.toContain('errors.save.notCompleted');
        expect(errorSpy).toHaveBeenCalledWith(
            'workspace',
            'Workspace save failed',
            expect.objectContaining({
                diagnostics: expect.objectContaining({
                    externalWriteCommitted: null,
                    message: unconfirmedMessage,
                }),
            }),
            expect.anything(),
        );
    });
});
