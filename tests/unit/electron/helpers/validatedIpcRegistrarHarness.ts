import type { IpcMainInvokeEvent } from 'electron';
import { expect } from 'vitest';
import type { IIpcInvokeSpec, IIpcMainRegistrar, TIpcCodecMap } from '@contracts/ipcMain';
import type { TAnyDefinedPlatformFeature } from '@contracts/platformFeature';
import {
    createChannelSet,
    createValidatedIpcMainRegistrar,
    type IValidatedIpcMainRegistrarOptions,
    type IValidatedIpcMainRegistrar,
} from '@electron/platform-ipc/validatedIpcRegistrar';

type TCapturedIpcHandler = (event: IpcMainInvokeEvent, ...args: unknown[]) => unknown;

interface IValidatedRegistrarCase {
    channel: string;
    validArgs: unknown[];
}

const stagedArtifactFixture = {
    receiptVersion: 1,
    artifactKind: 'pdf',
    path: '/tmp/staged.pdf',
    size: 512,
    sha256: 'a'.repeat(64),
    fileIdentity: {
        platform: 'posix',
        deviceId: '16777234',
        inode: '918273645',
    },
    validations: {
        qpdfCheck: true,
        tailCheck: true,
        semanticCheck: true,
        fsynced: false,
        qpdfResult: {
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [],
        },
        semanticScopeSha256: 'b'.repeat(64),
        changedObjectRefsSha256: 'c'.repeat(64),
    },
    leaseId: 'lease-fixture',
    revision: null,
} as const;

