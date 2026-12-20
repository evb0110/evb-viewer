import type {
    ICreateCombinedPdfFromFilesOptions,
    IPdfSerializedSaveOptions,
    TPreparedPdfOptimizeCandidateSave,
    TPreparedPdfOptimizeCopy,
} from '@contracts/electronApiDocuments';
import { PDF_SERIALIZED_COMMIT_CALLBACKS_SCHEMA } from '@contracts/electronApiDocuments';
import { definePlatformFeature, type TPlatformFeatureSchema, type TFeatureEventMap } from '@contracts/platformFeature';
import {
    applyNativeMutationsArgs,
    booleanResult,
    bytesResult,
    cancelOpenBatchArgs,
    cancellationResult,
    keptOriginalArgs,
    cancelRequestArgs,
    captureOptimizeDraftSampleArgs,
    cloneStagedNativeMutationArgs,
    commitNativeMutationsArgs,
    createWorkingCopyFromDataArgs,
    createWorkingCopyFromPathArgs,
    conformanceResult,
    discardOptimizedCandidateArgs,
    documentRevisionArgs,
    documentRevisionEvent,
    documentSaveResult,
    fileStatResult,
    inspectOptimizationArgs,
    managedHandleArgs,
    managedHandleResult,
    menuStateArgs,
    nativeSaveResult,
    noPayload,
    nonNegativeInteger,
    nullableDocumentRefResult,
    nullableStringResult,
    openBatchProgress,
    openDocumentDirectArgs,
    openDocumentDirectBatchArgs,
    openFileResult,
    openingGeometryArgs,
    openingGeometryResult,
    optimizeAsCopyArgs,
    optimizeCandidateResult,
    optimizeInspectionResult,
    optimizeDraftSampleResult,
    optimizeInteractionArgs,
    optimizePreviewPairResult,
    optimizeProgress,
    optimizeResult,
    pageDisplayListArgs,
    pageDisplayListResult,
    pageImageArgs,
    pageImageResult,
    viewerDataArgs,
    viewerDataResult,
    pageSizesArgs,
    pageSizesResult,
    pathArgs,
    pdfPathArgs,
    pinDocumentRevisionArgs,
    prepareOptimizedCandidateArgs,
    printPdfDataArgs,
    PDF_PRINT_LAYOUT_REPORT_EVENT_SCHEMA,
    printPdfPathArgs,
    printResult,
    readFileArgs,
    pdfOpeningPageResult,
    pdfPageLabelRangesResult,
    readFileRangeArgs,
    recentFilesResult,
    releaseManagedHandleArgs,
    releasePinnedDocumentRevisionArgs,
    renderOptimizedPreviewPairArgs,
    repairPdfArgs,
    replaceWorkingCopyArgs,
    replaceWorkingCopyFromStagedNativeMutationArgs,
    restoreDocumentRevisionArgs,
    retainDocumentRevisionsArgs,
    revisionResult,
    saveFileStructuredArgs,
    saveOptimizedCandidateArgs,
    savePdfAsArgs,
    savePdfDialogArgs,
    statFileArgs,
    validationResult,
    writeFileArgs,
} from '@contracts/documentsPlatformFeatureSchemas';
import { PDF_NATIVE_PRINT_DIALOG_OPENED_EVENT_SCHEMA } from '@contracts/pdfPathPrintOptions';
import { parsePdfAnnotationsArgs, pdfAnnotationParseResult } from '@contracts/pdfAnnotationParseSchemas';
import { pdfValidationPathArgs } from '@contracts/pdfValidationPathArgs';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { isRecord } from '@contracts/runtimeGuards';
import { PDF_REVISION_OPTIONS_SCHEMA } from '@contracts/documentsPersistenceSchemas';
import * as v from 'valibot';
import { RECENT_READING_VIEW_SCHEMA } from '@contracts/recentReadingView';

