/**
 * Schema-free preload transport for every platform feature: the one owner of
 * its IPC channels, timeouts and preload-provided (direct) members.
 * `definePlatformFeature` binds a feature's main-side Valibot schemas to the
 * row under the same key and rejects any member the row does not declare the
 * same way, so `preload.cjs` imports this module and never a validator.
 */
const NATIVE_IPC_TIMEOUT_MS = 30 * 60 * 1_000;

/** Provided by preload itself (sync or local), never forwarded over IPC. */
const DIRECT = { direct: true } as const;
const OPTIONAL_DIRECT = { direct: true, optional: true } as const;

function long<const TChannel extends string>(channel: TChannel) {
    return { channel, timeoutMs: NATIVE_IPC_TIMEOUT_MS } as const;
}

/** A forwarded method's channel, a timed method, a direct member, or an event. */
export type TPlatformMemberTransport =
    | string
    | { readonly channel: string; readonly timeoutMs: number }
    | { readonly direct: true; readonly optional?: true }
    | { readonly event: string; readonly subscription?: string };

type TTransportMembers = Readonly<Record<string, TPlatformMemberTransport>>;

export interface IPlatformFeatureTransport<TKey extends string = string, TMembers extends TTransportMembers = TTransportMembers> {
    readonly key: TKey;
    readonly path: readonly [string, ...string[]];
    readonly members: TMembers;
}

const NESTED_PATHS: Readonly<Record<string, readonly [string, ...string[]]>> = {
    documentRecentFiles: ['documentRecentFiles', 'recentFiles'],
};

function defineTransports<const TRows extends Record<string, TTransportMembers>>(rows: TRows) {
    const transports: Record<string, IPlatformFeatureTransport> = {};
    const channels = new Set<string>();
    for (const [key, members] of Object.entries(rows)) {
        for (const entry of Object.values(members)) {
            const entryChannels =
                typeof entry === 'string'
                    ? [entry]
                    : 'channel' in entry
                      ? [entry.channel]
                      : 'event' in entry
                        ? [entry.event, ...(entry.subscription === undefined ? [] : [entry.subscription])]
                        : [];
            for (const channel of entryChannels) {
                if (channels.has(channel)) {
                    throw new Error(`Duplicate platform feature channel: ${channel}`);
                }
                channels.add(channel);
            }
        }
        transports[key] = { key, path: NESTED_PATHS[key] ?? [key], members };
    }
    return transports as { readonly [TKey in keyof TRows & string]: IPlatformFeatureTransport<TKey, TRows[TKey]> };
}