const scanCleanupOwner = {
    ownerId: 'scan-cleanup-owner',
    documentRevision: 'revision-1',
};
const scanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'color',
    readingOrder: 'ltr',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    despeckle: true,
    skipBlankPages: false,
    pageOverrides: {},
};
const schemaArgsExamples: Readonly<Record<string, unknown[]>> = {
    'scan-cleanup:preview:page-facts': [
        {
            ...scanCleanupOwner,
            requestId: 'preview-request-1',
            leaseId: 'heavy-lease-1',
            leaseGeneration: 1,
            sourcePdfPath: '/tmp/source.pdf',
            pageNumber: 1,
            options: scanCleanupOptions,
        },
    ],
    'scan-cleanup:preview:source-plane': [
        {
            ...scanCleanupOwner,
            requestId: 'preview-request-1',
            leaseId: 'heavy-lease-1',
            leaseGeneration: 1,
            inputGeneration: 1,
            sourcePdfPath: '/tmp/source.pdf',
            pageNumber: 1,
            kind: 'exactRaster',
            physicalDpi: 150,
            renderBox: 'cropbox',
        },
    ],
    'scan-cleanup:placement-anchor-calibration': [
        {
            ...scanCleanupOwner,
            sourcePdfPath: '/tmp/source.pdf',
            detectionResultStoreId: 'scan-cleanup-fixture-store',
            options: scanCleanupOptions,
            pageNumber: 1,
        },
    ],
    'scan-cleanup:detect-all': [
        {
            ...scanCleanupOwner,
            sourcePdfPath: '/tmp/source.pdf',
            options: scanCleanupOptions,
        },
    ],
    'scan-cleanup:detect-all:cancel': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:detect-all:get-state': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:detect-all:subscribe': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:start': [
        {
            ...scanCleanupOwner,
            sourcePdfPath: '/tmp/source.pdf',
            options: scanCleanupOptions,
        },
    ],
    'scan-cleanup:job:cancel': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:job:get-state': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:job:subscribe': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:job:reconnect': ['scan-cleanup-fixture', scanCleanupOwner],
    'scan-cleanup:output:prune': [],
    'scan-cleanup:output:pending': [],
    'scan-cleanup:output:acknowledge': [[]],
    'scan-cleanup:settings:get': [{}],
    'scan-cleanup:settings:update': [{ settingsPatch: { preserveOriginalQuality: true } }],
    'dialog:openPdfDirect': ['/tmp/fixture.pdf'],
    'dialog:openPdfDirectBatch': [['/tmp/fixture.pdf']],
    'dialog:openPdfDirectBatch:cancel': ['open-request-1'],
    'dialog:keptOriginal:forget': ['/tmp/fixture.pdf'],
    'working-copy:createFromData': ['fixture.pdf', new Uint8Array([1])],
    'working-copy:createFromPath': ['/tmp/fixture.pdf'],
    'working-copy:parseAnnotations': ['/tmp/fixture.pdf', { expectedDocumentRevisionToken: 'drt1:fixture' }],
    'working-copy:restoreRevision': ['/tmp/fixture.pdf', '1'],
    'working-copy:retainRevisions': ['/tmp/fixture.pdf', ['1']],
    'working-copy:pinRevision': ['/tmp/fixture.pdf', '1'],
    'working-copy:releasePinnedRevision': ['/tmp/pinned-revisions/fixture.pdf'],
    'file:cleanup': ['/tmp/fixture.pdf'],
    'file:read': ['/tmp/fixture.pdf'],
    'pdf:pageLabels:read': ['/tmp/fixture.pdf'],
    'pdf:openingPage:read': ['/tmp/fixture.pdf'],
    'file:stat': ['/tmp/fixture.pdf'],
    'file:readRange': ['/tmp/fixture.pdf', 0, 1],
    'pdf:openingGeometry': ['/tmp/fixture.pdf'],
    'pdf:nativePageSizes': [
        '/tmp/fixture.pdf',
        {
            mode: 'exact',
            expectedDocumentRevisionToken: 'drt1:fixture',
        },
    ],
    'pdf:pageDisplayList': [
        '/tmp/fixture.pdf',
        {
            expectedDocumentRevisionToken: 'drt1:fixture',
            pageNumber: 1,
        },
    ],
    'pdf:pageImage': [
        '/tmp/fixture.pdf',
        {
            expectedDocumentRevisionToken: 'drt1:fixture',
            request: {
                pageNumber: 1,
                resource: 'Im0',
                width: 4,
                height: 4,
            },
        },
    ],
    'file:readText': ['/tmp/fixture.pdf'],
    'pdf:viewerData': ['/tmp/fixture.pdf', { expectedDocumentRevisionToken: 'drt1:fixture', query: { kind: 'document' } }],
    'document:revision:get': ['/tmp/fixture.pdf'],
    'dialog:savePdfDialog': ['fixture.pdf'],
    'dialog:savePdfAs': ['/tmp/fixture.pdf', {}],
    'dialog:saveDocxAs': ['/tmp/fixture.docx'],
    'pdf:analyzeConformance': ['/tmp/fixture.pdf'],
    'pdf:validatePath': ['/tmp/fixture.pdf'],
    'pdf:printData': [new Uint8Array([1])],
    'pdf:print:cancel': ['print-request-1'],
    'pdf:printPath': ['/tmp/fixture.pdf'],
    'recentFiles:remove': ['/tmp/fixture.pdf'],
    'recentFiles:removeIfMissing': ['/tmp/fixture.pdf'],
    'recentFiles:readingView': ['/tmp/fixture.pdf'],
    'recentFiles:rememberReadingView': [
        '/tmp/fixture.pdf',
        {
            currentPage: 2,
            pageCount: 3,
            zoom: 1.5,
            zoomMode: 'custom',
            viewMode: 'single',
            continuousScroll: true,
            viewRotation: 0,
        },
    ],
    'window:setTitle': ['fixture.pdf'],
    'shell:openExport': ['/tmp/fixture.docx'],
    'shell:showItemInFolder': ['/tmp/fixture.pdf'],
    'menu:setDocumentState': [true],
    'menu:setTabCount': [1],
    'file:write': ['/tmp/fixture.pdf', new Uint8Array([1])],
    'file:replaceWorkingCopyFromPath': ['/tmp/source.pdf', '/tmp/target.pdf'],
    'file:saveStructured': ['/tmp/fixture.pdf'],
    'file:createManagedHandle': ['/tmp/fixture.pdf'],
    'file:releaseManagedHandle': ['lease-fixture'],
    'file:repairPdf': ['/tmp/fixture.pdf'],
    'file:optimizePdfForInteraction': ['/tmp/fixture.pdf'],
    'file:optimizePdfAsCopy': ['/tmp/fixture.pdf', { preset: 'balancedScanned' }],
    'file:inspectPdfForOptimization': ['/tmp/fixture.pdf', { expectedDocumentRevisionToken: 'drt1:fixture' }],
    'file:prepareOptimizedPdfCandidate': [
        '/tmp/fixture.pdf',
        {
            preset: 'custom',
            settings: {
                mode: 'lossy',
                maxDpi: 200,
                jpegQuality: 80,
                colorMode: 'grayscale',
                scope: 'embeddedImagesOnly',
                stripThumbnails: true,
            },
        },
        'optimize-request-1',
        { expectedDocumentRevisionToken: 'drt1:fixture' },
    ],
    'file:saveOptimizedPdfCandidate': ['/tmp/fixture.pdf', 'candidate-fixture', { expectedDocumentRevisionToken: 'drt1:fixture' }],
    'file:discardOptimizedPdfCandidate': ['candidate-fixture'],
    'file:cancelPdfOptimize': ['optimize-request-1'],
    'file:renderOptimizedPdfPreviewPair': ['/tmp/fixture.pdf', 'candidate-fixture', 1],
    'file:capturePdfOptimizeDraftSample': ['/tmp/fixture.pdf', 1, 'draft-request-1', 'drt1:fixture'],
    'file:cancelPdfOptimizeDraftSample': ['draft-request-1'],
    'file:applyPdfNativeMutationsToWorkingCopy': [
        '/tmp/fixture.pdf',
        {
            updates: [
                {
                    objectNumber: 1,
                    generationNumber: 0,
                    text: 'note',
                },
            ],
        },
        'D:20240101000000Z',
        { expectedDocumentRevisionToken: 'drt1:fixture' },
    ],
    'file:commitStagedPdfNativeMutations': ['/tmp/fixture.pdf', stagedArtifactFixture],
    'file:cloneStagedPdfNativeMutationToWorkingCopy': [stagedArtifactFixture],
    'file:replaceWorkingCopyFromStagedPdfNativeMutation': [
        '/tmp/fixture.pdf',
        stagedArtifactFixture,
        { expectedDocumentRevisionToken: 'drt1:fixture' },
    ],
    'page-ops:delete': [
        '/tmp/fixture.pdf',
        [1],
        1,
        {
            expectedDocumentRevisionToken: 'drt1:fixture',
            metadataSnapshot: {
                pageLabels: ['1'],
                bookmarks: [],
                untitledBookmarkLabel: 'Untitled',
            },
        },
    ],
    'page-ops:delete-ranges': [
        '/tmp/fixture.pdf',
        [
            {
                startPage: 1,
                endPage: 1,
            },
        ],
        2,
        undefined,
    ],
    'page-ops:extract': ['/tmp/fixture.pdf', [1]],
    'page-ops:reorder': ['/tmp/fixture.pdf', [1], undefined],
    'page-ops:move': ['/tmp/fixture.pdf', 1, 1, 0, 1, undefined],
    'page-ops:move-ranges': [
        '/tmp/fixture.pdf',
        [
            {
                startPage: 1,
                endPage: 1,
            },
        ],
        0,
        1,
        undefined,
    ],
    'page-ops:insert': ['/tmp/fixture.pdf', 1, 1, undefined],
    'page-ops:insert-file': ['/tmp/fixture.pdf', 1, 1, ['/tmp/source.pdf'], 'page-ops-fixture', undefined],
    'page-ops:rotate': ['/tmp/fixture.pdf', [1], 1, 90, undefined],
    'page-ops:crop': [
        '/tmp/fixture.pdf',
        [1],
        1,
        {
            top: 0,
            bottom: 0,
            left: 0,
            right: 0,
        },
        undefined,
    ],
    'page-ops:remove-crop': ['/tmp/fixture.pdf', [1], 1, undefined],
    'page-ops:cancel-active': ['/tmp/fixture.pdf'],
    'page-ops:get-page-geometry': ['/tmp/fixture.pdf', 1],
    'page-ops:read-outline': ['/tmp/fixture.pdf'],
    'page-ops:text-box-appearance': [
        '/tmp/fixture.pdf',
        {
            page: {
                view: [0, 0, 600, 800],
                rotation: 0,
                userUnit: 1,
            },
            textBoxes: [
                {
                    textBox: {
                        pageIndex: 0,
                        stableKey: 'text-box-fixture',
                        text: 'Text box',
                        rect: [100, 600, 400, 640],
                        rotation: 0,
                        fontSize: 12,
                        color: [0, 0, 0],
                    },
                },
            ],
        },
    ],
    'pdf:search': [
        {
            pdfPath: '/tmp/search.pdf',
            query: 'needle',
        },
    ],
    'pdfExport:images': ['/tmp/fixture.pdf', undefined, 'image-export-fixture', 'pdf'],
    'pdfExport:multipage-tiff': ['/tmp/fixture.pdf', undefined, 'image-export-fixture', 'pdf'],
    'pdfExport:cancel': ['image-export-fixture'],
    'pdfExport:region': [
        {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
            viewportWidth: 100,
            viewportHeight: 100,
            pixelRatio: 1,
        },
    ],
    'pdf:search:warmIndex': [{ pdfPath: '/tmp/search.pdf' }],
    'pdf:search:cancel': ['search-fixture'],
    'tabs:transfer': [
        {
            target: {
                kind: 'window',
                windowId: 2,
            },
            tab: {
                fileName: 'sample.pdf',
                originalPath: '/tmp/sample.pdf',
                isDirty: false,
                isDjvu: false,
            },
            payload: {
                kind: 'pdfSnapshot',
                fileName: 'sample.pdf',
                originalPath: '/tmp/sample.pdf',
                snapshotPath: '/tmp/snapshot.pdf',
                isDirty: false,
            },
        },
    ],
    'tabs:transferAck': [
        {
            transferId: 'transfer-1',
            success: true,
        },
    ],
    'app:acknowledgePendingExternalOpenPaths': [['/tmp/sample.pdf']],
    'workspace:checkpointSave': [
        {
            version: 1,
            capturedAt: 1,
            activePaneId: null,
            activeTabId: null,
            layout: null,
            panes: [],
            tabs: [],
        },
    ],
    'workspace:checkpointResume': ['7'],
    'workspace:setDocumentDrafts': [
        {
            artifactId: 'drafts-fixture',
            documentInstanceId: 'document-fixture',
            workingCopyRef: '/tmp/document.pdf',
            workingByteRevision: '1',
            annotationMutationGeneration: 1,
        },
    ],
    'host:setZenMode': [true],
    'host:writeBugReportBundle': [
        {
            reportJson: '{}',
        },
    ],
    'agent:setMcpIntegrationEnabled': [true],
    'agent:interruptAssistant': [
        {
            instanceId: 'codex',
            scope: {
                kind: 'document',
                key: 'document:a',
                title: 'a.pdf',
            },
        },
    ],
    'agent:resetAssistantChat': [
        {
            instanceId: 'codex',
            scope: {
                kind: 'document',
                key: 'document:a',
                title: 'a.pdf',
            },
        },
    ],
    'agent:disposeAssistantTab': [{ tabId: 'tab-1' }],
    'agent:saveAssistantInstances': [[]],
    'agent:sendAssistantMessage': [
        {
            text: 'fixture message',
            scope: {
                kind: 'document',
                key: 'document:a',
                title: 'a.pdf',
            },
            selection: {
                instanceId: 'codex',
                model: 'gpt-5.4',
                effort: 'high',
                speedMode: 'standard',
            },
        },
    ],
    'agent:submitWorkspaceSnapshot': [
        {
            requestId: 'snapshot-1',
            ok: false,
            error: 'Snapshot unavailable',
        },
    ],
    'agent:submitCommandResponse': [
        {
            requestId: 'command-1',
            ok: true,
            result: {},
        },
    ],
    'ocr:cancel': ['ocr-cancel-1'],
    'ocr:resolveDocumentTextCatalog': ['/tmp/ocr-fixture.pdf', 'drt1:ocr-fixture'],
    'ocr:resolveDocumentTextCatalogWindow': ['/tmp/ocr-fixture.pdf', 'drt1:ocr-fixture', 1, 1],
    'ocr:resolveDocumentOcrAvailability': ['/tmp/ocr-fixture.pdf', 'drt1:ocr-fixture'],
    'ocr:resolveDocumentOcrPage': ['/tmp/ocr-fixture.pdf', 'drt1:ocr-fixture', 1],
    'ocr:ackResultFile': ['ocr-ack-1'],
    'djvu:open:start': ['/tmp/sample.djvu', 'djvu-open-1'],
    'djvu:releaseViewingPath': ['/tmp/sample.djvu'],
    'djvu:convert:start': ['/tmp/sample.djvu', '/tmp/sample.pdf', { requestId: 'djvu-convert-1' }],
    'djvu:printDjvuPath': [
        '/tmp/sample.djvu',
        {
            viewMode: 'single',
            orientation: 'auto',
        },
    ],
    'djvu:cancel': ['djvu-job-1'],
    'djvu:job:getState': ['djvu-job-1'],
    'djvu:cancelPagePreview': ['djvu-preview-1'],
    'djvu:text:search': [
        '/tmp/sample.djvu',
        'needle',
        {
            requestId: 'djvu-search-1',
            pageCount: 1,
        },
    ],
    'djvu:text:cancel': ['djvu-search-1'],
    'djvu:getInfo': ['/tmp/sample.djvu'],
    'djvu:getPageSourceInfo': ['/tmp/sample.djvu', 1],
    'djvu:getPageSizes': ['/tmp/sample.djvu'],
    'djvu:getPageText': ['/tmp/sample.djvu', 1],
    'djvu:getOutline': ['/tmp/sample.djvu'],
    'djvu:renderPagePreview': ['/tmp/sample.djvu', 1],
    'djvu:estimateSizes': ['/tmp/sample.djvu'],
    'djvu:cleanupTemp': ['/tmp/sample.djvu'],
    'ocr:createSearchablePdf': [
        '/tmp/ocr-fixture.pdf',
        [
            {
                pageNumber: 1,
                languages: ['eng'],
            },
        ],
        'ocr-start-1',
    ],
    'settings:save': [{ theme: 'dark' }],
    'shell:openExternal': ['https://example.test/'],
    'system:rendererHeavyWork:acquire': [{ cycleId: 'cycle-fixture-1', workload: 'scan-cleanup-preview' }],
    'system:rendererHeavyWork:release': [{ cycleId: 'cycle-fixture-1', leaseId: 'rhw-7-1', retainDjvuDecoder: false }],
    'updates:setChannel': ['nightly'],
    'updates:skipVersion': ['1.2.3'],
};

