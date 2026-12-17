import { randomUUID } from 'node:crypto';
import { rm, stat } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { performance } from 'node:perf_hooks';
import {
    parseNativePdfSaveReport,
    mergeNativeAnnotationDeleteEffects,
    type TNativeAnnotationDeleteEffects,
} from '@contracts/nativePdfSaveReport';
import { copyNewWorkingFile } from '@document-store/nodeStorePort';
import { withContentReadLease } from '@electron/features/documents/main/documentFileReadHandlers';
import type {
    IDocumentMutationRevisionOptions,
    IPdfNativeMutationSet,
    IPdfNativeStagedCommitOptions,
    IPdfNativeNoteTextSaveResult,
} from '@contracts/electronApiDocuments';
import { collectExpectedNativeIdentityIds, splitPdfNativeMutationSetIntoBoundedChunks } from '@pdf-core/nativePdfMutationPolicy';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import type { ITypedStagedArtifact } from '@contracts/stagedArtifacts';
import { normalizePdfNativeModifiedAt, normalizePdfNativeAnnotationIdentityBindings } from '@pdf-core';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { SavePublicationError } from '@document-store/documentDirectory';
import { runDesktopEngine } from '@electron/engine';
import { enqueueWorkingCopyMutation, type IWorkingCopyMutationOperation } from '@electron/file-access/workingCopyMutationQueue';
import {
    assertQueuedWorkingCopyMutationPreconditions,
    normalizeExpectedDocumentRevisionToken,
    prepareDocumentAppend,
    requireOpenDocument,
    runWithWorkingCopyReadBacking,
    saveOpenDocument,
    WorkingCopyMaterializationError,
} from '@electron/file-access/documentStore';
import { explainWriteRefusal } from '@electron/file-access/explainWriteRefusal';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { toDocumentSaveResult } from '@electron/features/documents/main/workingCopySave';
import { nativePdfSemanticScope } from '@contracts/nativePdfSemanticScope';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';
import {
    createOpaqueNativePdfStagedArtifact,
    releaseManagedTempFileHandle,
    resolveManagedTempFileHandle,
    resolveTypedStagedArtifact,
} from '@electron/features/documents/main/managedTempFileHandles';
import { withLargePdfMutationAdmission } from '@electron/features/documents/main/withLargePdfMutationAdmission';

const log = createLogger('native-note-text-save');

interface INativeNotePhaseTiming {
    phase: string;
    durationMs: number;
    startedAtEpochMs?: number;
    endedAtEpochMs?: number;
}

function resolveNativeNoteCommandExecution(
    context: IDocumentsSenderIdContext,
    workingPath: unknown,
    rawModifiedAt: unknown,
    revisionOptions: IDocumentMutationRevisionOptions | undefined,
) {
    const senderId = requireSenderId(context);
    const normalizedWorkingPath = normalizeWorkingPath(workingPath);
    const modifiedAt = normalizeModifiedAt(rawModifiedAt);
    const expectedDocumentRevisionToken = normalizeExpectedDocumentRevisionToken(revisionOptions);
    return {
        senderId,
        normalizedWorkingPath,
        modifiedAt,
        expectedDocumentRevisionToken,
    };
}

async function enterQueuedNativeNoteCommand(
    workingPath: string,
    senderId: number,
    expectedDocumentRevisionToken: ReturnType<typeof normalizeExpectedDocumentRevisionToken>,
) {
    const phaseTimings: INativeNotePhaseTiming[] = [];
    const operationStart = performance.now();
    await assertQueuedWorkingCopyMutationPreconditions(workingPath, expectedDocumentRevisionToken);
    const entry = requireOpenDocument(workingPath, senderId);
    return {
        phaseTimings,
        operationStart,
        entry,
    };
}

async function buildNativeMutationPayloadAndInputs(
    context: IDocumentsSenderIdContext,
    { originalAppearanceSource: _originalSource, placedImages, ...mutations }: IPdfNativeMutationSet,
    modifiedAt: string,
    firstImageSourceIndex: number,
) {
    if (placedImages === undefined) {
        return {
            payload: { ...mutations, modifiedAt },
            placedImageSources: [] as string[],
        };
    }
    const placedImageSources: string[] = [];
    const resolvedImages = await Promise.all(
        placedImages.map(async (image) => {
            if (image.bytesBase64 !== undefined) {
                return image;
            }
            if (!image.source) {
                throw new Error('Placed image source is missing');
            }
            const source = await resolveManagedTempFileHandle(context, image.source);
            const { source: _source, ...metadata } = image;
            return {
                ...metadata,
                resolvedPath: source.path,
                byteLength: source.size,
                sha256: source.sha256,
            };
        }),
    );
    const projectedImages = resolvedImages.map((image) => {
        if ('resolvedPath' in image) {
            const { resolvedPath, ...rest } = image;
            const bytesSourceIndex = firstImageSourceIndex + placedImageSources.length;
            placedImageSources.push(resolvedPath);
            return { ...rest, bytesSourceIndex };
        }
        return image;
    });
    return {
        payload: {
            ...mutations,
            placedImages: projectedImages,
            modifiedAt,
        },
        placedImageSources,
    };
}