const optionalEverywhere = {
    browser: false,
    electron: false,
} as const;
const requiredEverywhere = {
    browser: true,
    electron: true,
} as const;
const browserImplementedOptional = {
    optionalWhenImplemented: true,
    required: optionalEverywhere,
} as const;
const electronImplementedOptional = {
    ...browserImplementedOptional,
    browser: {
        unsupported: 'omitted',
        reason: 'requires-native-backend',
    },
} as const;
const noArgs = v.strictTuple([]);
const voidResult = v.undefined();
const documentRefResult = v.pipe(
    v.string('invalid document reference'),
    v.check((value) => parseDocumentRef(value) !== null, 'invalid document reference'),
    v.transform((value) => parseDocumentRef(value) as TDocumentRef),
);
const documentRefArrayResult = v.array(documentRefResult);
const fileSchema = v.custom<File>((value) => typeof File !== 'undefined' && value instanceof File);
const fileArgs = v.strictTuple([fileSchema]);
const filesArgs = v.strictTuple([v.array(fileSchema)]);
const combinedFilesOptionsSchema = v.custom<ICreateCombinedPdfFromFilesOptions>(
    (value) =>
        isRecord(value) &&
        (value.onProgress === undefined || typeof value.onProgress === 'function') &&
        (value.signal === undefined || (typeof AbortSignal !== 'undefined' && value.signal instanceof AbortSignal)) &&
        (value.matchImagePageWidths === undefined || typeof value.matchImagePageWidths === 'boolean'),
);
const combinedFilesArgs = v.strictTuple([v.array(fileSchema), v.string(), v.optional(combinedFilesOptionsSchema)]);

function defineIpcMethod<
    const TName extends string,
    const TArgs extends TPlatformFeatureSchema<unknown[]>,
    const TResult extends TPlatformFeatureSchema,
    const TMain extends string,
    const TContext extends 'none' | 'sender',
>(name: TName, args: TArgs, result: TResult, main: TMain, context: TContext) {
    return {
        kind: 'async',
        ipc: {
            args,
            result,
        },
        main: {
            method: main,
            context,
        },
        browser: { method: name },
        lazy: 'forwarded',
    } as const;
}

function defineLocalMethod<
    const TName extends string,
    const TKind extends 'async' | 'void',
    const TArgs extends TPlatformFeatureSchema<unknown[]>,
    const TResult extends TPlatformFeatureSchema,
>(name: TName, kind: TKind, args: TArgs, result: TResult) {
    return {
        kind,
        local: {
            args,
            result,
        },
        browser: { method: name },
        lazy: 'forwarded',
    } as const;
}

function defineEvent<const TName extends string, const TPayload extends TPlatformFeatureSchema>(name: TName, payload: TPayload) {
    return {
        kind: 'event',
        payload,
        browser: { method: name },
        lazy: 'forwarded',
    } as const;
}

const openDocumentDialog = defineIpcMethod('openDocumentDialog', noArgs, openFileResult, 'openDocumentDialog', 'sender');
const openDocumentBatchProgressEvent = defineEvent('onOpenDocumentDirectBatchProgress', openBatchProgress);

export const DOCUMENT_PICKER_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentPicker',
    required: requiredEverywhere,
    methods: {
        openDocumentDialog,
        openCombineDialog: defineIpcMethod('openCombineDialog', noArgs, openFileResult, 'openCombineDialog', 'sender'),
        openImageDialog: defineIpcMethod('openImageDialog', noArgs, nullableStringResult, 'openImageDialog', 'sender'),
        getPathForFile: {
            kind: 'sync',
            args: fileArgs,
            result: documentRefResult,
            browser: { method: 'getPathForFile' },
            lazy: 'direct',
        },
        getPathsForFiles: {
            kind: 'sync',
            args: filesArgs,
            result: documentRefArrayResult,
            browser: { method: 'getPathsForFiles' },
            lazy: 'direct',
        },
        registerFilesForOpen: defineLocalMethod('registerFilesForOpen', 'async', filesArgs, documentRefArrayResult),
        createCombinedPdfWorkingCopyFromFiles: {
            ...defineLocalMethod('createCombinedPdfWorkingCopyFromFiles', 'async', combinedFilesArgs, documentRefResult),
            ...browserImplementedOptional,
        },
    },
    events: {},
});