export const PLATFORM_FEATURE_TRANSPORTS = defineTransports({
    agent: {
        getMcpIntegrationStatus: 'agent:getMcpIntegrationStatus',
        setMcpIntegrationEnabled: 'agent:setMcpIntegrationEnabled',
        getAssistantState: 'agent:getAssistantState',
        sendAssistantMessage: 'agent:sendAssistantMessage',
        interruptAssistant: 'agent:interruptAssistant',
        resetAssistantChat: 'agent:resetAssistantChat',
        disposeAssistantTab: 'agent:disposeAssistantTab',
        getAssistantInstances: 'agent:getAssistantInstances',
        saveAssistantInstances: 'agent:saveAssistantInstances',
        submitWorkspaceSnapshot: 'agent:submitWorkspaceSnapshot',
        submitCommandResponse: 'agent:submitCommandResponse',
        onMcpIntegrationChanged: { event: 'agent:mcpIntegrationChanged' },
        onAssistantEvent: { event: 'agent:assistantEvent' },
        onWorkspaceSnapshotRequest: { event: 'agent:workspaceSnapshotRequest' },
        onCommandCancelRequest: { event: 'agent:commandCancelRequest' },
        onCommandRequest: { event: 'agent:commandRequest' },
    },
    djvu: {
        startOpenForViewing: long('djvu:open:start'),
        releaseViewingPath: 'djvu:releaseViewingPath',
        startConvertToPdf: long('djvu:convert:start'),
        printDjvuPath: long('djvu:printDjvuPath'),
        cancel: 'djvu:cancel',
        getJobState: 'djvu:job:getState',
        cancelPagePreview: 'djvu:cancelPagePreview',
        searchText: long('djvu:text:search'),
        cancelTextSearch: 'djvu:text:cancel',
        getInfo: long('djvu:getInfo'),
        getPageSourceInfo: long('djvu:getPageSourceInfo'),
        getPageSizes: long('djvu:getPageSizes'),
        getPageText: long('djvu:getPageText'),
        getOutline: long('djvu:getOutline'),
        renderPagePreview: long('djvu:renderPagePreview'),
        estimateSizes: long('djvu:estimateSizes'),
        cleanupTemp: 'djvu:cleanupTemp',
        onProgress: { event: 'djvu:progress', subscription: 'djvu:progress:subscribe' },
        onConvertComplete: { event: 'djvu:convert:complete' },
        onOpenComplete: { event: 'djvu:open:complete' },
        onTextSearchProgress: { event: 'djvu:text:progress' },
        onMenuConvertToPdf: { event: 'menu:convertToPdf' },
    },
    documentFiles: {
        readFile: 'file:read',
        readPdfPageLabelRanges: 'pdf:pageLabels:read',
        readPdfOpeningPage: 'pdf:openingPage:read',
        statFile: 'file:stat',
        readFileRange: 'file:readRange',
        getPdfOpeningGeometry: long('pdf:openingGeometry'),
        getPdfNativePageSizes: long('pdf:nativePageSizes'),
        getPdfPageDisplayList: long('pdf:pageDisplayList'),
        getPdfPageImage: long('pdf:pageImage'),
        getPdfViewerData: long('pdf:viewerData'),
        getDocumentRevision: 'document:revision:get',
        savePdfAs: 'dialog:savePdfAs',
        savePdfDialog: 'dialog:savePdfDialog',
        saveDocxAs: 'dialog:saveDocxAs',
        writeFile: 'file:write',
        replaceWorkingCopyFromPath: 'file:replaceWorkingCopyFromPath',
        saveFileStructured: 'file:saveStructured',
        savePdfData: DIRECT,
        createManagedTempFileHandle: 'file:createManagedHandle',
        releaseManagedTempFileHandle: 'file:releaseManagedHandle',
        repairPdf: long('file:repairPdf'),
        optimizePdfForInteraction: long('file:optimizePdfForInteraction'),
        optimizePdfAsCopy: long('file:optimizePdfAsCopy'),
        prepareOptimizePdfAsCopy: OPTIONAL_DIRECT,
        inspectPdfForOptimization: long('file:inspectPdfForOptimization'),
        prepareOptimizedPdfCandidate: long('file:prepareOptimizedPdfCandidate'),
        saveOptimizedPdfCandidate: long('file:saveOptimizedPdfCandidate'),
        prepareSaveOptimizedPdfCandidate: OPTIONAL_DIRECT,
        discardOptimizedPdfCandidate: 'file:discardOptimizedPdfCandidate',
        cancelPdfOptimize: 'file:cancelPdfOptimize',
        renderOptimizedPdfPreviewPair: long('file:renderOptimizedPdfPreviewPair'),
        capturePdfOptimizeDraftSample: long('file:capturePdfOptimizeDraftSample'),
        cancelPdfOptimizeDraftSample: 'file:cancelPdfOptimizeDraftSample',
        applyPdfNativeMutationsToWorkingCopy: long('file:applyPdfNativeMutationsToWorkingCopy'),
        commitStagedPdfNativeMutations: 'file:commitStagedPdfNativeMutations',
        cloneStagedPdfNativeMutationToWorkingCopy: long('file:cloneStagedPdfNativeMutationToWorkingCopy'),
        replaceWorkingCopyFromStagedPdfNativeMutation: long('file:replaceWorkingCopyFromStagedPdfNativeMutation'),
        onDocumentRevisionChanged: { event: 'document:revision:changed' },
    },
    documentMenu: {
        setMenuDocumentState: 'menu:setDocumentState',
        setMenuTabCount: 'menu:setTabCount',
        onPdfOptimizeProgress: { event: 'pdf:optimize:progress' },
        onMenuOpenPdf: { event: 'menu:openPdf' },
        onMenuInsertImageFromFile: { event: 'menu:insertImageFromFile' },
        onMenuPasteImageFromClipboard: { event: 'menu:pasteImageFromClipboard' },
        onMenuSave: { event: 'menu:save' },
        onMenuRepairSave: { event: 'menu:repairSave' },
        onMenuOptimizePdfForInteraction: { event: 'menu:optimizePdfForInteraction' },
        onMenuSaveAs: { event: 'menu:saveAs' },
        onMenuPrint: { event: 'menu:print' },
        onMenuPrintCurrentPage: { event: 'menu:printCurrentPage' },
        onMenuExportDocx: { event: 'menu:exportDocx' },
        onMenuExportImages: { event: 'menu:exportImages' },
        onMenuExportMultiPageTiff: { event: 'menu:exportMultiPageTiff' },
        onMenuZoomIn: { event: 'menu:zoomIn' },
        onMenuZoomOut: { event: 'menu:zoomOut' },
        onMenuActualSize: { event: 'menu:actualSize' },
        onMenuFitWidth: { event: 'menu:fitWidth' },
        onMenuFitHeight: { event: 'menu:fitHeight' },
        onMenuCrop: { event: 'menu:crop' },
        onMenuNumberPages: { event: 'menu:numberPages' },
        onMenuOpenOcr: { event: 'menu:openOcr' },
        onMenuOpenScanCleanup: { event: 'menu:openScanCleanup' },
        onMenuOpenAnnotations: { event: 'menu:openAnnotations' },
        onMenuCaptureRegion: { event: 'menu:captureRegion' },
        onMenuToggleTextReview: { event: 'menu:toggleTextReview' },
        onMenuToggleContinuousScroll: { event: 'menu:toggleContinuousScroll' },
        onMenuViewModeSingle: { event: 'menu:viewModeSingle' },
        onMenuViewModeFacing: { event: 'menu:viewModeFacing' },
        onMenuViewModeFacingFirstSingle: { event: 'menu:viewModeFacingFirstSingle' },
        onMenuViewRotationCw: { event: 'menu:viewRotationCw' },
        onMenuViewRotationCcw: { event: 'menu:viewRotationCcw' },
        onMenuNavigateBack: { event: 'menu:navigateBack' },
        onMenuNavigateForward: { event: 'menu:navigateForward' },
        onMenuToggleAssistant: { event: 'menu:toggleAssistant' },
        onMenuToggleMaximizePane: { event: 'menu:toggleMaximizePane' },
        onMenuTogglePenTabletMode: { event: 'menu:togglePenTabletMode' },
        onMenuNewWhiteboard: { event: 'menu:newWhiteboard' },
        onMenuFind: { event: 'menu:find' },
        onMenuUndo: { event: 'menu:undo' },
        onMenuRedo: { event: 'menu:redo' },
        onMenuDeletePages: { event: 'menu:deletePages' },
        onMenuExtractPages: { event: 'menu:extractPages' },
        onMenuRotateCw: { event: 'menu:rotateCw' },
        onMenuRotateCcw: { event: 'menu:rotateCcw' },
        onMenuInsertPages: { event: 'menu:insertPages' },
        onMenuOpenRecentFile: { event: 'menu:openRecentFile' },
        onMenuOpenExternalPaths: { event: 'menu:openExternalPaths' },
        onMenuClearRecentFiles: { event: 'menu:clearRecentFiles' },
    },
    documentOpen: {
        openDocumentDirect: 'dialog:openPdfDirect',
        openDocumentDirectBatch: long('dialog:openPdfDirectBatch'),
        cancelOpenDocumentDirectBatch: 'dialog:openPdfDirectBatch:cancel',
        forgetKeptOriginal: 'dialog:keptOriginal:forget',
        onOpenDocumentDirectBatchProgress: { event: 'dialog:openPdfDirectBatch:progress' },
    },
    documentPdf: {
        analyzePdfConformance: long('pdf:analyzeConformance'),
        validatePdfPath: long('pdf:validatePath'),
        printPdfData: 'pdf:printData',
        cancelPdfPrint: 'pdf:print:cancel',
        printPdfPath: 'pdf:printPath',
        onNativePrintDialogOpened: { event: 'pdf:print:native-dialog-opened' },
        onPrintLayoutReport: { event: 'pdf:print:layout-report' },
    },
    documentPicker: {
        openDocumentDialog: 'dialog:openPdf',
        openCombineDialog: 'dialog:openCombine',
        openImageDialog: 'dialog:openImage',
        getPathForFile: DIRECT,
        getPathsForFiles: DIRECT,
        registerFilesForOpen: DIRECT,
        createCombinedPdfWorkingCopyFromFiles: OPTIONAL_DIRECT,
    },
    documentRecentFiles: {
        get: 'recentFiles:get',
        remove: 'recentFiles:remove',
        removeIfMissing: 'recentFiles:removeIfMissing',
        clear: 'recentFiles:clear',
        readingView: 'recentFiles:readingView',
        rememberReadingView: 'recentFiles:rememberReadingView',
    },
    documentWindow: {
        setWindowTitle: 'window:setTitle',
        openExport: 'shell:openExport',
        showItemInFolder: 'shell:showItemInFolder',
        createWhiteboard: 'whiteboard:create',
        createWhiteboardPage: 'whiteboard:createPage',
    },
    documentWorkingCopy: {
        createWorkingCopyFromData: 'working-copy:createFromData',
        createWorkingCopyFromPath: 'working-copy:createFromPath',
        parsePdfAnnotations: long('working-copy:parseAnnotations'),
        restoreDocumentRevision: 'working-copy:restoreRevision',
        retainDocumentRevisions: 'working-copy:retainRevisions',
        cleanupFile: 'file:cleanup',
        pinDocumentRevision: 'working-copy:pinRevision',
        releasePinnedDocumentRevision: 'working-copy:releasePinnedRevision',
    },
    host: {
        getResourceProfile: DIRECT,
        getRasterBudget: 'host:getRasterBudget',
        getMemoryPressure: 'host:getMemoryPressure',
        getEnvironment: 'host:getEnvironment',
        showApplicationMenu: 'host:showApplicationMenu',
        getZenModeState: 'host:getZenModeState',
        setZenMode: 'host:setZenMode',
        restoreNormalWindow: 'host:restoreNormalWindow',
        writeBugReportBundle: 'host:writeBugReportBundle',
        onEnvironmentChange: { event: 'host:environmentChanged' },
        onRasterBudgetChange: { event: 'host:rasterBudgetChanged' },
        onMemoryPressureChange: { event: 'host:memoryPressureChanged' },
        onZenModeChange: { event: 'host:zenModeChanged' },
        onWheelScrollSequenceChange: { event: 'host:wheelScrollSequenceChanged' },
    },
    imageExport: {
        captureCurrentView: { channel: 'pdfExport:region', timeoutMs: 60_000 },
        exportPdfToImages: long('pdfExport:images'),
        exportPdfToMultiPageTiff: long('pdfExport:multipage-tiff'),
        cancelExport: 'pdfExport:cancel',
        onProgress: { event: 'pdfExport:progress', subscription: 'pdfExport:progress:subscribe' },
    },
    ocr: {
        cancel: 'ocr:cancel',
        getLanguages: 'ocr:getLanguages',
        resolveDocumentTextCatalog: long('ocr:resolveDocumentTextCatalog'),
        resolveDocumentTextCatalogWindow: long('ocr:resolveDocumentTextCatalogWindow'),
        resolveDocumentOcrAvailability: long('ocr:resolveDocumentOcrAvailability'),
        resolveDocumentOcrPage: long('ocr:resolveDocumentOcrPage'),
        acknowledgeResultFile: 'ocr:ackResultFile',
        createSearchablePdf: long('ocr:createSearchablePdf'),
        onProgress: { event: 'ocr:progress', subscription: 'ocr:progress:subscribe' },
        onComplete: { event: 'ocr:complete' },
    },
    pageOps: {
        renderTextBoxAppearance: long('page-ops:text-box-appearance'),
        delete: long('page-ops:delete'),
        deleteRanges: long('page-ops:delete-ranges'),
        extract: long('page-ops:extract'),
        reorder: long('page-ops:reorder'),
        move: long('page-ops:move'),
        moveRanges: long('page-ops:move-ranges'),
        insert: long('page-ops:insert'),
        insertFile: long('page-ops:insert-file'),
        rotate: long('page-ops:rotate'),
        crop: long('page-ops:crop'),
        removeCrop: long('page-ops:remove-crop'),
        cancelActive: long('page-ops:cancel-active'),
        getPageGeometry: long('page-ops:get-page-geometry'),
        readOutline: long('page-ops:read-outline'),
    },
    scanCleanup: {
        getSupport: DIRECT,
        preview: long('scan-cleanup:preview'),
        cancelPreview: 'scan-cleanup:preview:cancel',
        onPreviewRaw: { event: 'scan-cleanup:preview:raw' },
        resolvePlacementAnchorCalibration: 'scan-cleanup:placement-anchor-calibration',
        detectAll: 'scan-cleanup:detect-all',
        cancelDetection: 'scan-cleanup:detect-all:cancel',
        getDetectionJobState: 'scan-cleanup:detect-all:get-state',
        subscribeDetectionJob: 'scan-cleanup:detect-all:subscribe',
        start: 'scan-cleanup:start',
        cancel: 'scan-cleanup:job:cancel',
        getJobState: 'scan-cleanup:job:get-state',
        subscribeJob: 'scan-cleanup:job:subscribe',
        reconnectJob: 'scan-cleanup:job:reconnect',
        pruneGeneratedOutputs: 'scan-cleanup:output:prune',
        getPendingCompletedOutputs: 'scan-cleanup:output:pending',
        acknowledgeCompletedOutputs: 'scan-cleanup:output:acknowledge',
        getSettings: 'scan-cleanup:settings:get',
        updateSettings: 'scan-cleanup:settings:update',
        onJobState: { event: 'scan-cleanup:job:state' },
        onDetectionJobState: { event: 'scan-cleanup:detect-all:state' },
        onSettingsChanged: { event: 'scan-cleanup:settings:changed' },
    },
    search: {
        run: long('pdf:search'),
        warmIndex: long('pdf:search:warmIndex'),
        cancel: 'pdf:search:cancel',
        resetCache: 'pdf:search:resetCache',
        onProgress: { event: 'pdf:search:progress', subscription: 'pdf:search:progress:subscribe' },
    },
    settings: {
        get: 'settings:get',
        getRecoveryNotice: 'settings:getRecoveryNotice',
        save: 'settings:save',
        onChanged: { event: 'settings:changed' },
    },
    shell: {
        openExternal: 'shell:openExternal',
    },
    system: {
        getMemoryInfo: DIRECT,
        acquireRendererHeavyWork: long('system:rendererHeavyWork:acquire'),
        releaseRendererHeavyWork: 'system:rendererHeavyWork:release',
        onRendererHeavyWorkReclaim: { event: 'system:rendererHeavyWork:reclaim' },
    },
    updates: {
        getChannel: 'updates:getChannel',
        setChannel: 'updates:setChannel',
        getState: 'updates:getState',
        check: 'updates:check',
        download: 'updates:download',
        install: 'updates:install',
        defer: 'updates:defer',
        skipVersion: 'updates:skipVersion',
        onStatus: { event: 'updates:status' },
    },
    windowTabs: {
        transfer: 'tabs:transfer',
        transferAck: 'tabs:transferAck',
        listTargetWindows: 'tabs:listTargets',
        closeCurrentWindow: 'window:closeCurrent',
        claimPendingExternalOpenPaths: 'app:claimPendingExternalOpenPaths',
        acknowledgePendingExternalOpenPaths: 'app:acknowledgePendingExternalOpenPaths',
        saveWorkspaceCheckpoint: 'workspace:checkpointSave',
        setDocumentDrafts: 'workspace:setDocumentDrafts',
        discardWorkspaceCheckpoint: 'workspace:checkpointDiscard',
        resumeWorkspaceCheckpoint: 'workspace:checkpointResume',
        claimWorkspaceCheckpoint: 'workspace:checkpointClaim',
        acknowledgeWorkspaceCheckpoint: 'workspace:checkpointAcknowledge',
        onIncomingTransfer: { event: 'tabs:incomingTransfer' },
        onWindowAction: { event: 'menu:windowTabsAction' },
        onMenuNewTab: { event: 'menu:newTab' },
        onMenuCloseTab: { event: 'menu:closeTab' },
        onMenuSplitEditor: { event: 'menu:splitEditor' },
    },
});

export type TPlatformFeatureTransports = typeof PLATFORM_FEATURE_TRANSPORTS;
export type TPlatformFeatureKey = keyof TPlatformFeatureTransports;

/** Desktop runs every Scan Cleanup operation. */
export const FULL_SCAN_CLEANUP_SUPPORT = Object.freeze({
    preview: true,
    detection: true,
    calibration: true,
    conversion: true,
});