function createNotAppliedResult(error?: unknown): IPdfNativeNoteTextSaveResult {
    const errorEnvelope =
        error === undefined
            ? undefined
            : {
                  code: hasNativeErrorCode(error) ? error.code : ('native-failure' as const),
                  message: getErrorMessage(error) || 'Native PDF mutation failed',
              };
    // A source the write reads, such as the document as opened for original text-box appearances, that is gone.
    const sourceUnavailable = error instanceof WorkingCopyMaterializationError && error.code === 'SOURCE_BACKING_UNAVAILABLE';
    return {
        applied: false,
        validation: null,
        ...(sourceUnavailable ? { reason: 'source-unavailable' as const } : {}),
        ...(errorEnvelope === undefined ? {} : { error: errorEnvelope }),
    };
}

function createNativeValidationResult(): IPdfValidationResult {
    return {
        isValid: true,
        tool: 'native',
        errors: [],
        warnings: [],
    };
}

function requireSenderId(context: IDocumentsSenderIdContext): number {
    if (typeof context.senderId !== 'number') {
        throw new Error('Missing sender identity');
    }
    return context.senderId;
}

function normalizeWorkingPath(workingPath: unknown): string {
    const normalizedWorkingPath = typeof workingPath === 'string' ? workingPath.trim() : '';
    if (!normalizedWorkingPath) {
        throw new Error('Invalid file path');
    }

    return normalizedWorkingPath;
}

function normalizeModifiedAt(modifiedAt: unknown): ReturnType<typeof normalizePdfNativeModifiedAt> {
    try {
        return normalizePdfNativeModifiedAt(modifiedAt, 'modifiedAt', { errorKind: 'error' });
    } catch {
        throw new Error('Invalid PDF modification timestamp');
    }
}

function needsNativeSaveReport(mutations: IPdfNativeMutationSet) {
    return (
        collectExpectedNativeIdentityIds(mutations).length > 0 ||
        [mutations.deletes?.length, mutations.shapes, mutations.markup, mutations.textBoxes?.length].some(Boolean)
    );
}

async function assertNativeOutputReady(outputPath: string): Promise<void> {
    const outputStat = await stat(outputPath);
    if (outputStat.size === 0) {
        throw new Error('Native note text update produced an empty PDF');
    }
}

async function measureNativeNotePhase<T>(phaseTimings: INativeNotePhaseTiming[], phase: string, operation: () => Promise<T>) {
    const start = performance.now();
    const startedAtEpochMs = Date.now();
    try {
        return await operation();
    } finally {
        const endedAtEpochMs = Date.now();
        phaseTimings.push({
            phase,
            durationMs: Math.round((performance.now() - start) * 10) / 10,
            startedAtEpochMs,
            endedAtEpochMs,
        });
    }
}