export const DOCUMENT_OPEN_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentOpen',
    required: requiredEverywhere,
    methods: {
        openDocumentDirect: defineIpcMethod('openDocumentDirect', openDocumentDirectArgs, openFileResult, 'openDocumentDirect', 'sender'),
        openDocumentDirectBatch: defineIpcMethod(
            'openDocumentDirectBatch',
            openDocumentDirectBatchArgs,
            openFileResult,
            'openDocumentDirectBatch',
            'sender',
        ),
        cancelOpenDocumentDirectBatch: {
            ...defineIpcMethod(
                'cancelOpenDocumentDirectBatch',
                cancelOpenBatchArgs,
                booleanResult,
                'cancelOpenDocumentDirectBatch',
                'sender',
            ),
            ...electronImplementedOptional,
        },
        forgetKeptOriginal: {
            ...defineIpcMethod('forgetKeptOriginal', keptOriginalArgs, voidResult, 'forgetKeptOriginal', 'none'),
            ...electronImplementedOptional,
        },
    },
    events: { onOpenDocumentDirectBatchProgress: openDocumentBatchProgressEvent },
});

export const DOCUMENT_WORKING_COPY_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentWorkingCopy',
    required: requiredEverywhere,
    methods: {
        createWorkingCopyFromData: defineIpcMethod(
            'createWorkingCopyFromData',
            createWorkingCopyFromDataArgs,
            documentRefResult,
            'createWorkingCopyFromData',
            'sender',
        ),
        createWorkingCopyFromPath: defineIpcMethod(
            'createWorkingCopyFromPath',
            createWorkingCopyFromPathArgs,
            documentRefResult,
            'createWorkingCopyFromPath',
            'sender',
        ),
        parsePdfAnnotations: defineIpcMethod(
            'parsePdfAnnotations',
            parsePdfAnnotationsArgs,
            pdfAnnotationParseResult,
            'parsePdfAnnotations',
            'sender',
        ),
        restoreDocumentRevision: defineIpcMethod(
            'restoreDocumentRevision',
            restoreDocumentRevisionArgs,
            revisionResult,
            'restoreDocumentRevision',
            'sender',
        ),
        retainDocumentRevisions: defineIpcMethod(
            'retainDocumentRevisions',
            retainDocumentRevisionsArgs,
            voidResult,
            'retainDocumentRevisions',
            'sender',
        ),
        cleanupFile: defineIpcMethod('cleanupFile', pathArgs('path'), voidResult, 'cleanupFile', 'sender'),
        pinDocumentRevision: {
            ...defineIpcMethod('pinDocumentRevision', pinDocumentRevisionArgs, documentRefResult, 'pinDocumentRevision', 'sender'),
            ...electronImplementedOptional,
        },
        releasePinnedDocumentRevision: {
            ...defineIpcMethod(
                'releasePinnedDocumentRevision',
                releasePinnedDocumentRevisionArgs,
                voidResult,
                'releasePinnedDocumentRevision',
                'sender',
            ),
            ...electronImplementedOptional,
        },
    },
    events: {},
});

const savePdfDataLocalArgs = v.pipe(
    v.strictTuple([
        documentRefResult,
        v.custom<Uint8Array>((value) => value instanceof Uint8Array),
        v.optional(PDF_REVISION_OPTIONS_SCHEMA),
        v.optional(PDF_SERIALIZED_COMMIT_CALLBACKS_SCHEMA),
    ]),
    v.transform(
        (args) =>
            args as [
                TDocumentRef,
                Uint8Array,
                (IPdfSerializedSaveOptions | undefined)?,
                (v.InferOutput<typeof PDF_SERIALIZED_COMMIT_CALLBACKS_SCHEMA> | undefined)?,
            ],
    ),
);

