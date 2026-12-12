import {closeBrowserWorkingCopyWork} from '@app/platform/browser-api/browserWorkingCopyClose';
import type {IDocumentMutationRevisionOptions, IDocumentsFileCapability, IPdfNativeSaveResult} from '@contracts/electronApiDocuments';
import {readBrowserPdfCatalogPart} from '@contracts/browserPdfCatalog';
import {PDF_PAGE_LABEL_STYLE_VALUES, type IPdfPageLabelRange} from '@contracts/pdfPageLabels';
import type {IPdfValidationResult} from '@contracts/pdfConformance';
import {createSessionId, type IRecentFile, type TSessionId} from '@contracts/shared';
import type {IDocxExportFileCapability} from '@contracts/docxExport';
import {browserDocumentStore, getBrowserDocumentFileName, isBrowserDocumentRef} from '@app/platform/browserDocumentStore';
import {syncBrowserWindowTitle} from '@app/platform/browserWindowTabs';
import {BrowserDocumentSourceChangedError} from '@app/platform/browser/browserDocumentRepository';
import {
    OPEN_IMAGE_ACCEPT,
    OPEN_INPUT_ACCEPT,
    buildDocxSaveTypes,
    buildImagePickerTypes,
    buildOpenPdfPickerTypes,
    buildPdfSaveTypes,
} from '@app/platform/browser-api/browserFileAccepts';
import {DocumentOpenRefusalError} from '@contracts/documentOpenErrors';
import {
    ensureDocxExtension,
    ensurePdfExtension,
    isDjvuFileName,
    isSupportedBrowserOpenFileName,
} from '@app/platform/browser-api/browserFileName';
import {browserOptimizeMethods} from '@app/platform/browser-api/browserOptimizeMethods';
import {notifyDocumentPickerSelection} from '@app/utils/documentPickerSelection';
import {analyzeBrowserPdfConformance, validateBrowserPdfData, validateBrowserPdfPath} from '@app/platform/browser-api/browserPdfValidation';
import {
    openBrowserOutputSink,
    type IPickedBrowserFile,
    pickFiles,
    pickSaveTarget,
    pickSingleFile,
    type IBrowserOutputSink,
} from '@app/platform/browser-api/browserFilePickerAdapter';
import {showBrowserDocumentInDownloads} from '@app/platform/browser-api/showBrowserDocumentInDownloads';
import {
    assertBrowserWorkingCopyDecrypted,
    createBrowserWorkingCopyFromBytes,
    decryptBrowserWorkingCopy,
    openDocumentPaths,
} from '@app/platform/browser-api/browserWorkingCopyService';
import {
    savePdfAsFromWorkingCopy,
    saveWorkingBytesToSource,
    saveWorkingBytesToSourceStructured,
} from '@app/platform/browser-api/browserSaveTargets';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {
    acquireBrowserDjvuDirectOpenLease,
    findIndirectDjvuSelection,
    openPickedIndirectDjvu,
} from '@app/platform/browser-api/browserDjvuComponents';
import {isBrowserPageOpsWasmFailure, type IBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {appendPdfMutationsToStoreFile} from '@app/platform/browser/browserStorePort';
import {decodeBrowserPdfAnnotationsOutput} from '@app/platform/browser-api/decodeBrowserPdfAnnotationsOutput';
import {browserSettingsCapability} from '@app/platform/browser-api/browserSettingsCapability';
import {createBrowserStoreStagedArtifact} from '@app/platform/browser/browserStagedArtifact';
import {nativePdfSemanticScope} from '@contracts/nativePdfSemanticScope';
import {parseDocumentRef, requireDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import {createAbortError} from '@contracts/isAbortError';
import {
    PDF_NATIVE_PAGE_SIZES_EXACT_OPTIONS_SCHEMA,
    PDF_PAGE_DISPLAY_LIST_OPTIONS_SCHEMA,
    PDF_PAGE_IMAGE_OPTIONS_SCHEMA,
    PDF_VIEWER_DATA_OPTIONS_SCHEMA,
} from '@contracts/documentsPlatformFeatureNativePageSchemas';
import {createEpochMs} from '@contracts/timestamps';
import {isOneOf} from '@contracts/runtimeGuards';
import * as v from 'valibot';

const BROWSER_NATIVE_PRINT_UNSUPPORTED = 'Printing via the native desktop dialog is unavailable in the browser capability';

export async function createBrowserCombinedPdfFromPaths(
    ...args: Parameters<typeof import('@app/platform/browser-api/createCombinedPdfFromPaths').createCombinedPdfFromPaths>
) {
    const module = await import('@app/platform/browser-api/createCombinedPdfFromPaths');
    return module.createCombinedPdfFromPaths(...args);
}

interface IBrowserNativeMutationLease {
    path: TDocumentRef;
    identityBindings: IPdfNativeSaveResult['identityBindings'];
}

interface ICreateBrowserDocumentsFileCapabilityOptions {
    clearSearchCaches: (pdfPath?: string) => void | Promise<void>;
}
type TCanonicalDocumentsFileCapability = IDocumentsFileCapability & IDocxExportFileCapability;
const DOCX_MIME_TYPE = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document';

function abortErrorFromSignal(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : createAbortError();
}

function createValidBrowserOutputResult(): IPdfValidationResult {
    return {
        isValid: true,
        tool: 'browser',
        errors: [],
        warnings: [],
    };
}

export function createBrowserDocumentsFileCapability(
    options: ICreateBrowserDocumentsFileCapabilityOptions,
): TCanonicalDocumentsFileCapability {
    const {clearSearchCaches} = options;
    const browserNativeMutationLeases = new Map<string, IBrowserNativeMutationLease>();
    const docxStreams = new Map<TSessionId, IBrowserOutputSink>();

    function requireDocxStream(sessionId: TSessionId) {
        const sink = docxStreams.get(sessionId);
        if (!sink) {
            throw new Error('Unknown DOCX stream session');
        }
        return sink;
    }

    async function discardWorkingCopy(path: TDocumentRef) {
        await browserDocumentStore.remove(path).catch(() => undefined);
    }

    /** Ends a native edit's receipt: its append is cut unless a commit took it. */
    async function releaseNativeMutationLease(leaseId: string) {
        const lease = browserNativeMutationLeases.get(leaseId);
        if (!lease) {
            return false;
        }
        browserNativeMutationLeases.delete(leaseId);
        await browserDocumentStore.discardAppend(lease.path, leaseId);
        return true;
    }

    /** The lease of a receipt this capability staged for `path`. */
    function requireNativeMutationLease(path: TDocumentRef, stagedOutput: {path: string; leaseId: string}) {
        if (stagedOutput.path !== path || !browserNativeMutationLeases.has(stagedOutput.leaseId)) {
            throw new Error('The staged edit does not belong to this document');
        }
        return stagedOutput.leaseId;
    }

    // Cleanup is best effort for failed transient opens.
    async function cleanupTransientOpenRefs(paths: string[]) {
        await Promise.all(paths.map((path) => browserDocumentStore.remove(path).catch(() => undefined)));
    }

    async function pickOutputTarget(suggestedName: string, saveKind: 'pdf' | 'docx') {
        const normalizeName = saveKind === 'pdf' ? ensurePdfExtension : ensureDocxExtension;
        const saveResult = await pickSaveTarget({
            suggestedName: normalizeName(suggestedName),
            pickerTypes: saveKind === 'pdf' ? buildPdfSaveTypes() : buildDocxSaveTypes(),
        });
        if (saveResult.canceled) {
            return null;
        }
        const name = saveResult.handle?.name ?? normalizeName(saveResult.fileName);
        return browserDocumentStore.createStoredDocument(name, new Uint8Array(), {
            mimeType: saveKind === 'pdf' ? 'application/pdf' : DOCX_MIME_TYPE,
            saveKind,
            kind: 'output',
            retention: 'transient',
            saveHandle: saveResult.handle,
        });
    }

    function assertSupportedPickedFiles(pickedFiles: IPickedBrowserFile[]) {
        const unsupported = pickedFiles.find((picked) => !isSupportedBrowserOpenFileName(picked.file.name));
        if (unsupported) {
            throw new DocumentOpenRefusalError('unsupported-file-type', `Unsupported file type: ${unsupported.file.name}`, {
                fileName: unsupported.file.name,
            });
        }
    }

    // One picked file opens as itself, saved back to its handle and kept in Recent.
    async function openPickedDocument(picked: IPickedBrowserFile) {
        assertSupportedPickedFiles([picked]);
        notifyDocumentPickerSelection({fileName: picked.file.name, fileCount: 1});
        const registered = await browserDocumentStore.registerFileWithOwnership(picked.file, {
            kind: 'source',
            saveKind: 'pdf',
            saveHandle: picked.handle ?? null,
        });

        const keepOpenSource = (result: {kind?: string} | null | undefined) =>
            result?.kind === 'pdf-needs-password' || result?.kind === 'djvu';

        try {
            return await browserDocumentStore.withPendingOpen([registered.ref], () => openDocumentPaths([registered.ref]), keepOpenSource);
        } catch (error) {
            if (registered.created) {
                await cleanupTransientOpenRefs([registered.ref]);
            }
            throw error;
        }
    }

    // Several picked files open as one generated PDF, in the order given.
    async function openPickedBatch(pickedFiles: IPickedBrowserFile[]) {
        assertSupportedPickedFiles(pickedFiles);
        notifyDocumentPickerSelection({
            fileName: pickedFiles.length === 1 ? (pickedFiles[0]?.file.name ?? null) : null,
            fileCount: pickedFiles.length,
        });
        const refs: string[] = [];
        for (const picked of pickedFiles) {
            const ref = await browserDocumentStore.registerFile(picked.file, {
                kind: 'source',
                retention: 'transient',
                saveKind: 'generic',
                saveHandle: null,
            });
            refs.push(ref);
        }

        try {
            return await browserDocumentStore.withPendingOpen(
                refs,
                () => openDocumentPaths(refs),
                (result) => result?.kind === 'pdf-needs-password' || result?.kind === 'djvu',
            );
        } catch (error) {
            await cleanupTransientOpenRefs(refs);
            throw error;
        }
    }

    async function runRevisionFencedPageRead<
        TSchema extends v.GenericSchema<unknown, {expectedDocumentRevisionToken: TDocumentRevisionToken}>,
        TWorkerResult,
    >(
        path: TDocumentRef,
        options: (v.InferOutput<TSchema> & {signal?: AbortSignal}) | undefined,
        schema: TSchema,
        run: (
            source: Blob,
            parsedOptions: v.InferOutput<TSchema>,
            signal: AbortSignal | undefined,
            sourceKey: string,
        ) => Promise<TWorkerResult | IBrowserPageOpsWasmFailure>,
    ): Promise<TWorkerResult> {
        const signal = options?.signal;
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const parsedOptions = v.parse(schema, options, {abortEarly: true});
        const {
            blob: source,
            token,
            byteRevision,
            instance,
        } = await browserDocumentStore.readableRevision(path, {
            token: parsedOptions.expectedDocumentRevisionToken,
        });
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const sourceKey = `${path}:${token}:${byteRevision === undefined ? '' : String(byteRevision)}`;
        const result = await run(source, parsedOptions, signal, sourceKey);
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        await browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
            strict: true,
            expectedInstance: instance,
            ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
        });
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        return result;
    }

    return {
        async openDocumentDialog() {
            // Several files open as one combined document, as on desktop. An
            // indirect DjVu index picked with the files beside it opens as
            // that DjVu, reading its pages from those files.
            const pickedFiles = await pickFiles({
                accept: OPEN_INPUT_ACCEPT,
                multiple: true,
                pickerTypes: buildOpenPdfPickerTypes(),
            });
            const indirectDjvu = await findIndirectDjvuSelection<IPickedBrowserFile>(pickedFiles);
            if (indirectDjvu) {
                notifyDocumentPickerSelection({fileName: indirectDjvu.index.file.name, fileCount: pickedFiles.length});
                return openPickedIndirectDjvu(indirectDjvu.index, indirectDjvu.components, openDocumentPaths);
            }
            if (pickedFiles.length > 1) {
                return openPickedBatch(pickedFiles);
            }
            const picked = pickedFiles[0];
            return picked ? openPickedDocument(picked) : null;
        },
        async openCombineDialog() {
            const pickedFiles = await pickFiles({
                accept: OPEN_INPUT_ACCEPT,
                multiple: true,
                pickerTypes: buildOpenPdfPickerTypes(),
            });
            return pickedFiles.length > 0 ? openPickedBatch(pickedFiles) : null;
        },
        async openImageDialog() {
            const picked = await pickSingleFile({
                accept: OPEN_IMAGE_ACCEPT,
                pickerTypes: buildImagePickerTypes(),
            });
            if (!picked) {
                return null;
            }

            return browserDocumentStore.registerFile(picked.file, {
                kind: 'source',
                retention: 'transient',
                saveKind: 'generic',
                saveHandle: picked.handle ?? null,
            });
        },
        async openDocumentDirect(path, request) {
            if (!isBrowserDocumentRef(path)) {
                return null;
            }
            const parsedRef = parseDocumentRef(path);
            const releaseDirectLease =
                parsedRef && isDjvuFileName(getBrowserDocumentFileName(parsedRef))
                    ? await acquireBrowserDjvuDirectOpenLease(parsedRef)
                    : null;
            try {
                const result = await browserDocumentStore.withPendingOpen(
                    [path],
                    () => openDocumentPaths([path], undefined, request),
                    (opened) => opened?.kind === 'pdf-needs-password' || opened?.kind === 'djvu',
                );
                if (result === null) {
                    releaseDirectLease?.();
                }
                return result;
            } catch (error) {
                releaseDirectLease?.();
                throw error;
            }
        },
        async openDocumentDirectBatch(paths, requestId) {
            return paths.every((path) => isBrowserDocumentRef(path))
                ? browserDocumentStore.withPendingOpen(
                      paths,
                      () => openDocumentPaths(paths, requestId ? {requestId} : undefined),
                      (result) => result?.kind === 'pdf-needs-password' || result?.kind === 'djvu',
                  )
                : null;
        },
        async savePdfAs(workingCopyPath, saveOptions, revisionOptions?) {
            return savePdfAsFromWorkingCopy(workingCopyPath, saveOptions, revisionOptions);
        },
        // A direct caller picks before any of its own work, as desktop does.
        ...browserOptimizeMethods,
        savePdfDialog: (suggestedName) => pickOutputTarget(suggestedName, 'pdf'),
        saveDocxAs: (workingCopyPath) => pickOutputTarget(getBrowserDocumentFileName(workingCopyPath).replace(/\.pdf$/iu, ''), 'docx'),
        readFile: (path) => browserDocumentStore.read(path),
        async readPdfPageLabelRanges(path) {
            const source = await browserDocumentStore.readableBlob(path);
            const catalog = await runBrowserPageOpsWorkerRequest('readCatalog', {source}, {dedicated: true});
            return readBrowserPdfCatalogPart(catalog, 'pageLabels').map((range): IPdfPageLabelRange => ({
                startPage: range.pageIndex + 1,
                style: range.style !== undefined && isOneOf(PDF_PAGE_LABEL_STYLE_VALUES, range.style) ? range.style : null,
                prefix: range.prefix ?? '',
                startNumber: range.start && range.start > 0 ? range.start : 1,
            }));
        },
        async applyPdfNativeMutationsToWorkingCopy(path, mutations, modifiedAt, options: IDocumentMutationRevisionOptions) {
            // The engine appends to the working copy's own file in the store worker, reading the document by range;
            // the receipt names that uncommitted append until a commit, replace, clone or release ends it.
            const appearanceSource = mutations.originalAppearanceSource
                ? await browserDocumentStore.readableBlob(mutations.originalAppearanceSource)
                : undefined;
            let appended: Exclude<Awaited<ReturnType<typeof appendPdfMutationsToStoreFile>>, IBrowserPageOpsWasmFailure> | undefined;
            let failure: IBrowserPageOpsWasmFailure | undefined;
            const lease = await browserDocumentStore.stageAppend(
                path,
                options.expectedDocumentRevisionToken,
                async (file, base) => {
                    const result = await appendPdfMutationsToStoreFile(file, base, {
                        mutations,
                        modifiedAt,
                        ...(appearanceSource ? {appearanceSource} : {}),
                    });
                    if (isBrowserPageOpsWasmFailure(result)) {
                        failure = result;
                        return null;
                    }
                    appended = result;
                    return result.length;
                },
                {allowForeignBase: true},
            );
            if (lease === null || !appended) {
                return {
                    applied: false,
                    validation: null,
                    error: {
                        code: 'native-failure',
                        message: failure?.error.message ?? 'Native PDF mutation was not applied',
                    },
                } satisfies IPdfNativeSaveResult;
            }
            const staged = {...appended, lease};
            try {
                const stagedOutput = await createBrowserStoreStagedArtifact(browserDocumentStore, path, {
                    leaseId: staged.lease,
                    size: staged.length,
                    sha256: staged.sha256,
                    validations: {
                        qpdfCheck: false,
                        tailCheck: true,
                        semanticCheck: true,
                        semanticScopeSha256: nativePdfSemanticScope,
                        fsynced: false,
                    },
                });
                browserNativeMutationLeases.set(stagedOutput.leaseId, {
                    path,
                    identityBindings: staged.identityBindings,
                });
                return {
                    applied: true,
                    validation: createValidBrowserOutputResult(),
                    nativeMutationPostconditionsVerified: true,
                    identityBindings: staged.identityBindings,
                    stagedOutput,
                } satisfies IPdfNativeSaveResult;
            } catch (error) {
                await browserDocumentStore.discardAppend(path, staged.lease);
                throw error;
            }
        },
        releaseManagedTempFileHandle: releaseNativeMutationLease,
        async cloneStagedPdfNativeMutationToWorkingCopy(stagedOutput, originalPath) {
            try {
                return await createBrowserWorkingCopyFromBytes({
                    fileName: getBrowserDocumentFileName(stagedOutput.path),
                    data: await browserDocumentStore.appendedContent(stagedOutput.path, stagedOutput.leaseId),
                    ...(originalPath ? {sourceRef: originalPath} : {}),
                });
            } finally {
                await releaseNativeMutationLease(stagedOutput.leaseId);
            }
        },
        async replaceWorkingCopyFromStagedPdfNativeMutation(path, stagedOutput, options) {
            try {
                // Only Save As rescue may build on a foreign-staged (:1:s) base;
                // working-copy replacement (e.g. annotation flush before Rotate/Crop)
                // must refuse committing edits onto an externally replaced file.
                await browserDocumentStore.assertDocumentRevisionCurrent(path, options.expectedDocumentRevisionToken, {
                    allowStagedBase: false,
                });
                await browserDocumentStore.commitAppend(
                    path,
                    options.expectedDocumentRevisionToken,
                    requireNativeMutationLease(path, stagedOutput),
                );
            } finally {
                await releaseNativeMutationLease(stagedOutput.leaseId);
            }
            await clearSearchCaches(path);
            return true;
        },
        async commitStagedPdfNativeMutations(path, stagedOutput, options) {
            if (!options?.expectedDocumentRevisionToken) {
                throw new Error('Browser staged PDF save requires the document revision');
            }
            const identityBindings = browserNativeMutationLeases.get(stagedOutput.leaseId)?.identityBindings;
            let committed: Awaited<ReturnType<typeof saveWorkingBytesToSource>>;
            try {
                committed = await saveWorkingBytesToSource(path, options, requireNativeMutationLease(path, stagedOutput));
            } catch (error) {
                // The file changed since it was opened: a save result that offers Save As.
                if (!(error instanceof BrowserDocumentSourceChangedError)) {
                    throw error;
                }
                return {
                    applied: false,
                    validation: null,
                    reason: 'original-changed',
                    externalWriteCommitted: false,
                    error: {
                        code: 'io',
                        message: error.message,
                    },
                } satisfies IPdfNativeSaveResult;
            } finally {
                await releaseNativeMutationLease(stagedOutput.leaseId);
            }
            if (!committed) {
                return {
                    applied: false,
                    validation: null,
                } satisfies IPdfNativeSaveResult;
            }
            await clearSearchCaches(path);
            return {
                applied: true,
                validation: createValidBrowserOutputResult(),
                nativeMutationPostconditionsVerified: true,
                documentRevision: committed,
                ...(identityBindings ? {identityBindings} : {}),
            } satisfies IPdfNativeSaveResult;
        },
        async parsePdfAnnotations(path, options) {
            await browserDocumentStore.assertDocumentRevisionCurrent(path, options.expectedDocumentRevisionToken);
            // The engine reads the revision's objects and the streams it parses by range.
            const source = await browserDocumentStore.readableBlob(path);
            const wasmResult = await runBrowserPageOpsWorkerRequest(
                'parseAnnotations',
                {source},
                {
                    dedicated: true,
                    ...(options.signal ? {signal: options.signal} : {}),
                },
            );
            const parsed = decodeBrowserPdfAnnotationsOutput(wasmResult.data);
            await browserDocumentStore.assertDocumentRevisionCurrent(path, options.expectedDocumentRevisionToken);
            return {
                documentRevisionToken: options.expectedDocumentRevisionToken,
                ...parsed,
            };
        },
        async statFile(path) {
            const stat = await browserDocumentStore.stat(path);
            const {modifiedAt, ...rest} = stat;
            return {
                ...rest,
                ...(modifiedAt === undefined ? {} : {modifiedAt: createEpochMs(modifiedAt)}),
            };
        },
        readFileRange(path, offset, length) {
            return browserDocumentStore.readRange(path, offset, length);
        },
        async getPdfNativePageSizes(path, options) {
            const parsedOptions = v.parse(PDF_NATIVE_PAGE_SIZES_EXACT_OPTIONS_SCHEMA, options, {abortEarly: true});
            const {
                blob: source,
                token,
                byteRevision,
                instance,
            } = await browserDocumentStore.readableRevision(path, {
                token: parsedOptions.expectedDocumentRevisionToken,
            });
            const result = await runBrowserPageOpsWorkerRequest(
                'readPageSizes',
                {source},
                {
                    dedicated: true,
                    requireWorker: true,
                },
            );
            if (isBrowserPageOpsWasmFailure(result)) {
                throw new Error(result.error.message);
            }
            await browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
                strict: true,
                expectedInstance: instance,
                ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
            });
            return {
                kind: 'exact',
                documentRef: requireDocumentRef(path),
                documentRevisionToken: token,
                pageCount: result.pageCount,
                pages: result.pages,
            };
        },
        async getPdfPageDisplayList(path, options) {
            const result = await runRevisionFencedPageRead(
                path,
                options,
                PDF_PAGE_DISPLAY_LIST_OPTIONS_SCHEMA,
                (source, parsedOptions, signal, sourceKey) =>
                    runBrowserPageOpsWorkerRequest(
                        'readPageDisplayList',
                        {source, pageNumber: parsedOptions.pageNumber},
                        {
                            requireWorker: true,
                            sourceKey,
                            affinityKey: `${sourceKey}:p${String(parsedOptions.pageNumber)}`,
                            ...(signal ? {signal} : {}),
                        },
                    ),
            );
            return {commands: result.commands};
        },
        async getPdfPageImage(path, options) {
            const result = await runRevisionFencedPageRead(
                path,
                options,
                PDF_PAGE_IMAGE_OPTIONS_SCHEMA,
                (source, parsedOptions, signal, sourceKey) =>
                    runBrowserPageOpsWorkerRequest(
                        'decodePageImage',
                        {source, request: parsedOptions.request},
                        {
                            requireWorker: true,
                            sourceKey,
                            affinityKey: `${sourceKey}:p${String(parsedOptions.request.pageNumber)}`,
                            ...(signal ? {signal} : {}),
                        },
                    ),
            );
            return {pixels: result.pixels};
        },
        getPdfViewerData(path, options) {
            return runRevisionFencedPageRead(path, options, PDF_VIEWER_DATA_OPTIONS_SCHEMA, (source, parsedOptions, signal, sourceKey) =>
                runBrowserPageOpsWorkerRequest(
                    'readViewerData',
                    {source, query: parsedOptions.query},
                    {
                        requireWorker: true,
                        sourceKey,
                        affinityKey:
                            'pageNumber' in parsedOptions.query ? `${sourceKey}:p${String(parsedOptions.query.pageNumber)}` : sourceKey,
                        ...(signal ? {signal} : {}),
                    },
                ),
            );
        },
        getDocumentRevision(path) {
            return browserDocumentStore.getDocumentRevision(path);
        },
        onDocumentRevisionChanged(callback) {
            return browserDocumentStore.onDocumentRevisionChanged(callback);
        },
        analyzePdfConformance: (path, options) => analyzeBrowserPdfConformance(path, options),
        validatePdfPath: (path, options) => validateBrowserPdfPath(path, options),
        printPdfData() {
            return Promise.resolve({
                success: false,
                error: BROWSER_NATIVE_PRINT_UNSUPPORTED,
                unsupportedReason: 'requires-native-backend',
            });
        },
        printPdfPath() {
            return Promise.resolve({
                success: false,
                error: BROWSER_NATIVE_PRINT_UNSUPPORTED,
                unsupportedReason: 'requires-native-backend',
            });
        },
        async writeFile(path, data, options) {
            await clearSearchCaches();
            return browserDocumentStore.write(path, data, options);
        },
        // Only an OCR result replaces a working copy; it is applied through
        // the receipt staged for that document and revision.
        async replaceWorkingCopyFromPath(workingCopyPath, sourcePath, options) {
            const {commitBrowserOcrResult} = await import('@app/platform/browser-api/browserOcrCapability');
            const committed = await commitBrowserOcrResult(workingCopyPath, sourcePath, options?.expectedDocumentRevisionToken);
            await clearSearchCaches(workingCopyPath);
            return committed;
        },
        async savePdfData(path, data, options, commitCallbacks) {
            const {saveName} = await browserDocumentStore.getSaveTarget(path);
            const validation = await validateBrowserPdfData(data, {fileName: saveName});
            if (!validation.isValid) {
                return validation;
            }

            await commitCallbacks?.verifyBytesBeforeCommit?.(data);
            await commitCallbacks?.assertBeforeCommit?.();
            await browserDocumentStore.write(path, data, options);
            if (options?.workingCopyOnly === true) {
                await clearSearchCaches();
                return validation;
            }
            const revision = await browserDocumentStore.getDocumentRevision(path);
            const saved = await saveWorkingBytesToSource(path, {expectedDocumentRevisionToken: revision.token});
            if (!saved) {
                return {
                    ...validation,
                    isValid: false,
                    errors: [],
                };
            }
            await clearSearchCaches();
            return validation;
        },
        // Streams a DOCX into the file chosen for `path`, or, without a file
        // handle, into `path`'s own record and then a download.
        async beginDocxFileStream(path) {
            const {saveHandle: handle, saveName} = await browserDocumentStore.getSaveTarget(path);
            const sink = await openBrowserOutputSink(
                {
                    fileName: handle?.name ?? ensureDocxExtension(saveName),
                    ...(handle ? {handle} : {stagingRef: path}),
                },
                {mimeType: DOCX_MIME_TYPE},
            );
            const sessionId = createSessionId('browser-docx');
            docxStreams.set(sessionId, sink);
            return {sessionId};
        },
        async writeDocxFileStreamChunk(sessionId, chunk) {
            await requireDocxStream(sessionId).write(chunk);
            return true;
        },
        async commitDocxFileStream(sessionId) {
            await requireDocxStream(sessionId)
                .close()
                .finally(() => docxStreams.delete(sessionId));
            return true;
        },
        async cancelDocxFileStream(sessionId) {
            const sink = docxStreams.get(sessionId);
            docxStreams.delete(sessionId);
            return sink ? sink.abort() : false;
        },
        async createWorkingCopyFromData(fileName, data, originalPath, password) {
            return createBrowserWorkingCopyFromBytes({
                fileName,
                data,
                mimeType: 'application/pdf',
                ...(password === undefined ? {} : {password}),
                ...(originalPath && isBrowserDocumentRef(originalPath) ? {sourceRef: originalPath} : {}),
            });
        },
        async createWorkingCopyFromPath(sourcePath, originalPath, password) {
            const sourceRef = originalPath && isBrowserDocumentRef(originalPath) ? parseDocumentRef(originalPath) : null;
            return browserDocumentStore.withPendingOpen(
                sourceRef ? [sourcePath, sourceRef] : [sourcePath],
                async () => {
                    // A working copy's copy is a fork: an independent document with its bytes, baseline and drafts.
                    const sourceEntry = await browserDocumentStore.requireEntry(sourcePath);
                    const workingPath = await browserDocumentStore.cloneAsWorkingCopy(sourcePath);
                    const workingEntry = await browserDocumentStore.requireEntry(workingPath);
                    if (sourceRef) {
                        workingEntry.sourceRef = sourceRef;
                    }
                    try {
                        const opened = sourceEntry.kind !== 'working';
                        assertBrowserWorkingCopyDecrypted(await decryptBrowserWorkingCopy(workingPath, password, opened ? {} : undefined));
                        if (opened) {
                            browserDocumentStore.unload(sourcePath);
                        }
                        return workingPath;
                    } catch (error) {
                        await discardWorkingCopy(workingPath);
                        throw error;
                    }
                },
                (_result, error) => error instanceof Error && error.message === 'PDF decryption requires a password',
            );
        },
        async saveFileStructured(path, revisionOptions) {
            const result = await saveWorkingBytesToSourceStructured(path, revisionOptions);
            if (result.ok) {
                await clearSearchCaches();
            }
            return result;
        },
        restoreDocumentRevision(path, revision, options) {
            return browserDocumentStore.restoreRevision(path, revision, options?.expectedDocumentRevisionToken);
        },
        retainDocumentRevisions(path, revisions) {
            return browserDocumentStore.retainRevisions(path, revisions);
        },
        async cleanupFile(path) {
            await closeBrowserWorkingCopyWork(path);
            const sourceRef = await browserDocumentStore.getSourceRef(path).catch(() => path);
            for (const ref of new Set([path, sourceRef])) {
                await browserDocumentStore.cleanupDetachedDocument(ref);
                await clearSearchCaches(ref);
            }
        },
        setWindowTitle(title) {
            if (typeof document !== 'undefined') {
                document.title = title;
            }
            syncBrowserWindowTitle();
            return Promise.resolve();
        },
        showItemInFolder: showBrowserDocumentInDownloads,
        recentFiles: {
            // An entry whose file or stored copy is gone leaves the list; storage that cannot answer keeps it.
            async get() {
                const recentFiles = browserDocumentStore.getRecentFiles();
                const kept: IRecentFile[] = [];
                for (const file of recentFiles) {
                    const stored = await browserDocumentStore.isStored(file.originalPath).catch(() => true);
                    if (stored) {
                        kept.push(file);
                    } else {
                        await browserDocumentStore.removeRecentFile(file.originalPath);
                    }
                }
                return kept;
            },
            async remove(path) {
                await browserDocumentStore.removeRecentFile(path);
                await clearSearchCaches(path);
            },
            // Gone means its file or stored copy is gone; storage that cannot answer keeps the entry.
            async removeIfMissing(path) {
                if (await browserDocumentStore.isStored(path).catch(() => true)) {
                    return false;
                }
                const removed = await browserDocumentStore.removeRecentFile(path);
                await clearSearchCaches(path);
                return removed;
            },
            async clear() {
                await browserDocumentStore.clearRecentFiles();
                await clearSearchCaches();
            },
            async readingView(workingCopy) {
                return (await browserSettingsCapability.get()).rememberDocumentView
                    ? browserDocumentStore.readRecentReadingView(workingCopy)
                    : null;
            },
            async rememberReadingView(workingCopy, view) {
                await browserDocumentStore.rememberRecentReadingView(workingCopy, view);
                return undefined;
            },
        },
        getPathForFile(file) {
            return browserDocumentStore.getRefForFile(file);
        },
        getPathsForFiles(files) {
            return files.map((file) => browserDocumentStore.getRefForFile(file));
        },
        async registerFilesForOpen(files) {
            const refs: TDocumentRef[] = [];
            for (const file of files) {
                const ref = parseDocumentRef(await browserDocumentStore.registerFile(file));
                if (!ref) {
                    throw new Error('Browser file registration returned an invalid document reference');
                }
                refs.push(ref);
            }
            return refs;
        },
        async createCombinedPdfWorkingCopyFromFiles(files, fileName, options) {
            const refs: string[] = [];
            for (const file of files) {
                const ref = await browserDocumentStore.registerFile(file, {
                    kind: 'source',
                    retention: 'transient',
                    saveKind: 'generic',
                    saveHandle: null,
                });
                refs.push(ref);
            }

            try {
                // The combine writes the working copy where it is stored, so its pages are never read back whole.
                const workingPath = await createBrowserCombinedPdfFromPaths(refs, options, {fileName, kind: 'working'});
                try {
                    assertBrowserWorkingCopyDecrypted(await decryptBrowserWorkingCopy(workingPath));
                    return workingPath;
                } catch (error) {
                    await browserDocumentStore.remove(workingPath).catch(() => undefined);
                    throw error;
                }
            } finally {
                await cleanupTransientOpenRefs(refs);
            }
        },
    };
}