async function prepareNativeNoteMutation(options: {
    mutations: IPdfNativeMutationSet;
    context: IDocumentsSenderIdContext;
    modifiedAt: ReturnType<typeof normalizePdfNativeModifiedAt>;
    mutationOperation: IWorkingCopyMutationOperation;
    phaseTimings: INativeNotePhaseTiming[];
    sourcePath: string;
    stagedPath: string;
}) {
    const mutationChunks = splitPdfNativeMutationSetIntoBoundedChunks(options.mutations);
    const needsBindings = needsNativeSaveReport(options.mutations);
    const sourceBytes = (await stat(options.sourcePath)).size;
    const deleteEffects: TNativeAnnotationDeleteEffects[] = [];
    let completeDeleteEffects = true;
    const identityBindings: Array<NonNullable<IPdfNativeNoteTextSaveResult['identityBindings']>[number]> = [];
    let currentInputPath = options.sourcePath;
    let wroteAny = false;
    await measureNativeNotePhase(options.phaseTimings, 'native-command', () =>
        withLargePdfMutationAdmission(sourceBytes, options.mutationOperation.signal, async (signal) => {
            for (const chunk of mutationChunks) {
                const sourceRef = chunk.originalAppearanceSource;
                const hasAppearanceSource = sourceRef !== undefined;
                const { payload, placedImageSources } = await measureNativeNotePhase(options.phaseTimings, 'prepare-payload', () =>
                    buildNativeMutationPayloadAndInputs(options.context, chunk, options.modifiedAt, hasAppearanceSource ? 2 : 1),
                );
                const run = (appearanceSourcePath?: string) =>
                    runDesktopEngine(
                        {
                            kind: 'pdf-operation',
                            options: {
                                operation: 'saveMutationsReported',
                                afterPage: appearanceSourcePath === undefined ? 0 : 1,
                                payload,
                            },
                        },
                        [currentInputPath, ...(appearanceSourcePath === undefined ? [] : [appearanceSourcePath]), ...placedImageSources],
                        { outputPath: options.stagedPath, signal },
                    );
                const { output, report: engineReport } = await (sourceRef === undefined
                    ? run()
                    : withContentReadLease(sourceRef, () =>
                          runWithWorkingCopyReadBacking(sourceRef, (physicalPath) => run(physicalPath), {
                              ownerWebContentsId: requireSenderId(options.context),
                          }),
                      ));
                if (output !== null) {
                    currentInputPath = options.stagedPath;
                    wroteAny = true;
                }
                if (needsBindings) {
                    const report = parseNativePdfSaveReport(engineReport.data);
                    identityBindings.push(...report.identityBindings);
                    if (report.annotationDeleteEffects) {
                        deleteEffects.push(report.annotationDeleteEffects);
                    } else {
                        completeDeleteEffects = false;
                    }
                }
            }
            if (!wroteAny) {
                await copyNewWorkingFile(options.sourcePath, options.stagedPath);
            }
            await measureNativeNotePhase(options.phaseTimings, 'assert-output', () => assertNativeOutputReady(options.stagedPath));
        }),
    );
    const normalizedIdentityBindings = needsBindings
        ? normalizePdfNativeAnnotationIdentityBindings(identityBindings, 'native identity bindings', { errorKind: 'error' })
        : undefined;
    return {
        validation: createNativeValidationResult(),
        annotationDeleteEffects: completeDeleteEffects ? mergeNativeAnnotationDeleteEffects(deleteEffects) : undefined,
        ...(normalizedIdentityBindings === undefined ? {} : { identityBindings: normalizedIdentityBindings }),
    };
}

async function runNativeWorkingCopyCommand(
    context: IDocumentsSenderIdContext,
    workingPath: unknown,
    rawModifiedAt: unknown,
    revisionOptions: IDocumentMutationRevisionOptions,
    mutations: IPdfNativeMutationSet,
): Promise<IPdfNativeNoteTextSaveResult> {
    const { senderId, normalizedWorkingPath, modifiedAt, expectedDocumentRevisionToken } = resolveNativeNoteCommandExecution(
        context,
        workingPath,
        rawModifiedAt,
        revisionOptions,
    );

    return enqueueWorkingCopyMutation(
        normalizedWorkingPath,
        async (mutationOperation) => {
            const { phaseTimings, operationStart, entry } = await enterQueuedNativeNoteCommand(
                normalizedWorkingPath,
                senderId,
                expectedDocumentRevisionToken,
            );
            const operationStartedAtEpochMs: number = Date.now();
            const stagedPath = join(dirname(entry.ref), `.native-mutation-${randomUUID()}.pdf`);
            try {
                // Edits a Save carries build on the PDF as it is now: a changed one makes Save refuse and Save As rescue them.
                const sourcePath = await prepareDocumentAppend(entry, true);
                const prepared = await prepareNativeNoteMutation({
                    mutations,
                    context,
                    modifiedAt,
                    mutationOperation,
                    phaseTimings,
                    sourcePath,
                    stagedPath,
                });
                const { validation, identityBindings, annotationDeleteEffects } = prepared;

                const stagedOutput = await createOpaqueNativePdfStagedArtifact(
                    context,
                    stagedPath,
                    {
                        structureCheck: false,
                        tailCheck: true,
                        semanticCheck: true,
                        semanticScopeSha256: nativePdfSemanticScope,
                        fsynced: true,
                    },
                    { release: () => rm(stagedPath, { force: true }).catch(() => undefined) },
                );
                const totalMs = Math.round((performance.now() - operationStart) * 10) / 10;
                const logTimings = totalMs >= 1_000 ? log.info.bind(log) : log.debug.bind(log);
                logTimings('Native working-copy mutation phase timings', {
                    command: 'save-mutations',
                    endedAtEpochMs: Date.now(),
                    startedAtEpochMs: operationStartedAtEpochMs,
                    totalMs,
                    phases: phaseTimings,
                });
                return {
                    applied: true,
                    validation,
                    nativeMutationPostconditionsVerified: true,
                    stagedOutput,
                    ...(identityBindings === undefined ? {} : { identityBindings }),
                    ...(annotationDeleteEffects === undefined ? {} : { annotationDeleteEffects }),
                };
            } catch (error) {
                await rm(stagedPath, { force: true }).catch(() => undefined);
                log.warn('Native working-copy mutation failed', {
                    command: 'save-mutations',
                    endedAtEpochMs: Date.now(),
                    startedAtEpochMs: operationStartedAtEpochMs,
                    totalMs: Math.round((performance.now() - operationStart) * 10) / 10,
                    phases: phaseTimings,
                    error: getErrorMessage(error),
                });
                return createNotAppliedResult(error);
            }
        },
        {
            kind: 'native-pdf-mutation-working-copy:save-mutations',
            ownerWebContentsId: senderId,
        },
    );
}