const prepareOptimizeAsCopyArgs = v.strictTuple([documentRefResult]);
const preparedOptimizeAsCopyResult = v.custom<TPreparedPdfOptimizeCopy | null>((value) => value === null || typeof value === 'function');
const prepareSaveOptimizedCandidateArgs = prepareOptimizeAsCopyArgs;
const preparedOptimizedCandidateSaveResult = v.custom<TPreparedPdfOptimizeCandidateSave | null>(
    (value) => value === null || typeof value === 'function',
);

/** A long-running optimize method both shells implement; its native timeout lives in the transport. */
function defineOptimizeIpcMethod<
    const TName extends string,
    const TArgs extends TPlatformFeatureSchema<unknown[]>,
    const TResult extends TPlatformFeatureSchema,
>(name: TName, args: TArgs, result: TResult) {
    return {
        ...defineIpcMethod(name, args, result, name, 'sender'),
        ...browserImplementedOptional,
    } as const;
}

export const DOCUMENT_FILES_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentFiles',
    required: requiredEverywhere,
    methods: {
        readFile: defineIpcMethod('readFile', readFileArgs, bytesResult, 'readFile', 'sender'),
        readPdfPageLabelRanges: defineIpcMethod(
            'readPdfPageLabelRanges',
            pathArgs('path'),
            pdfPageLabelRangesResult,
            'readPdfPageLabelRanges',
            'sender',
        ),
        readPdfOpeningPage: defineIpcMethod('readPdfOpeningPage', pathArgs('path'), pdfOpeningPageResult, 'readPdfOpeningPage', 'sender'),
        statFile: defineIpcMethod('statFile', statFileArgs, fileStatResult, 'statFile', 'sender'),
        readFileRange: defineIpcMethod('readFileRange', readFileRangeArgs, bytesResult, 'readFileRange', 'sender'),
        getPdfOpeningGeometry: {
            ...defineIpcMethod('getPdfOpeningGeometry', openingGeometryArgs, openingGeometryResult, 'getPdfOpeningGeometry', 'sender'),
            ...electronImplementedOptional,
        },
        getPdfNativePageSizes: {
            ...defineIpcMethod('getPdfNativePageSizes', pageSizesArgs, pageSizesResult, 'getPdfNativePageSizes', 'sender'),
            ...electronImplementedOptional,
            browser: { method: 'getPdfNativePageSizes' },
        },
        getPdfPageDisplayList: defineIpcMethod(
            'getPdfPageDisplayList',
            pageDisplayListArgs,
            pageDisplayListResult,
            'getPdfPageDisplayList',
            'sender',
        ),
        getPdfPageImage: defineIpcMethod('getPdfPageImage', pageImageArgs, pageImageResult, 'getPdfPageImage', 'sender'),
        getPdfViewerData: defineIpcMethod('getPdfViewerData', viewerDataArgs, viewerDataResult, 'getPdfViewerData', 'sender'),
        getDocumentRevision: defineIpcMethod('getDocumentRevision', documentRevisionArgs, revisionResult, 'getDocumentRevision', 'sender'),
        savePdfAs: defineIpcMethod('savePdfAs', savePdfAsArgs, nullableDocumentRefResult, 'savePdfAs', 'sender'),
        savePdfDialog: defineIpcMethod('savePdfDialog', savePdfDialogArgs, nullableStringResult, 'savePdfDialog', 'sender'),
        saveDocxAs: defineIpcMethod('saveDocxAs', pathArgs('workingPath'), nullableDocumentRefResult, 'saveDocxAs', 'sender'),
        writeFile: defineIpcMethod('writeFile', writeFileArgs, booleanResult, 'writeFile', 'sender'),
        replaceWorkingCopyFromPath: defineIpcMethod(
            'replaceWorkingCopyFromPath',
            replaceWorkingCopyArgs,
            booleanResult,
            'replaceWorkingCopyFromPath',
            'sender',
        ),
        saveFileStructured: defineIpcMethod(
            'saveFileStructured',
            saveFileStructuredArgs,
            documentSaveResult,
            'saveFileStructured',
            'sender',
        ),
        savePdfData: defineLocalMethod('savePdfData', 'async', savePdfDataLocalArgs, validationResult),
        createManagedTempFileHandle: {
            ...defineIpcMethod(
                'createManagedTempFileHandle',
                managedHandleArgs,
                managedHandleResult,
                'createManagedTempFileHandle',
                'sender',
            ),
            ...electronImplementedOptional,
        },
        releaseManagedTempFileHandle: {
            ...defineIpcMethod(
                'releaseManagedTempFileHandle',
                releaseManagedHandleArgs,
                booleanResult,
                'releaseManagedTempFileHandle',
                'sender',
            ),
            ...electronImplementedOptional,
            browser: { method: 'releaseManagedTempFileHandle' },
        },
        repairPdf: {
            ...defineIpcMethod('repairPdf', repairPdfArgs, validationResult, 'repairPdf', 'sender'),
            ...electronImplementedOptional,
        },
        optimizePdfForInteraction: {
            ...defineIpcMethod(
                'optimizePdfForInteraction',
                optimizeInteractionArgs,
                validationResult,
                'optimizePdfForInteraction',
                'sender',
            ),
            ipc: {
                args: optimizeInteractionArgs,
                result: validationResult,
            },
            ...electronImplementedOptional,
        },
        optimizePdfAsCopy: {
            ...defineIpcMethod('optimizePdfAsCopy', optimizeAsCopyArgs, optimizeResult, 'optimizePdfAsCopy', 'sender'),
            ...electronImplementedOptional,
            browser: { method: 'optimizePdfAsCopy' },
        },
        // Its picker must open inside the submit gesture, so it is called directly.
        prepareOptimizePdfAsCopy: {
            ...defineLocalMethod('prepareOptimizePdfAsCopy', 'async', prepareOptimizeAsCopyArgs, preparedOptimizeAsCopyResult),
            ...browserImplementedOptional,
            lazy: 'direct',
        },
        inspectPdfForOptimization: defineOptimizeIpcMethod('inspectPdfForOptimization', inspectOptimizationArgs, optimizeInspectionResult),
        prepareOptimizedPdfCandidate: defineOptimizeIpcMethod(
            'prepareOptimizedPdfCandidate',
            prepareOptimizedCandidateArgs,
            optimizeCandidateResult,
        ),
        // Desktop's Save dialog stays open inside this call.
        saveOptimizedPdfCandidate: defineOptimizeIpcMethod('saveOptimizedPdfCandidate', saveOptimizedCandidateArgs, optimizeResult),
        // Its picker must open inside the Save Copy gesture, so it is called directly.
        prepareSaveOptimizedPdfCandidate: {
            ...defineLocalMethod(
                'prepareSaveOptimizedPdfCandidate',
                'async',
                prepareSaveOptimizedCandidateArgs,
                preparedOptimizedCandidateSaveResult,
            ),
            ...browserImplementedOptional,
            lazy: 'direct',
        },
        discardOptimizedPdfCandidate: {
            ...defineIpcMethod(
                'discardOptimizedPdfCandidate',
                discardOptimizedCandidateArgs,
                booleanResult,
                'discardOptimizedPdfCandidate',
                'sender',
            ),
            ...browserImplementedOptional,
        },
        cancelPdfOptimize: {
            ...defineIpcMethod('cancelPdfOptimize', cancelRequestArgs, cancellationResult, 'cancelPdfOptimize', 'sender'),
            ...browserImplementedOptional,
        },
        renderOptimizedPdfPreviewPair: defineOptimizeIpcMethod(
            'renderOptimizedPdfPreviewPair',
            renderOptimizedPreviewPairArgs,
            optimizePreviewPairResult,
        ),
        capturePdfOptimizeDraftSample: defineOptimizeIpcMethod(
            'capturePdfOptimizeDraftSample',
            captureOptimizeDraftSampleArgs,
            optimizeDraftSampleResult,
        ),
        cancelPdfOptimizeDraftSample: {
            ...defineIpcMethod(
                'cancelPdfOptimizeDraftSample',
                cancelRequestArgs,
                cancellationResult,
                'cancelPdfOptimizeDraftSample',
                'sender',
            ),
            ...browserImplementedOptional,
        },
        applyPdfNativeMutationsToWorkingCopy: {
            ...defineIpcMethod(
                'applyPdfNativeMutationsToWorkingCopy',
                applyNativeMutationsArgs,
                nativeSaveResult,
                'applyPdfNativeMutationsToWorkingCopy',
                'sender',
            ),
            ipc: {
                args: applyNativeMutationsArgs,
                result: nativeSaveResult,
            },
            ...electronImplementedOptional,
            browser: { method: 'applyPdfNativeMutationsToWorkingCopy' },
        },
        commitStagedPdfNativeMutations: {
            ...defineIpcMethod(
                'commitStagedPdfNativeMutations',
                commitNativeMutationsArgs,
                nativeSaveResult,
                'commitStagedPdfNativeMutations',
                'sender',
            ),
            ...electronImplementedOptional,
            browser: { method: 'commitStagedPdfNativeMutations' },
        },
        cloneStagedPdfNativeMutationToWorkingCopy: {
            ...defineIpcMethod(
                'cloneStagedPdfNativeMutationToWorkingCopy',
                cloneStagedNativeMutationArgs,
                documentRefResult,
                'cloneStagedPdfNativeMutationToWorkingCopy',
                'sender',
            ),
            ipc: {
                args: cloneStagedNativeMutationArgs,
                result: documentRefResult,
            },
            ...electronImplementedOptional,
            browser: { method: 'cloneStagedPdfNativeMutationToWorkingCopy' },
        },
        replaceWorkingCopyFromStagedPdfNativeMutation: {
            ...defineIpcMethod(
                'replaceWorkingCopyFromStagedPdfNativeMutation',
                replaceWorkingCopyFromStagedNativeMutationArgs,
                booleanResult,
                'replaceWorkingCopyFromStagedPdfNativeMutation',
                'sender',
            ),
            ipc: {
                args: replaceWorkingCopyFromStagedNativeMutationArgs,
                result: booleanResult,
            },
            ...electronImplementedOptional,
            browser: { method: 'replaceWorkingCopyFromStagedPdfNativeMutation' },
        },
    },
    events: {
        onDocumentRevisionChanged: defineEvent('onDocumentRevisionChanged', documentRevisionEvent),
    },
});