export function createFeatureRegistrarCases(feature: TAnyDefinedPlatformFeature): IValidatedRegistrarCase[] {
    const methodCases = Object.values(feature.methods).flatMap((spec) => {
        if (spec.kind === 'sync' || 'local' in spec) {
            return [];
        }
        const validArgs = schemaArgsExamples[spec.channel] ?? [];
        return [
            {
                channel: spec.channel,
                validArgs,
            },
        ];
    });
    const subscriptionCases = Object.values(feature.events).flatMap((spec) =>
        spec.subscription
            ? [
                  {
                      channel: spec.subscription.channel,
                      validArgs: [],
                  },
              ]
            : [],
    );
    return [...methodCases, ...subscriptionCases];
}

export function createValidatedRegistrarHarness<TMap extends { [TChannel in keyof TMap]: IIpcInvokeSpec }, TService>(options: {
    channels: Record<string, string>;
    codecs: TIpcCodecMap<TMap>;
    register: (registrar: IValidatedIpcMainRegistrar<TMap, IpcMainInvokeEvent>, service: TService) => void;
    service: TService;
}) {
    const handlers = new Map<string, TCapturedIpcHandler>();
    const nativeRegistrar: IIpcMainRegistrar<never, IpcMainInvokeEvent> = {
        handle: ((channel: string, handler: TCapturedIpcHandler) => {
            handlers.set(channel, handler);
        }) as IIpcMainRegistrar<never, IpcMainInvokeEvent>['handle'],
    };
    const allowedChannels = createChannelSet(options.channels);
    const registrarOptions: IValidatedIpcMainRegistrarOptions = {
        allowedChannels,
        codecs: options.codecs,
    };
    const registrar = createValidatedIpcMainRegistrar<TMap>(nativeRegistrar, registrarOptions);
    options.register(registrar, options.service);
    return handlers;
}