/**
 * Save with pending annotations: the verified staged native artifact becomes
 * the document's next revision, then the document is checked against the PDF
 * on disk and published to it.
 */
export async function handleCommitStagedPdfNativeMutations(
    context: IDocumentsSenderIdContext,
    workingPath: unknown,
    stagedArtifact: ITypedStagedArtifact,
    revisionOptions?: IPdfNativeStagedCommitOptions,
): Promise<IPdfNativeNoteTextSaveResult> {
    const senderId = requireSenderId(context);
    const entry = requireOpenDocument(normalizeWorkingPath(workingPath), senderId);
    const expectedDocumentRevisionToken = normalizeExpectedDocumentRevisionToken(revisionOptions);
    const stagedOutput = await resolveTypedStagedArtifact(context, stagedArtifact);
    const operationStart = performance.now();
    try {
        return await enqueueWorkingCopyMutation(
            entry.ref,
            async () => {
                await assertQueuedWorkingCopyMutationPreconditions(entry.ref, expectedDocumentRevisionToken);
                await resolveTypedStagedArtifact(context, stagedOutput);
                const saved = toDocumentSaveResult(
                    entry,
                    await saveOpenDocument(entry, expectedDocumentRevisionToken, {
                        commit: { kind: 'move', file: stagedOutput.path },
                    }),
                    createNativeValidationResult(),
                );
                if (saved.ok) {
                    return {
                        applied: true,
                        validation: createNativeValidationResult(),
                        ...(saved.documentRevision ? { documentRevision: saved.documentRevision } : {}),
                        ...(revisionOptions?.identityBindings === undefined ? {} : { identityBindings: revisionOptions.identityBindings }),
                    };
                }
                return {
                    ...createNotAppliedResult(),
                    reason: 'original-changed',
                    ...(saved.keptFilePath === undefined ? {} : { keptFilePath: saved.keptFilePath }),
                    ...(saved.externalWriteCommitted === undefined ? {} : { externalWriteCommitted: saved.externalWriteCommitted }),
                };
            },
            {
                kind: 'native-pdf-mutation-staged-commit',
                ownerWebContentsId: senderId,
            },
        );
    } catch (error) {
        if (error instanceof SavePublicationError) {
            const explained = await explainWriteRefusal(error.cause, entry.originalPath ?? '');
            return {
                applied: false,
                validation: null,
                externalWriteCommitted: error.externalWriteCommitted,
                error: {
                    code: 'io',
                    message: getErrorMessage(explained) || 'Native PDF mutation failed',
                },
            };
        }
        throw await explainWriteRefusal(error, entry.originalPath ?? '');
    } finally {
        releaseManagedTempFileHandle(context, stagedOutput.leaseId);
        log.debug('Native staged mutation commit timings', { totalMs: Math.round((performance.now() - operationStart) * 10) / 10 });
    }
}

export async function handleNativePdfMutationsApplyToWorkingCopy(
    context: IDocumentsSenderIdContext,
    workingPath: unknown,
    mutations: IPdfNativeMutationSet,
    rawModifiedAt: unknown,
    revisionOptions: IDocumentMutationRevisionOptions,
): Promise<IPdfNativeNoteTextSaveResult> {
    return runNativeWorkingCopyCommand(context, workingPath, rawModifiedAt, revisionOptions, mutations);
}