export const DOCUMENT_PDF_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentPdf',
    required: requiredEverywhere,
    methods: {
        analyzePdfConformance: defineIpcMethod('analyzePdfConformance', pdfPathArgs, conformanceResult, 'analyzePdfConformance', 'sender'),
        validatePdfPath: defineIpcMethod('validatePdfPath', pdfValidationPathArgs, validationResult, 'validatePdfPath', 'sender'),
        printPdfData: defineIpcMethod('printPdfData', printPdfDataArgs, printResult, 'printPdfData', 'sender'),
        cancelPdfPrint: {
            ...defineIpcMethod('cancelPdfPrint', cancelRequestArgs, cancellationResult, 'cancelPdfPrint', 'sender'),
            ...electronImplementedOptional,
        },
        printPdfPath: defineIpcMethod('printPdfPath', printPdfPathArgs, printResult, 'printPdfPath', 'sender'),
    },
    events: {
        onNativePrintDialogOpened: {
            ...defineEvent('onNativePrintDialogOpened', PDF_NATIVE_PRINT_DIALOG_OPENED_EVENT_SCHEMA),
            ...electronImplementedOptional,
        },
        onPrintLayoutReport: {
            ...defineEvent('onPrintLayoutReport', PDF_PRINT_LAYOUT_REPORT_EVENT_SCHEMA),
            ...electronImplementedOptional,
        },
    },
});