export function getCapturedIpcHandler(handlers: ReadonlyMap<string, TCapturedIpcHandler>, channel: string) {
    const handler = handlers.get(channel);
    if (handler === undefined) {
        throw new Error(`Expected a registered IPC handler for ${channel}`);
    }
    return handler;
}

export function createHarnessEvent(senderId = 7) {
    return {
        sender: { id: senderId },
        senderFrame: { frameTreeNodeId: 1, processId: 100, routingId: senderId },
    } as unknown as IpcMainInvokeEvent;
}

export async function assertValidatedRegistrarCases(options: {
    cases: readonly IValidatedRegistrarCase[];
    channels: Record<string, string>;
    handlers: ReadonlyMap<string, TCapturedIpcHandler>;
    setTrusted: (trusted: boolean) => void;
}) {
    const expectedChannels = [...new Set(Object.values(options.channels))].sort();
    expect([...options.handlers.keys()].sort()).toEqual(expectedChannels);
    expect(options.cases.map((testCase) => testCase.channel).sort()).toEqual(expectedChannels);

    for (const testCase of options.cases) {
        const handler = getCapturedIpcHandler(options.handlers, testCase.channel);
        options.setTrusted(true);
        await expect(handler(createHarnessEvent(), ...testCase.validArgs)).resolves.not.toThrow();

        for (let index = 0; index < testCase.validArgs.length; index += 1) {
            const malformedArgs = [...testCase.validArgs];
            malformedArgs[index] = Symbol('malformed');
            await expect(handler(createHarnessEvent(), ...malformedArgs)).rejects.toThrow(`Invalid IPC arguments for ${testCase.channel}`);
        }
        await expect(handler(createHarnessEvent(), ...testCase.validArgs, Symbol('extra'))).rejects.toThrow(
            `Invalid IPC arguments for ${testCase.channel}`,
        );

        options.setTrusted(false);
        await expect(handler(createHarnessEvent(), ...testCase.validArgs)).rejects.toThrow('IPC sender is not trusted');
    }
}