export const DOCUMENT_RECENT_FILES_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentRecentFiles',
    required: requiredEverywhere,
    methods: {
        get: defineIpcMethod('get', noArgs, recentFilesResult, 'getRecentFiles', 'sender'),
        remove: defineIpcMethod('remove', v.strictTuple([documentRefResult]), voidResult, 'removeRecentFile', 'none'),
        removeIfMissing: defineIpcMethod(
            'removeIfMissing',
            v.strictTuple([documentRefResult]),
            booleanResult,
            'removeRecentFileIfMissing',
            'none',
        ),
        clear: defineIpcMethod('clear', noArgs, voidResult, 'clearRecentFiles', 'none'),
        // The reference is the open document's working copy: main reads the
        // source identity it was admitted with, never a renderer-supplied stat.
        readingView: defineIpcMethod(
            'readingView',
            v.strictTuple([documentRefResult]),
            v.nullable(RECENT_READING_VIEW_SCHEMA),
            'getRecentReadingView',
            'sender',
        ),
        rememberReadingView: defineIpcMethod(
            'rememberReadingView',
            v.strictTuple([documentRefResult, RECENT_READING_VIEW_SCHEMA]),
            voidResult,
            'rememberRecentReadingView',
            'sender',
        ),
    },
    events: {},
});

export const DOCUMENT_WINDOW_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentWindow',
    required: requiredEverywhere,
    methods: {
        setWindowTitle: defineIpcMethod('setWindowTitle', v.strictTuple([v.string()]), voidResult, 'setWindowTitle', 'sender'),
        openExport: defineIpcMethod('openExport', v.strictTuple([documentRefResult]), v.boolean(), 'openExport', 'sender'),
        showItemInFolder: defineIpcMethod(
            'showItemInFolder',
            v.strictTuple([documentRefResult]),
            v.boolean(),
            'showItemInFolder',
            'sender',
        ),
        createWhiteboard: defineIpcMethod('createWhiteboard', noArgs, documentRefResult, 'createWhiteboard', 'sender'),
        createWhiteboardPage: defineIpcMethod('createWhiteboardPage', noArgs, documentRefResult, 'createWhiteboardPage', 'sender'),
    },
    events: {},
});

export const DOCUMENT_MENU_PLATFORM_FEATURE = definePlatformFeature({
    key: 'documentMenu',
    required: {
        browser: false,
        electron: true,
    },
    methods: {
        setMenuDocumentState: defineIpcMethod('setMenuDocumentState', menuStateArgs, voidResult, 'setMenuDocumentState', 'sender'),
        setMenuTabCount: defineIpcMethod('setMenuTabCount', v.strictTuple([nonNegativeInteger]), voidResult, 'setMenuTabCount', 'sender'),
    },
    events: {
        onPdfOptimizeProgress: defineEvent('onPdfOptimizeProgress', optimizeProgress),
        onMenuOpenPdf: defineEvent('onMenuOpenPdf', noPayload),
        onMenuInsertImageFromFile: defineEvent('onMenuInsertImageFromFile', noPayload),
        onMenuPasteImageFromClipboard: defineEvent('onMenuPasteImageFromClipboard', noPayload),
        onMenuSave: defineEvent('onMenuSave', noPayload),
        onMenuRepairSave: defineEvent('onMenuRepairSave', noPayload),
        onMenuOptimizePdfForInteraction: defineEvent('onMenuOptimizePdfForInteraction', noPayload),
        onMenuSaveAs: defineEvent('onMenuSaveAs', noPayload),
        onMenuPrint: defineEvent('onMenuPrint', noPayload),
        onMenuPrintCurrentPage: defineEvent('onMenuPrintCurrentPage', noPayload),
        onMenuExportDocx: defineEvent('onMenuExportDocx', noPayload),
        onMenuExportImages: defineEvent('onMenuExportImages', noPayload),
        onMenuExportMultiPageTiff: defineEvent('onMenuExportMultiPageTiff', noPayload),
        onMenuZoomIn: defineEvent('onMenuZoomIn', noPayload),
        onMenuZoomOut: defineEvent('onMenuZoomOut', noPayload),
        onMenuActualSize: defineEvent('onMenuActualSize', noPayload),
        onMenuFitWidth: defineEvent('onMenuFitWidth', noPayload),
        onMenuFitHeight: defineEvent('onMenuFitHeight', noPayload),
        onMenuCrop: defineEvent('onMenuCrop', noPayload),
        onMenuNumberPages: defineEvent('onMenuNumberPages', noPayload),
        onMenuOpenOcr: defineEvent('onMenuOpenOcr', noPayload),
        onMenuOpenScanCleanup: defineEvent('onMenuOpenScanCleanup', noPayload),
        onMenuOpenAnnotations: defineEvent('onMenuOpenAnnotations', noPayload),
        onMenuCaptureRegion: defineEvent('onMenuCaptureRegion', noPayload),
        onMenuToggleTextReview: defineEvent('onMenuToggleTextReview', noPayload),
        onMenuToggleContinuousScroll: defineEvent('onMenuToggleContinuousScroll', noPayload),
        onMenuViewModeSingle: defineEvent('onMenuViewModeSingle', noPayload),
        onMenuViewModeFacing: defineEvent('onMenuViewModeFacing', noPayload),
        onMenuViewModeFacingFirstSingle: defineEvent('onMenuViewModeFacingFirstSingle', noPayload),
        onMenuViewRotationCw: defineEvent('onMenuViewRotationCw', noPayload),
        onMenuViewRotationCcw: defineEvent('onMenuViewRotationCcw', noPayload),
        onMenuNavigateBack: defineEvent('onMenuNavigateBack', noPayload),
        onMenuNavigateForward: defineEvent('onMenuNavigateForward', noPayload),
        onMenuToggleAssistant: defineEvent('onMenuToggleAssistant', noPayload),
        onMenuToggleMaximizePane: defineEvent('onMenuToggleMaximizePane', noPayload),
        onMenuTogglePenTabletMode: defineEvent('onMenuTogglePenTabletMode', noPayload),
        onMenuNewWhiteboard: defineEvent('onMenuNewWhiteboard', noPayload),
        onMenuFind: defineEvent('onMenuFind', noPayload),
        onMenuUndo: defineEvent('onMenuUndo', noPayload),
        onMenuRedo: defineEvent('onMenuRedo', noPayload),
        onMenuDeletePages: defineEvent('onMenuDeletePages', noPayload),
        onMenuExtractPages: defineEvent('onMenuExtractPages', noPayload),
        onMenuRotateCw: defineEvent('onMenuRotateCw', noPayload),
        onMenuRotateCcw: defineEvent('onMenuRotateCcw', noPayload),
        onMenuInsertPages: defineEvent('onMenuInsertPages', noPayload),
        onMenuOpenRecentFile: defineEvent('onMenuOpenRecentFile', documentRefResult),
        onMenuOpenExternalPaths: defineEvent('onMenuOpenExternalPaths', documentRefArrayResult),
        onMenuClearRecentFiles: defineEvent('onMenuClearRecentFiles', noPayload),
    },
});

export const DOCUMENT_PLATFORM_FEATURES = [
    DOCUMENT_PICKER_PLATFORM_FEATURE,
    DOCUMENT_OPEN_PLATFORM_FEATURE,
    DOCUMENT_WORKING_COPY_PLATFORM_FEATURE,
    DOCUMENT_FILES_PLATFORM_FEATURE,
    DOCUMENT_PDF_PLATFORM_FEATURE,
    DOCUMENT_RECENT_FILES_PLATFORM_FEATURE,
    DOCUMENT_WINDOW_PLATFORM_FEATURE,
    DOCUMENT_MENU_PLATFORM_FEATURE,
] as const;
export type IDocumentMenuEventMap = TFeatureEventMap<typeof DOCUMENT_MENU_PLATFORM_FEATURE>;
