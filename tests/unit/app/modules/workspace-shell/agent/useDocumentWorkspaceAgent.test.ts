import type {IPdfBookmarkEntry} from '@contracts/pdfBookmarkEntry';
import {createAgentOptions} from '@tests/unit/app/modules/workspace-shell/agent/createAgentOptions';
import {ref, shallowRef} from 'vue';
import {cast} from '@tests/helpers/cast';
import {annotationIdForSummary} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationSummaryIdentity';
import {useBookmarkState} from '@app/modules/pdf-viewer/runtime/composables/pdf/useBookmarkState';
import {useMetadataSession} from '@app/modules/workspace-shell/composables/useMetadataSession';
import {describe, expect, it, vi} from 'vitest';
import {requireDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import type {IDocumentRevisionInfo} from '@contracts/documentRevision';
import {PAGE_LABEL_MAX_NATIVE_START_NUMBER, type IPdfPageLabelRange} from '@contracts/pdfPageLabels';
import type {TPdfViewMode} from '@contracts/shared';
import {createRangePageSelection, requirePageIndex} from '@contracts/pageNumbers';
import {requireEpochMs} from '@contracts/timestamps';
import {isRecord} from '@contracts/runtimeGuards';
import {AGENT_CAPABILITY_TEMPLATES} from '@electron/features/agent/mcp/agentCapabilityTemplates';
import {validateJsonObjectAgainstSchema} from '@electron/features/agent/mcp/mcpToolDefinitions';
import type {IAnnotationCommentSummary, TAnnotationTool} from '@app/types/annotations';
import type {IAnnotationNoteWindowViewModel} from '@app/types/annotationNoteWindow';
import type {IWorkspacePdfViewerAgentPort} from '@app/modules/workspace-shell/types/workspaceOrchestration.types';
import {
    DOCUMENT_WORKSPACE_AGENT_ACTION_IDS,
    DOCUMENT_WORKSPACE_AGENT_ALIAS_ACTION_IDS,
    DOCUMENT_WORKSPACE_AGENT_PRIMARY_ACTION_IDS,
    createDocumentWorkspaceAgent,
} from '@app/modules/workspace-shell/agent/useDocumentWorkspaceAgent';
import {createDefaultWorkspaceViewerCapabilities} from '@app/types/workspaceExpose';
import {createPageLabelModel} from '@app/modules/document-viewer/pageLabels';
import {requireDocumentInstanceId} from '@contracts/documentInstanceId';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';

interface IAgentViewerPortFixture extends IWorkspacePdfViewerAgentPort {
    updateTextMarkupAnnotationColor?: (comment: IAnnotationCommentSummary, color: string) => boolean;
}

function createAgentViewerPort(overrides: Partial<IAgentViewerPortFixture> = {}): IAgentViewerPortFixture {
    const port = {
        getViewerContainer: () => null,
        moveAnnotationMarker: vi.fn(() => true),
        updateAnnotationComment: vi.fn(() => true),
        registerAnnotationHistoryCommand: vi.fn(),
        createTextMarkupFromText: vi.fn(async (options: Parameters<IWorkspacePdfViewerAgentPort['createTextMarkupFromText']>[0]) => ({
            created: false,
            pageNumber: options.pageNumber,
            requestedText: options.text,
            matchedText: null,
            occurrence: options.occurrence ?? 1,
            subtype: 'Highlight' as const,
        })),
        createPointNoteAnnotation: vi.fn(async (options: Parameters<IWorkspacePdfViewerAgentPort['createPointNoteAnnotation']>[0]) => ({
            created: false,
            pageNumber: options.pageNumber,
            pageX: options.pageX,
            pageY: options.pageY,
        })),
        createShapeAnnotation: vi.fn(async (options: Parameters<IWorkspacePdfViewerAgentPort['createShapeAnnotation']>[0]) => ({
            created: false,
            pageNumber: options.pageNumber,
            shape: null,
        })),
        ...overrides,
    } satisfies IAgentViewerPortFixture;

    return port;
}

const COMMAND_ONLY_CAPABILITY_IDS = new Set([
    'workspace.snapshot',
    'document.open_documents',
    'document.readiness',
    'document.inspect_text',
    'document.search',
    'document.read_pages',
    'annotation.list',
    'annotation.list_notes',
    'view.activate_tab',
    'view.go_to_page',
]);

function sortIds(ids: readonly string[]) {
    return [...ids].sort((left, right) => left.localeCompare(right));
}

function createBookmark(title: string, items: IPdfBookmarkEntry[] = []): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: null,
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items,
    };
}

function createAnnotationComment(overrides: Partial<IAnnotationCommentSummary> = {}): IAnnotationCommentSummary {
    return {
        id: 'annotation-1',
        stableKey: 'ann:0:annotation-stable-1',
        pageIndex: 0,
        pageNumber: 1,
        text: '',
        kindLabel: 'Highlight',
        subtype: 'Highlight',
        author: null,
        modifiedAt: null,
        color: '#ffff00',
        uid: null,
        annotationId: 'annotation-1',
        source: 'pdf',
        hasNote: false,
        ...overrides,
    };
}

function createDocumentIdentity(token = 'revision-1', contentRevision = 1): IDocumentRevisionInfo {
    return {
        version: 1,
        token: requireDocumentRevisionToken(token),
        documentRef: requireDocumentRef('/tmp/document.pdf'),
        authority: 'browser-document-store',
        contentRevision,
        mintedAt: requireEpochMs(contentRevision),
    };
}

describe('createDocumentWorkspaceAgent', () => {
    it('uses a nested bookmark read depth to style the same outline level', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Parent', [createBookmark('Child', [createBookmark('Grandchild')])]),
            createBookmark('Other root'),
        ]);
        const options = createAgentOptions({bookmarkItems});
        options.handleBookmarksChange = ({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        };
        const agent = createDocumentWorkspaceAgent(options);
        const read = await agent.runAgentAction('bookmarks.read');
        const roots = read.bookmarks as Array<{depth: number}>;

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                depth: roots[0]?.depth,
                bold: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            targetCount: 2,
            changedCount: 2,
        });
        expect(bookmarkItems.value.map((entry) => entry.bold)).toEqual([true, true]);
        expect(bookmarkItems.value[0]?.items[0]?.bold).toBe(false);
        expect(bookmarkItems.value[0]?.items[0]?.items[0]?.bold).toBe(false);
    });

    it('executes schema-validated query aliases and gives text precedence when both are supplied', async () => {
        const template = AGENT_CAPABILITY_TEMPLATES.find((candidate) => candidate.id === 'annotation.create_text_markup');
        if (!template) {
            throw new Error('annotation.create_text_markup template is missing');
        }
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                pdfViewerRef: ref(
                    createAgentViewerPort({
                        createTextMarkupFromText: async (options) => ({
                            created: true,
                            pageNumber: options.pageNumber,
                            requestedText: options.text,
                            matchedText: options.text,
                            occurrence: options.occurrence ?? 1,
                            subtype: 'Highlight',
                        }),
                    }),
                ),
            }),
        );
        for (const input of [
            {query: 'Alias heading'},
            {
                text: 'Primary heading',
                query: 'Ignored alias heading',
            },
        ]) {
            const validated = validateJsonObjectAgainstSchema(template.id, input, template.inputSchema);
            if (!isRecord(validated)) {
                throw new Error('Expected validated text markup input to be an object');
            }
            await expect(agent.runAgentAction(template.id, validated)).resolves.toMatchObject({
                ok: true,
                created: true,
                requestedText: input.text ?? input.query,
                matchedText: input.text ?? input.query,
            });
        }
    });

    it('executes schema-validated tool aliases and gives shape precedence when both are supplied', async () => {
        const template = AGENT_CAPABILITY_TEMPLATES.find((candidate) => candidate.id === 'annotation.create_shape');
        if (!template) {
            throw new Error('annotation.create_shape template is missing');
        }
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                pdfViewerRef: ref(
                    createAgentViewerPort({
                        createShapeAnnotation: async (options) => ({
                            created: true,
                            pageNumber: options.pageNumber,
                            shape: createAnnotationComment({
                                subtype: options.tool,
                                kindLabel: options.tool,
                            }),
                        }),
                    }),
                ),
            }),
        );
        for (const selectors of [
            {tool: 'rectangle'},
            {
                shape: 'circle',
                tool: 'rectangle',
            },
        ]) {
            const input = {
                ...selectors,
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.4,
            };
            const validated = validateJsonObjectAgainstSchema(template.id, input, template.inputSchema);
            if (!isRecord(validated)) {
                throw new Error('Expected validated shape input to be an object');
            }
            await expect(agent.runAgentAction(template.id, validated)).resolves.toMatchObject({
                ok: true,
                created: true,
                shape: {subtype: selectors.shape ?? selectors.tool},
            });
        }
    });

    it.each([
        ['annotation.open_note', {}],
        ['annotation.focus', {}],
        ['annotation.delete', {}],
        ['annotation.update_note', {text: ''}],
        ['annotation.update_text_markup_color', {color: '#ffd54f'}],
    ])('requires a non-blank annotation reference before previewing %s', async (id, extra) => {
        const agent = createDocumentWorkspaceAgent(createAgentOptions());
        for (const ref of [
            {},
            {stableKey: ''},
            {
                stableKey: ' \t\n',
                annotationId: '\u00a0',
                id: '\u2003\ufeff',
            },
        ]) {
            await expect(
                agent.runAgentAction(
                    id,
                    {
                        ...ref,
                        ...extra,
                    },
                    {dryRun: true},
                ),
            ).rejects.toThrow(/requires at least one non-blank/u);
        }
    });

    it.each(['stableKey', 'annotationId', 'id'] as const)('resolves a padded %s in annotation navigation and note updates', async (key) => {
        const comment = createAnnotationComment({
            text: 'Original note',
            hasNote: true,
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationComments: ref([comment]),
                pdfViewerRef: ref(createAgentViewerPort()),
            }),
        );
        const input = {
            stableKey: ' ',
            annotationId: '',
            id: '\t',
            [key]: ` ${comment[key]} `,
        };
        for (const action of ['annotation.open_note', 'annotation.focus']) {
            await expect(agent.runAgentAction(action, input)).resolves.toMatchObject({
                ok: true,
                comment: {stableKey: comment.stableKey},
            });
        }
        await expect(
            agent.runAgentAction('annotation.update_note', {
                ...input,
                text: '',
            }),
        ).resolves.toMatchObject({
            updated: true,
            comment: {
                stableKey: comment.stableKey,
                text: '',
            },
        });
    });

    it('keeps annotation existence checks in the renderer after reference validation', async () => {
        const agent = createDocumentWorkspaceAgent(createAgentOptions());
        await expect(agent.runAgentAction('annotation.open_note', {stableKey: 'missing-annotation'})).rejects.toThrow(
            'Annotation comment was not found.',
        );
    });

    it('keeps explicit note placement actions armed across repeated calls', async () => {
        const annotationTool = ref<TAnnotationTool>('select');
        const handleQuickNoteAction = vi.fn(async () => {
            annotationTool.value = annotationTool.value === 'note' ? 'select' : 'note';
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationTool,
                handleQuickNoteAction,
            }),
        );

        await agent.runAgentAction('annotation.create_note', {});
        expect(annotationTool.value).toBe('note');
        await agent.runAgentAction('annotation.start_note_placement', {});
        expect(annotationTool.value).toBe('note');
        expect(handleQuickNoteAction).toHaveBeenCalledTimes(1);
    });

    it.each([
        {
            style: 'A',
            startNumber: 1_000_000_000,
            admitted: 104,
        },
        {
            style: 'r',
            startNumber: 10_000,
            admitted: 3999,
        },
        {
            style: 'D',
            startNumber: 7.8,
            admitted: 7,
        },
        {
            style: 'D',
            startNumber: PAGE_LABEL_MAX_NATIVE_START_NUMBER,
            admitted: PAGE_LABEL_MAX_NATIVE_START_NUMBER,
        },
        {
            style: 'D',
            startNumber: PAGE_LABEL_MAX_NATIVE_START_NUMBER + 1,
            admitted: PAGE_LABEL_MAX_NATIVE_START_NUMBER,
        },
        {
            style: 'D',
            startNumber: 1e21,
            admitted: PAGE_LABEL_MAX_NATIVE_START_NUMBER,
        },
    ])('admits the same numbering through apply_range and apply_plan: $style $startNumber', async ({style, startNumber, admitted}) => {
        const options = createAgentOptions();
        const agent = createDocumentWorkspaceAgent(options);
        const input = {
            startPage: 1,
            endPage: 1,
            style,
            startNumber,
        };
        await agent.runAgentAction('page_labels.apply_range', input);
        const applied = options.pageLabelRanges.value.map((range) => ({...range}));
        expect(applied[0]?.startNumber).toBe(admitted);
        await agent.runAgentAction('page_labels.apply_plan', {segments: [input]});
        expect(options.pageLabelRanges.value).toEqual(applied);
    });

    it.each(['page_labels.apply_range', 'page_labels.apply_plan', 'page_labels.set_ranges'])(
        'keeps an explicit null style as a literal label through %s',
        async (actionId) => {
            const options = createAgentOptions();
            const agent = createDocumentWorkspaceAgent(options);
            const range = {
                startPage: 1,
                endPage: 1,
                style: null,
                prefix: 'Cover',
            };
            await agent.runAgentAction(
                actionId,
                actionId === 'page_labels.apply_range'
                    ? range
                    : actionId === 'page_labels.apply_plan'
                      ? {segments: [range]}
                      : {ranges: [range]},
            );

            expect(options.pageLabelRanges.value[0]).toMatchObject({
                startPage: 1,
                style: null,
                prefix: 'Cover',
            });
        },
    );

    it('keeps primary renderer action handlers aligned with advertised capabilities', () => {
        const advertisedRendererActionIds = AGENT_CAPABILITY_TEMPLATES.map((template) => template.id).filter(
            (id) => !COMMAND_ONLY_CAPABILITY_IDS.has(id),
        );

        expect(sortIds(DOCUMENT_WORKSPACE_AGENT_PRIMARY_ACTION_IDS)).toEqual(sortIds(advertisedRendererActionIds));
    });

    it('keeps compatibility aliases separate from public primary capability ids', () => {
        const primaryIds = new Set<string>(DOCUMENT_WORKSPACE_AGENT_PRIMARY_ACTION_IDS);

        expect(new Set(DOCUMENT_WORKSPACE_AGENT_ACTION_IDS).size).toBe(DOCUMENT_WORKSPACE_AGENT_ACTION_IDS.length);
        expect(DOCUMENT_WORKSPACE_AGENT_ALIAS_ACTION_IDS.every((id) => !primaryIds.has(id))).toBe(true);
    });

    it('validates action id and required input before reporting a dry-run would run', async () => {
        const showSidebar = ref(false);
        const sidebarTab = ref<'annotations' | 'bookmarks' | 'thumbnails' | 'search'>('annotations');
        const before = [createBookmark('Parent', [createBookmark('Child')])];
        const bookmarkItems = ref<IPdfBookmarkEntry[]>(before);
        const bookmarksDirty = ref(false);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                showSidebar,
                sidebarTab,
                bookmarkItems,
                bookmarksDirty,
                handleBookmarksChange: ({bookmarks, dirty}) => {
                    bookmarkItems.value = bookmarks;
                    bookmarksDirty.value = dirty;
                },
            }),
        );

        await expect(agent.runAgentAction('missing.action', {}, {dryRun: true})).rejects.toThrow(
            'Unsupported EVB agent action: missing.action',
        );
        await expect(agent.runAgentAction('ui.open_sidebar_tab', {tab: 'layers'}, {dryRun: true})).rejects.toThrow(
            'ui.open_sidebar_tab requires input.tab',
        );
        await expect(agent.runAgentAction('view.set_mode', {mode: 'scroll'}, {dryRun: true})).rejects.toThrow(
            'view.set_mode requires input.mode',
        );
        await expect(agent.runAgentAction('annotation.create_note_at_point', {}, {dryRun: true})).rejects.toThrow(
            'annotation.create_note_at_point requires input.pageX and input.pageY',
        );
        await expect(agent.runAgentAction('page_labels.apply_range', {}, {dryRun: true})).rejects.toThrow(
            'page_labels.apply_range requires a valid one-based page number',
        );
        await expect(agent.runAgentAction('bookmarks.add_batch', {}, {dryRun: true})).rejects.toThrow(
            'bookmarks.add_batch requires input.bookmarks or input.items',
        );
        await expect(agent.runAgentAction('bookmarks.delete_batch', {}, {dryRun: true})).rejects.toThrow(
            'bookmarks.delete_batch requires input.paths, input.items with path, or input.path',
        );

        await expect(agent.runAgentAction('ui.open_sidebar_tab', {tab: 'bookmarks'}, {dryRun: true})).resolves.toMatchObject({
            ok: true,
            actionId: 'ui.open_sidebar_tab',
            dryRun: true,
            wouldRun: true,
        });
        expect(showSidebar.value).toBe(false);
        expect(sidebarTab.value).toBe('annotations');

        for (const [id, input] of [
            ['bookmarks.set_tree', {bookmarks: []}],
            ['bookmarks.apply_plan', {entries: []}],
            [
                'bookmarks.update',
                {
                    path: [0],
                    children: [],
                },
            ],
        ] as const) {
            await expect(agent.runAgentAction(id, input, {dryRun: true})).resolves.toMatchObject({
                ok: true,
                actionId: id,
                dryRun: true,
                wouldRun: true,
            });
            expect(bookmarkItems.value).toEqual(before);
            expect(bookmarksDirty.value).toBe(false);
        }

        await agent.runAgentAction('bookmarks.set_tree', {bookmarks: []});
        expect(bookmarkItems.value).toEqual([]);
        expect(bookmarksDirty.value).toBe(true);
    });

    it('does not create phantom view state when the active viewer lacks a capability', async () => {
        const continuousScroll = ref(false);
        const viewMode = ref<TPdfViewMode>('single');
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                continuousScroll,
                viewMode,
                viewerCapabilities: ref(createDefaultWorkspaceViewerCapabilities()),
            }),
        );

        await expect(agent.runAgentAction('view.toggle_continuous_scroll')).resolves.toMatchObject({
            ok: false,
            unsupported: true,
            capability: 'continuousScroll',
        });
        await expect(agent.runAgentAction('view.set_mode', {mode: 'facing'})).resolves.toMatchObject({
            ok: false,
            unsupported: true,
            capability: 'viewMode',
        });
        expect(continuousScroll.value).toBe(false);
        expect(viewMode.value).toBe('single');
    });

    it('aborts action execution when the command signal is already aborted', async () => {
        const abortController = new AbortController();
        abortController.abort();
        const assertCurrentDocument = vi.fn();
        const agent = createDocumentWorkspaceAgent(createAgentOptions());

        await expect(
            agent.runAgentAction(
                'ui.open_sidebar_tab',
                {tab: 'bookmarks'},
                {},
                {
                    signal: abortController.signal,
                    documentIdentity: null,
                    documentInstanceId: null,
                    assertCurrentDocument,
                },
            ),
        ).rejects.toThrow('Agent command was aborted.');
        expect(assertCurrentDocument).not.toHaveBeenCalled();
    });

    it('aborts mutating bookmark actions when document identity changes after awaited settling', async () => {
        const firstIdentity = createDocumentIdentity('revision-1', 1);
        const documentIdentity = ref<IDocumentRevisionInfo | null>(firstIdentity);
        const handleBookmarksChange = vi.fn();
        const waitForDocumentOpenSettled = vi.fn(async () => {
            documentIdentity.value = createDocumentIdentity('revision-2', 2);
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                documentIdentity,
                handleBookmarksChange,
                waitForDocumentOpenSettled,
            }),
        );

        await expect(
            agent.runAgentAction(
                'bookmarks.apply_plan',
                {
                    entries: [
                        {
                            level: 1,
                            title: 'Chapter',
                            page: 1,
                        },
                    ],
                },
                {},
                {
                    signal: new AbortController().signal,
                    documentIdentity: firstIdentity,
                    documentInstanceId: requireDocumentInstanceId('instance-a'),
                    assertCurrentDocument: vi.fn(),
                },
            ),
        ).rejects.toThrow('Agent command target document changed.');
        expect(waitForDocumentOpenSettled).toHaveBeenCalledOnce();
        expect(handleBookmarksChange).not.toHaveBeenCalled();
    });

    it('preserves execution semantics for a representative handler', async () => {
        const showSidebar = ref(false);
        const sidebarTab = ref<'annotations' | 'bookmarks' | 'thumbnails' | 'search'>('annotations');
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                showSidebar,
                sidebarTab,
            }),
        );

        await expect(agent.runAgentAction('ui.open_sidebar_tab', {sidebarTab: 'bookmarks'})).resolves.toMatchObject({
            ok: true,
            actionId: 'ui.open_sidebar_tab',
            tabId: 'tab-1',
            currentPage: 1,
            totalPages: 3,
            showSidebar: true,
            sidebarTab: 'bookmarks',
        });
        expect(showSidebar.value).toBe(true);
        expect(sidebarTab.value).toBe('bookmarks');
    });

    it('returns structured-cloneable page-label mutation results', async () => {
        const agent = createDocumentWorkspaceAgent(createAgentOptions());

        const result = await agent.runAgentAction('page_labels.apply_plan', {
            ranges: [
                {
                    startPage: 1,
                    style: 'D',
                    prefix: '',
                    startNumber: 3,
                },
            ],
        });

        expect(() => structuredClone(result)).not.toThrow();
        expect(result).toMatchObject({
            ok: true,
            actionId: 'page_labels.apply_plan',
            summary: {
                firstLabel: '3',
                lastLabel: '5',
            },
        });
    });

    it('reports when page-label metadata is missing from the viewer controls', async () => {
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                pageLabelRanges: ref([
                    {
                        startPage: 1,
                        style: null,
                        prefix: 'Cover',
                        startNumber: 1,
                    },
                    {
                        startPage: 2,
                        style: 'D',
                        prefix: '',
                        startNumber: 1,
                    },
                ]),
                pageLabels: ref(null),
            }),
        );

        await expect(agent.runAgentAction('page_labels.read', {})).resolves.toMatchObject({
            viewerState: {
                displayMode: 'physical-pages',
                expectedDisplayMode: 'pdf-labels',
                labelsMaterialized: false,
                matchesMetadata: false,
            },
            issues: expect.arrayContaining([expect.objectContaining({code: 'viewer_page_labels_out_of_sync'})]),
        });
    });

    it('reports the compact page-label lookup used by the viewer controls', async () => {
        const ranges: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: null,
                prefix: 'Cover',
                startNumber: 1,
            },
            {
                startPage: 2,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: 273,
                style: null,
                prefix: 'Back Cover',
                startNumber: 1,
            },
        ];
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                pageLabelRanges: ref(ranges),
                pageLabelModel: ref(createPageLabelModel(273, ranges)),
                pageLabels: ref(null),
                totalPages: ref(273),
            }),
        );

        await expect(agent.runAgentAction('page_labels.read', {})).resolves.toMatchObject({
            viewerState: {
                displayMode: 'pdf-labels',
                expectedDisplayMode: 'pdf-labels',
                labelsMaterialized: false,
                matchesMetadata: true,
                lookup: 'range-model',
                resolved: true,
            },
            samples: expect.arrayContaining([
                {
                    page: 1,
                    label: 'Cover',
                },
                {
                    page: 272,
                    label: '271',
                },
                {
                    page: 273,
                    label: 'Back Cover',
                },
            ]),
            issues: expect.not.arrayContaining([expect.objectContaining({code: 'viewer_page_labels_out_of_sync'})]),
        });
    });

    it('reports a stale compact viewer lookup when metadata changes without changing page count', async () => {
        const oldRanges: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ];
        const currentRanges: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: null,
                prefix: 'Cover',
                startNumber: 1,
            },
            {
                startPage: 2,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ];
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                pageLabelRanges: ref(currentRanges),
                pageLabelModel: ref(createPageLabelModel(273, oldRanges)),
                pageLabels: ref(null),
                totalPages: ref(273),
            }),
        );

        await expect(agent.runAgentAction('page_labels.read', {})).resolves.toMatchObject({
            viewerState: {
                displayMode: 'pdf-labels',
                expectedDisplayMode: 'pdf-labels',
                matchesMetadata: false,
                lookup: 'range-model',
                resolved: true,
            },
            samples: expect.arrayContaining([
                {
                    page: 1,
                    label: 'Cover',
                },
                {
                    page: 273,
                    label: '272',
                },
            ]),
            issues: expect.arrayContaining([expect.objectContaining({code: 'viewer_page_labels_out_of_sync'})]),
        });
    });

    it('includes the current viewer lookup state in a page-label preview', async () => {
        const ranges: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: null,
                prefix: 'Cover',
                startNumber: 1,
            },
            {
                startPage: 2,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ];
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                pageLabelRanges: ref(ranges),
                pageLabelModel: ref(createPageLabelModel(3, ranges)),
                pageLabels: ref(null),
            }),
        );

        await expect(agent.runAgentAction('page_labels.preview', {ranges})).resolves.toMatchObject({
            currentViewerState: {
                displayMode: 'pdf-labels',
                matchesMetadata: true,
                lookup: 'range-model',
                resolved: true,
            },
        });
    });

    it('waits for document open to settle before validating bookmark plan page numbers', async () => {
        const totalPages = ref(0);
        const waitForDocumentOpenSettled = vi.fn(async () => {
            totalPages.value = 3;
        });
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([]);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
                totalPages,
                waitForDocumentOpenSettled,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.apply_plan', {
                entries: [
                    {
                        level: 1,
                        title: 'Chapter',
                        page: 3,
                    },
                ],
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.apply_plan',
            bookmarks: [expect.objectContaining({title: 'Chapter'})],
        });
        expect(waitForDocumentOpenSettled).toHaveBeenCalledOnce();
        expect(handleBookmarksChange).toHaveBeenCalledOnce();
        expect(handleBookmarksChange).toHaveBeenCalledWith(
            expect.objectContaining({
                dirty: true,
                history: 'record',
            }),
        );
    });

    it('keeps the source destination through rename and clears it for a complete explicit page target', async () => {
        const originalDestination = {
            kind: 'FitH' as const,
            sourceTarget: {
                num: 17,
                gen: 0,
            },
            coordinates: [null],
        };
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                title: 'Original',
                pageIndex: null,
                namedDest: null,
                originalDestination,
                bold: false,
                italic: false,
                color: null,
                items: [],
            },
        ]);
        const options = createAgentOptions({bookmarkItems});
        options.handleBookmarksChange = ({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        };
        const agent = createDocumentWorkspaceAgent(options);
        await agent.runAgentAction('bookmarks.update', {
            path: [0],
            title: 'Renamed',
        });
        expect(bookmarkItems.value[0]?.originalDestination).toEqual(originalDestination);
        await agent.runAgentAction('bookmarks.update', {
            path: [0],
            pageYRatio: 0.25,
        });
        expect(bookmarkItems.value[0]?.originalDestination).toEqual(originalDestination);
        await agent.runAgentAction('bookmarks.update', {
            path: [0],
            page: 2,
            pageYRatio: 0.25,
        });
        expect(bookmarkItems.value[0]).toMatchObject({
            title: 'Renamed',
            pageIndex: 1,
            pageYRatio: 0.25,
        });
        expect(bookmarkItems.value[0]?.originalDestination).toBeUndefined();
    });

    it('replaces a resolved named target with an explicitly accepted page position', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                ...createBookmark('Named'),
                pageIndex: requirePageIndex(0),
                pageYRatio: 0.25,
                namedDest: 'chapter-two',
            },
        ]);
        const options = createAgentOptions({bookmarkItems});
        options.handleBookmarksChange = ({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        };
        const agent = createDocumentWorkspaceAgent(options);
        await agent.runAgentAction('bookmarks.update', {
            path: [0],
            pageYRatio: 0.5,
        });
        expect(bookmarkItems.value[0]).toMatchObject({
            namedDest: null,
            pageIndex: 0,
            pageYRatio: 0.5,
        });
    });

    it.each(['namedDest', 'dest'])('replaces a resolved imported target with %s and removes its page projection', async (key) => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                ...createBookmark('Imported'),
                pageIndex: requirePageIndex(0),
                pageYRatio: 0.25,
                originalDestination: {
                    kind: 'FitH',
                    sourceTarget: 0,
                    coordinates: [null],
                },
            },
        ]);
        const options = createAgentOptions({bookmarkItems});
        options.handleBookmarksChange = ({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        };
        const agent = createDocumentWorkspaceAgent(options);
        await agent.runAgentAction('bookmarks.update', {
            path: [0],
            [key]: 'chapter-two',
        });
        expect(bookmarkItems.value[0]).toMatchObject({
            namedDest: 'chapter-two',
            pageIndex: null,
            pageYRatio: null,
        });
        expect(bookmarkItems.value[0]?.originalDestination).toBeUndefined();
        await agent.runAgentAction('bookmarks.update', {
            path: [0],
            page: 2,
            pageYRatio: 0.5,
        });
        expect(bookmarkItems.value[0]).toMatchObject({
            namedDest: null,
            pageIndex: 1,
            pageYRatio: 0.5,
        });
    });

    it('adds nested bookmarks with children aliases and pageYRatio anchors', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([createBookmark('Lesson 5')]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
                totalPages: ref(20),
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.add', {
                parentPath: [0],
                title: '10 Adjectival Pattern',
                page: 12,
                pageYRatio: 0.4,
                children: [
                    {
                        title: '10a Note',
                        page: 12,
                        pageYRatio: 0.7,
                    },
                ],
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.add',
        });

        expect(bookmarkItems.value[0]?.items[0]).toMatchObject({
            title: '10 Adjectival Pattern',
            pageIndex: 11,
            pageYRatio: 0.4,
            items: [
                expect.objectContaining({
                    title: '10a Note',
                    pageIndex: 11,
                    pageYRatio: 0.7,
                }),
            ],
        });
    });

    it('adds child bookmarks on the parent page when pageYRatio anchors distinguish them', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                ...createBookmark('Lesson 5'),
                pageIndex: requirePageIndex(9),
            },
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
                totalPages: ref(20),
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.add_batch', {
                parentPath: [0],
                bookmarks: [
                    {
                        title: '10 Paragraph',
                        page: 10,
                        pageYRatio: 0.2,
                    },
                    {
                        title: '11 Paragraph',
                        page: 10,
                        pageYRatio: 0.6,
                    },
                ],
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.add_batch',
        });

        expect(bookmarkItems.value[0]?.items).toEqual([
            expect.objectContaining({
                title: '10 Paragraph',
                pageIndex: 9,
                pageYRatio: 0.2,
            }),
            expect.objectContaining({
                title: '11 Paragraph',
                pageIndex: 9,
                pageYRatio: 0.6,
            }),
        ]);
    });

    it('refuses newly unsafe child bookmarks that all reuse the parent destination', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                ...createBookmark('Lesson 5'),
                pageIndex: requirePageIndex(9),
            },
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
                totalPages: ref(20),
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.add_batch', {
                parentPath: [0],
                allowSamePageChildDestinations: true,
                bookmarks: [
                    {
                        title: '10 Paragraph',
                        page: 10,
                    },
                    {
                        title: '11 Paragraph',
                        page: 10,
                    },
                ],
            }),
        ).rejects.toThrow('refused to apply unsafe bookmark destinations');

        expect(handleBookmarksChange).not.toHaveBeenCalled();
    });

    it('deletes multiple bookmarks through the batch agent action', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Chapter 1', [createBookmark('Section 1.1')]),
            createBookmark('Chapter 2'),
            createBookmark('Chapter 3'),
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.delete_batch', {
                paths: [[0], [0, 0], [2]],
                revision: 0,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.delete_batch',
            bookmarks: [expect.objectContaining({title: 'Chapter 2'})],
        });

        expect(bookmarkItems.value).toEqual([createBookmark('Chapter 2')]);
        expect(handleBookmarksChange).toHaveBeenCalledOnce();
        expect(handleBookmarksChange).toHaveBeenCalledWith(
            expect.objectContaining({
                dirty: true,
                history: 'record',
            }),
        );
    });

    it('styles explicit bookmarks with bold and color while leaving other fields untouched', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Chapter 1'),
            createBookmark('Chapter 2'),
            createBookmark('Chapter 3'),
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                paths: [[0], [2]],
                bold: true,
                color: '#336699',
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.set_style',
            targetCount: 2,
            changedCount: 2,
            targetPaths: [[0], [2]],
            targetPathsTruncated: false,
        });

        expect(bookmarkItems.value[0]).toMatchObject({
            title: 'Chapter 1',
            bold: true,
            italic: false,
            color: '#336699',
        });
        expect(bookmarkItems.value[2]).toMatchObject({
            title: 'Chapter 3',
            bold: true,
            color: '#336699',
        });
        expect(handleBookmarksChange).toHaveBeenCalledOnce();
        expect(handleBookmarksChange).toHaveBeenCalledWith(
            expect.objectContaining({
                dirty: true,
                history: 'record',
            }),
        );
    });

    it('styles an inclusive sibling range regardless of endpoint order', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Chapter 1', [createBookmark('Section 1.1')]),
            createBookmark('Chapter 2'),
            createBookmark('Chapter 3'),
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                range: {
                    from: [2],
                    to: [0],
                },
                italic: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.set_style',
            targetCount: 3,
            changedCount: 3,
        });

        expect(bookmarkItems.value.map((bookmark) => bookmark.italic)).toEqual([true, true, true]);
        expect(bookmarkItems.value[0]?.items.every((child) => !child.italic)).toBe(true);
    });

    it('styles depth-selected bookmarks under a parent scope and levels across roots', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Chapter 1', [createBookmark('Section 1.1'), createBookmark('Section 1.2')]),
            createBookmark('Chapter 2'),
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                depth: 1,
                parentPath: [0],
                italic: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.set_style',
            targetCount: 2,
            changedCount: 2,
            targetPaths: [
                [0, 0],
                [0, 1],
            ],
        });
        expect(bookmarkItems.value[0]?.items.map((child) => child.italic)).toEqual([true, true]);
        expect(bookmarkItems.value.map((bookmark) => bookmark.italic)).toEqual([false, false]);

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                level: 1,
                bold: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.set_style',
            targetCount: 2,
            changedCount: 2,
        });
        expect(bookmarkItems.value.map((bookmark) => bookmark.bold)).toEqual([true, true]);
        expect(bookmarkItems.value[0]?.items.every((child) => !child.bold)).toBe(true);
    });

    it('extends styling to descendants when includeDescendants is requested', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Chapter 1', [createBookmark('Section 1.1', [createBookmark('Subsection 1.1.1')])]),
            createBookmark('Chapter 2'),
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [0],
                includeDescendants: true,
                color: '#336699',
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.set_style',
            targetCount: 3,
            changedCount: 3,
            targetPaths: [[0], [0, 0], [0, 0, 0]],
        });

        expect(bookmarkItems.value[0]?.color).toBe('#336699');
        expect(bookmarkItems.value[0]?.items[0]?.color).toBe('#336699');
        expect(bookmarkItems.value[0]?.items[0]?.items[0]?.color).toBe('#336699');
        expect(bookmarkItems.value[1]?.color).toBeNull();
    });

    it('skips the undo entry when styling would not change any bookmark', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                ...createBookmark('Chapter 1'),
                bold: true,
            },
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [0],
                bold: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'bookmarks.set_style',
            targetCount: 1,
            changedCount: 0,
        });

        expect(handleBookmarksChange).not.toHaveBeenCalled();
    });

    it('rejects invalid bookmarks.set_style inputs before touching bookmarks', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            createBookmark('Chapter 1', [createBookmark('Section 1.1')]),
            createBookmark('Chapter 2'),
        ]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        const initialBookmarks = JSON.parse(JSON.stringify(bookmarkItems.value)) as IPdfBookmarkEntry[];

        await expect(agent.runAgentAction('bookmarks.set_style', {bold: true})).rejects.toThrow(
            'bookmarks.set_style requires input.paths, input.path, input.items, input.range, input.depth, or input.level.',
        );
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [0],
                bold: 'yes',
            }),
        ).rejects.toThrow('bookmarks.set_style bold must be a boolean.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [99],
                includeDescendants: true,
                bold: true,
            }),
        ).rejects.toThrow('bookmarks.set_style bookmark path was not found.');
        await expect(agent.runAgentAction('bookmarks.set_style', {paths: [[0]]})).rejects.toThrow(
            'bookmarks.set_style requires at least one of input.bold, input.italic, or input.color.',
        );
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                range: {
                    from: [0],
                    to: [0, 0],
                },
                bold: true,
            }),
        ).rejects.toThrow('bookmarks.set_style range endpoints must be siblings under the same parent.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                range: [0],
                bold: true,
            }),
        ).rejects.toThrow('bookmarks.set_style range requires from and to bookmark paths.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                range: {
                    from: [0, 0],
                    to: [0, 9],
                },
                bold: true,
            }),
        ).rejects.toThrow('bookmarks.set_style range endpoint [0,9] is outside its parent.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                depth: 4,
                bold: true,
            }),
        ).rejects.toThrow('bookmarks.set_style did not match any bookmarks.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [7],
                bold: true,
            }),
        ).rejects.toThrow('bookmarks.set_style bookmark path was not found.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [0],
                color: 'red',
            }),
        ).rejects.toThrow('bookmarks.set_style color must be a hex color such as #336699 or null.');
        await expect(
            agent.runAgentAction('bookmarks.set_style', {
                path: [0],
                color: 336699,
            }),
        ).rejects.toThrow('bookmarks.set_style color must be a hex color such as #336699 or null.');

        expect(bookmarkItems.value).toEqual(initialBookmarks);
        expect(handleBookmarksChange).not.toHaveBeenCalled();
    });

    it('restyles bookmarks through the toc.set_style compatibility alias', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([createBookmark('Chapter 1')]);
        const handleBookmarksChange = vi.fn(({bookmarks}) => {
            bookmarkItems.value = bookmarks;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('toc.set_style', {
                path: [0],
                italic: true,
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'toc.set_style',
            targetCount: 1,
            changedCount: 1,
        });
        expect(bookmarkItems.value[0]?.italic).toBe(true);
    });

    it('enforces the advertised bookmarks.set_style schema on capability input', () => {
        const template = AGENT_CAPABILITY_TEMPLATES.find((candidate) => candidate.id === 'bookmarks.set_style');
        if (!template) {
            throw new Error('bookmarks.set_style template is missing');
        }
        expect(() => validateJsonObjectAgainstSchema('bookmarks.set_style', {paths: [[0]]}, template.inputSchema)).toThrow(
            /did not match its advertised schema/u,
        );
        expect(() =>
            validateJsonObjectAgainstSchema(
                'bookmarks.set_style',
                {
                    depth: 0,
                    bold: true,
                },
                template.inputSchema,
            ),
        ).not.toThrow();
        expect(() =>
            validateJsonObjectAgainstSchema(
                'bookmarks.set_style',
                {
                    paths: [[-1]],
                    bold: true,
                },
                template.inputSchema,
            ),
        ).toThrow(/did not match its advertised schema/u);
        expect(() =>
            validateJsonObjectAgainstSchema(
                'bookmarks.set_style',
                {
                    path: [0.5],
                    bold: true,
                },
                template.inputSchema,
            ),
        ).toThrow(/did not match its advertised schema/u);
    });

    it('refuses a bookmark write by path once the reader has changed the outline since it was read', async () => {
        const bookmarkState = useBookmarkState({markDirty: vi.fn()});
        const entry = (title: string, pageIndex: number): IPdfBookmarkEntry => ({
            title,
            pageIndex: requirePageIndex(pageIndex),
            pageYRatio: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        });
        bookmarkState.handleBookmarksChange({
            bookmarks: [entry('A', 0), entry('B', 1), entry('C', 2)],
            dirty: false,
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                ...bookmarkState,
                totalPages: ref(3),
            }),
        );
        const read = (await agent.runAgentAction('bookmarks.read', {})) as {revision: number};

        // The reader deletes A in the sidebar; path [1] now names C.
        bookmarkState.handleBookmarksChange({
            bookmarks: bookmarkState.bookmarkItems.value.slice(1),
            dirty: true,
        });
        await expect(
            agent.runAgentAction('bookmarks.delete', {
                path: [1],
                revision: read.revision,
            }),
        ).rejects.toThrow(/changed since revision/u);
        expect(bookmarkState.bookmarkItems.value.map((bookmark) => bookmark.title)).toEqual(['B', 'C']);

        const reread = (await agent.runAgentAction('bookmarks.read', {})) as {revision: number};
        const deleted = (await agent.runAgentAction('bookmarks.delete', {
            path: [1],
            revision: reread.revision,
        })) as {revision: number};
        expect(bookmarkState.bookmarkItems.value.map((bookmark) => bookmark.title)).toEqual(['B']);
        expect(deleted.revision, 'the write returns the revision after it').toBeGreaterThan(reread.revision);
    });

    it('refuses a stale preview plan and applies a plan after the reader reviews again', async () => {
        const bookmarkState = useBookmarkState({markDirty: vi.fn()});
        const entry = (title: string, pageIndex: number): IPdfBookmarkEntry => ({
            title,
            pageIndex: requirePageIndex(pageIndex),
            pageYRatio: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        });
        bookmarkState.handleBookmarksChange({
            bookmarks: [entry('A', 0), entry('B', 1), entry('C', 2)],
            dirty: false,
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                ...bookmarkState,
                totalPages: ref(3),
            }),
        );
        const plan = (await agent.runAgentAction('bookmarks.preview_tree', {bookmarks: bookmarkState.bookmarkItems.value})) as {
            revision: number;
            bookmarks: IPdfBookmarkEntry[];
        };
        bookmarkState.handleBookmarksChange({
            bookmarks: bookmarkState.bookmarkItems.value.slice(1),
            dirty: true,
        });
        await expect(
            agent.runAgentAction('bookmarks.apply_plan', {
                bookmarks: plan.bookmarks,
                revision: plan.revision,
            }),
        ).rejects.toThrow(/changed since revision/u);
        expect(bookmarkState.bookmarkItems.value.map((bookmark) => bookmark.title)).toEqual(['B', 'C']);
        const current = (await agent.runAgentAction('bookmarks.preview_tree', {bookmarks: bookmarkState.bookmarkItems.value})) as {
            revision: number;
            bookmarks: IPdfBookmarkEntry[];
        };
        await expect(
            agent.runAgentAction('bookmarks.apply_plan', {
                bookmarks: current.bookmarks,
                revision: current.revision,
            }),
        ).resolves.toBeDefined();
        expect(bookmarkState.bookmarkItems.value.map((bookmark) => bookmark.title)).toEqual(['B', 'C']);
    });

    it('lets file.save observe save readiness after an immediate bookmark action', async () => {
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([]);
        const bookmarksDirty = ref(false);
        const canSave = ref(false);
        const handleBookmarksChange = vi.fn(({bookmarks, dirty}) => {
            bookmarkItems.value = bookmarks;
            bookmarksDirty.value = dirty;
            canSave.value = dirty;
        });
        const handleSave = vi.fn(async () => {
            expect(canSave.value).toBe(true);
            canSave.value = false;
            return true;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                bookmarksDirty,
                canSave,
                handleBookmarksChange,
                handleSave,
            }),
        );

        await agent.runAgentAction('bookmarks.apply_plan', {
            entries: [
                {
                    level: 1,
                    title: 'Chapter',
                    page: 1,
                },
            ],
        });

        await expect(agent.runAgentAction('file.save')).resolves.toMatchObject({
            ok: true,
            actionId: 'file.save',
            saved: true,
            canSave: false,
        });
        expect(handleSave).toHaveBeenCalledOnce();
    });

    it('delivers the committed save revision to its command context', async () => {
        const committed = requireDocumentRevisionToken('agent-own-save');
        const receipts: Array<typeof committed> = [];
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                canSave: ref(true),
                handleSave: async (onCommitted) => {
                    onCommitted?.(committed);
                    return true;
                },
            }),
        );

        await expect(
            agent.runAgentAction(
                'file.save',
                {},
                {},
                {
                    signal: new AbortController().signal,
                    documentIdentity: null,
                    documentInstanceId: null,
                    assertCurrentDocument: () => undefined,
                    recordDocumentCommit: (revision) => receipts.push(revision),
                },
            ),
        ).resolves.toMatchObject({saved: true});
        expect(receipts).toEqual([committed]);
    });

    it('does not serialize the document when file.save has no pending changes', async () => {
        const handleSave = vi.fn(async () => true);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                canSave: ref(false),
                handleSave,
                workingCopyPath: ref<TDocumentRef | null>(requireDocumentRef('/tmp/working.pdf')),
                originalPath: ref<TDocumentRef | null>(requireDocumentRef('/tmp/original.pdf')),
            }),
        );

        await expect(agent.runAgentAction('file.save')).resolves.toMatchObject({
            ok: true,
            actionId: 'file.save',
            saved: false,
            canSave: false,
            workingCopyPath: '/tmp/working.pdf',
            originalPath: '/tmp/original.pdf',
        });
        expect(handleSave).not.toHaveBeenCalled();
    });

    it('reports new pending changes without treating an earlier successful save as failed', async () => {
        const canSave = ref(true);
        const handleSave = vi.fn(async () => true);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                canSave,
                handleSave,
            }),
        );

        await expect(agent.runAgentAction('file.save')).resolves.toMatchObject({
            ok: true,
            actionId: 'file.save',
            saved: true,
            canSave: true,
            pendingChangesAfterSave: true,
        });
        expect(handleSave).toHaveBeenCalledOnce();
    });

    it('runs repair-save and optimize-for-interaction through semantic file actions', async () => {
        const handleRepairSave = vi.fn(async () => true);
        const handleOptimizePdfForInteraction = vi.fn(async () => true);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                handleRepairSave,
                handleOptimizePdfForInteraction,
                workingCopyPath: ref<TDocumentRef | null>(requireDocumentRef('/tmp/working.pdf')),
                originalPath: ref<TDocumentRef | null>(requireDocumentRef('/tmp/original.pdf')),
            }),
        );

        await expect(agent.runAgentAction('file.repair_save')).resolves.toMatchObject({
            ok: true,
            actionId: 'file.repair_save',
            repaired: true,
            workingCopyPath: '/tmp/working.pdf',
            originalPath: '/tmp/original.pdf',
        });
        await expect(agent.runAgentAction('file.optimize_for_interaction')).resolves.toMatchObject({
            ok: true,
            actionId: 'file.optimize_for_interaction',
            optimized: true,
        });
        expect(handleRepairSave).toHaveBeenCalledOnce();
        expect(handleOptimizePdfForInteraction).toHaveBeenCalledOnce();
    });

    it('runs structured crop and remove-crop page operations', async () => {
        const handleCropPages = vi.fn(async () => true);
        const handleRemoveCrop = vi.fn(async () => true);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                handleCropPages,
                handleRemoveCrop,
                totalPages: ref(4),
            }),
        );

        await expect(
            agent.runAgentAction('page_ops.crop', {
                pages: [2, 2, 4],
                margins: {
                    top: 12,
                    right: 6,
                    bottom: 8,
                    left: 6,
                },
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'page_ops.crop',
            pages: [2, 4],
            margins: {
                top: 12,
                right: 6,
                bottom: 8,
                left: 6,
            },
            cropped: true,
        });
        await expect(agent.runAgentAction('page_ops.remove_crop', {pages: [4]})).resolves.toMatchObject({
            ok: true,
            actionId: 'page_ops.remove_crop',
            pages: [4],
            cropRemoved: true,
        });
        expect(handleCropPages).toHaveBeenCalledWith([2, 4], {
            top: 12,
            right: 6,
            bottom: 8,
            left: 6,
        });
        expect(handleRemoveCrop).toHaveBeenCalledWith([4]);
    });

    it('guards history actions by undo and redo availability', async () => {
        const canUndo = ref(false);
        const canRedo = ref(true);
        const handleUndo = vi.fn(async () => undefined);
        const handleRedo = vi.fn(async () => {
            canUndo.value = true;
            canRedo.value = false;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                canUndo,
                canRedo,
                handleUndo,
                handleRedo,
            }),
        );

        await expect(agent.runAgentAction('history.undo')).rejects.toThrow('Undo is not currently available.');
        await expect(agent.runAgentAction('history.redo')).resolves.toMatchObject({
            ok: true,
            actionId: 'history.redo',
            canUndo: true,
            canRedo: false,
        });
        expect(handleUndo).not.toHaveBeenCalled();
        expect(handleRedo).toHaveBeenCalledOnce();
    });

    it('routes assistant text-markup color edits through the undo-aware color updater', async () => {
        const comment = createAnnotationComment();
        const updateTextMarkupColorWithHistory = vi.fn(() => true);
        const rawViewerColorUpdate = vi.fn(() => true);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationComments: ref([comment]),
                updateTextMarkupColorWithHistory,
                pdfViewerRef: ref(createAgentViewerPort({updateTextMarkupAnnotationColor: rawViewerColorUpdate})),
            }),
        );

        await expect(
            agent.runAgentAction('annotation.update_text_markup_color', {
                stableKey: comment.stableKey,
                color: '#00ff00',
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'annotation.update_text_markup_color',
            updated: true,
            comment: expect.objectContaining({
                stableKey: comment.stableKey,
                color: '#00ff00',
                hasNote: false,
            }),
        });

        expect(updateTextMarkupColorWithHistory).toHaveBeenCalledWith(comment, '#00ff00');
        expect(rawViewerColorUpdate).not.toHaveBeenCalled();
    });

    it('propagates a failed text-markup creation with its typed reason', async () => {
        const createTextMarkupFromText = vi.fn<IWorkspacePdfViewerAgentPort['createTextMarkupFromText']>(async (options) => ({
            created: false,
            pageNumber: options.pageNumber,
            requestedText: options.text,
            matchedText: 'chapter one',
            occurrence: 1,
            subtype: 'Highlight' as const,
            reason: 'The PDF viewer could not switch into the annotation editing mode.',
            failureReason: 'mode-switch-failed' as const,
            // The canonical annotation is already in the document; only its
            // editor is missing. The agent has to see that, or a caller
            // retrying on `created: false` mints a duplicate.
            pendingEditor: true,
        }));
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({pdfViewerRef: ref(createAgentViewerPort({createTextMarkupFromText}))}),
        );

        await expect(
            agent.runAgentAction('annotation.create_text_markup', {
                pageNumber: 2,
                text: 'chapter one',
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'annotation.create_text_markup',
            created: false,
            failureReason: 'mode-switch-failed',
            pendingEditor: true,
        });
    });

    it('registers annotation history for assistant note text edits', async () => {
        const comment = createAnnotationComment({
            text: 'Original note',
            hasNote: true,
            kindLabel: 'Note',
            subtype: 'Text',
        });
        const historyCommands: Array<{
            cmd: () => void;
            undo: () => void;
        }> = [];
        const updateAnnotationComment = vi.fn(() => true);
        const registerAnnotationHistoryCommand = vi.fn((command: {cmd: () => void; undo: () => void}) => {
            historyCommands.push(command);
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationComments: ref([comment]),
                pdfViewerRef: ref(
                    createAgentViewerPort({
                        updateAnnotationComment,
                        registerAnnotationHistoryCommand,
                    }),
                ),
            }),
        );

        await expect(
            agent.runAgentAction('annotation.update_note', {
                stableKey: comment.stableKey,
                text: 'Updated note',
            }),
        ).resolves.toMatchObject({
            ok: true,
            actionId: 'annotation.update_note',
            updated: true,
            comment: expect.objectContaining({
                stableKey: comment.stableKey,
                text: 'Updated note',
                hasNote: true,
            }),
        });

        expect(updateAnnotationComment).toHaveBeenCalledWith(comment, 'Updated note');
        expect(registerAnnotationHistoryCommand).toHaveBeenCalledOnce();

        const command = historyCommands[0];
        if (!command) {
            throw new Error('Expected annotation history command to be registered');
        }

        command.undo();
        expect(updateAnnotationComment).toHaveBeenLastCalledWith(comment, 'Original note');

        command.cmd();
        expect(updateAnnotationComment).toHaveBeenLastCalledWith(
            expect.objectContaining({
                stableKey: comment.stableKey,
                text: 'Updated note',
            }),
            'Updated note',
        );
    });

    it('undoes an assistant note edit back to the open, unsaved draft', async () => {
        const comment = createAnnotationComment({
            text: 'Original note',
            hasNote: true,
            kindLabel: 'Note',
            subtype: 'Text',
        });
        const annotationId = annotationIdForSummary(comment);
        // The reader typed into the open note; the debounce has not saved it.
        const noteWindows = ref([
            cast<IAnnotationNoteWindowViewModel>({
                annotationId,
                draftText: 'Reader draft',
                dirty: true,
            }),
        ]);
        const updateAnnotationNoteText = vi.fn((id: string, text: string) => {
            noteWindows.value = noteWindows.value.map((note) =>
                note.annotationId === id
                    ? {
                          ...note,
                          draftText: text,
                      }
                    : note,
            );
        });
        const historyCommands: Array<{
            cmd: () => void;
            undo: () => void;
        }> = [];
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationComments: ref([comment]),
                sortedAnnotationNoteWindows: noteWindows,
                updateAnnotationNoteText,
                pdfViewerRef: ref(
                    createAgentViewerPort({
                        registerAnnotationHistoryCommand: vi.fn((command: {cmd: () => void; undo: () => void}) => {
                            historyCommands.push(command);
                        }),
                    }),
                ),
            }),
        );

        // Back to the stored text: still a change from what the reader sees.
        await agent.runAgentAction('annotation.update_note', {
            stableKey: comment.stableKey,
            text: 'Original note',
        });
        expect(noteWindows.value[0]?.draftText).toBe('Original note');
        expect(historyCommands).toHaveLength(1);

        historyCommands[0]!.undo();
        expect(noteWindows.value[0]?.draftText, 'Undo brings back the reader draft').toBe('Reader draft');
    });

    it('registers no Undo for an open-note edit whose document is replaced while the note commits', async () => {
        const comment = createAnnotationComment({
            text: 'Original note',
            hasNote: true,
            kindLabel: 'Note',
            subtype: 'Text',
        });
        const noteWindows = ref([
            cast<IAnnotationNoteWindowViewModel>({
                annotationId: annotationIdForSummary(comment),
                draftText: 'Original note',
                dirty: false,
            }),
        ]);
        const originalHistory: unknown[] = [];
        const replacementHistory: unknown[] = [];
        const originalIdentity = createDocumentIdentity('revision-1', 1);
        const documentIdentity = ref<IDocumentRevisionInfo | null>(originalIdentity);
        const pdfViewerRef = ref(createAgentViewerPort({registerAnnotationHistoryCommand: (command) => originalHistory.push(command)}));
        let finishPersist: (saved: boolean) => void = () => undefined;
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationComments: ref([comment]),
                sortedAnnotationNoteWindows: noteWindows,
                documentIdentity,
                pdfViewerRef,
                persistAnnotationNote: () =>
                    new Promise<boolean>((resolve) => {
                        finishPersist = resolve;
                    }),
            }),
        );

        const update = agent.runAgentAction(
            'annotation.update_note',
            {
                stableKey: comment.stableKey,
                text: 'Updated note',
            },
            {},
            {
                signal: new AbortController().signal,
                documentIdentity: originalIdentity,
                documentInstanceId: requireDocumentInstanceId('instance-a'),
                assertCurrentDocument: () => undefined,
            },
        );
        await Promise.resolve();
        // Another document takes the workspace before the note commit settles.
        documentIdentity.value = {
            ...createDocumentIdentity('revision-b', 1),
            documentRef: requireDocumentRef('/tmp/replacement.pdf'),
        };
        pdfViewerRef.value = createAgentViewerPort({registerAnnotationHistoryCommand: (command) => replacementHistory.push(command)});
        finishPersist(true);

        await expect(update).rejects.toThrow('Agent command target document changed.');
        expect(originalHistory).toEqual([]);
        expect(replacementHistory).toEqual([]);
    });

    it('passes an exact compact selection to page-operation actions', async () => {
        const selection = createRangePageSelection(1_000_000, 2, 100_002);
        const pageOpsDelete = vi.fn(async () => true);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                totalPages: ref(1_000_000),
                selectedThumbnailPages: ref([]),
                selectedPageSelection: ref(selection),
                pageOpsDelete,
            }),
        );

        await expect(agent.runAgentAction('page_ops.delete_selected', {})).resolves.toMatchObject({
            selectedPageCount: 100_001,
            selectedPageSelection: selection,
        });
        expect(pageOpsDelete).toHaveBeenCalledWith(selection, 1_000_000);
    });

    it('reports a refused page operation and a canceled Save As as failures', async () => {
        // Deleting a document's only page is refused; the dialog of Save As is canceled.
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                totalPages: ref(1),
                selectedThumbnailPages: ref([1]),
                pageOpsDelete: vi.fn(async () => false),
                handleSaveAs: vi.fn(async () => false),
            }),
        );

        await expect(agent.runAgentAction('page_ops.delete_selected', {})).rejects.toThrow('did not complete');
        await expect(agent.runAgentAction('file.save_as', {})).rejects.toThrow('did not complete');
    });

    it('blocks PDF page-operation actions in DjVu mode while keeping convert-to-PDF available', async () => {
        const selectedThumbnailPages = ref([1, 2]);
        const showConvertDialog = ref(false);
        const pageOpsDelete = vi.fn(async () => true);
        const pageOpsExtract = vi.fn(async () => true);
        const pageOpsInsert = vi.fn(async () => true);
        const handlePageRotate = vi.fn(async () => true);
        const openConvertDialog = vi.fn(() => {
            showConvertDialog.value = true;
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                handlePageRotate,
                isDjvuMode: ref(true),
                openConvertDialog,
                pageOpsDelete,
                pageOpsExtract,
                pageOpsInsert,
                selectedThumbnailPages,
                showConvertDialog,
            }),
        );

        const blockedActions: Array<[string, Record<string, unknown>]> = [
            ['page_ops.delete_selected', {}],
            ['page_ops.extract_selected', {}],
            ['page_ops.rotate_cw_selected', {}],
            ['page_ops.rotate_ccw_selected', {}],
            ['page_ops.insert_pages', {afterPage: 2}],
            [
                'page_ops.crop',
                {
                    pages: [1],
                    margins: {
                        top: 1,
                        right: 1,
                        bottom: 1,
                        left: 1,
                    },
                },
            ],
            ['page_ops.remove_crop', {pages: [1]}],
        ];

        for (const [actionId, input] of blockedActions) {
            await expect(agent.runAgentAction(actionId, input)).resolves.toMatchObject({
                ok: false,
                actionId,
                blocked: true,
                reason: 'djvu-page-operations-disabled',
                requiredAction: 'page_ops.convert_to_pdf',
            });
        }

        expect(pageOpsDelete).not.toHaveBeenCalled();
        expect(pageOpsExtract).not.toHaveBeenCalled();
        expect(pageOpsInsert).not.toHaveBeenCalled();
        expect(handlePageRotate).not.toHaveBeenCalled();

        await expect(agent.runAgentAction('page_ops.convert_to_pdf', {})).resolves.toMatchObject({
            ok: true,
            actionId: 'page_ops.convert_to_pdf',
            showConvertDialog: true,
        });
        expect(openConvertDialog).toHaveBeenCalledOnce();
    });

    it('advances bookmark revision on history restore so stale deletes cannot remove the wrong subtree', async () => {
        const session = useMetadataSession({
            pdfDocument: shallowRef(null),
            totalPages: ref(3),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            markDirty: vi.fn(),
        });
        const state = session.bookmarkState;
        state.handleBookmarksChange({
            bookmarks: [createBookmark('A'), createBookmark('B')],
            dirty: false,
        });
        state.handleBookmarksChange({
            bookmarks: [createBookmark('X'), createBookmark('A'), createBookmark('B')],
            dirty: true,
        });
        const staleRevision = state.getBookmarksRevision();
        // Undo restores [A, B] through metadata history replay and must advance the revision.
        expect(await session.workspaceUndoTimeline.undoTimeline()).toBe(true);

        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems: state.bookmarkItems,
                bookmarksDirty: state.bookmarksDirty,
                getBookmarksRevision: state.getBookmarksRevision,
                handleBookmarksChange: state.handleBookmarksChange,
            }),
        );

        await expect(
            agent.runAgentAction('bookmarks.delete', {
                path: [0],
                revision: staleRevision,
            }),
        ).rejects.toThrow(/revision/iu);
        await expect(agent.runAgentAction('bookmarks.delete', {path: [0]})).rejects.toThrow(/requires input\.revision/iu);
        await expect(agent.runAgentAction('bookmarks.delete_batch', {paths: [[0]]})).rejects.toThrow(/requires input\.revision/iu);
        expect(state.bookmarkItems.value.map((entry) => entry.title)).toEqual(['A', 'B']);
    });

    it('resolves add_batch parent lists before splicing and preserves originalDestination by identity across moves', async () => {
        const fitDest = {
            kind: 'Fit' as const,
            sourceTarget: 0,
            coordinates: [] as Array<number | null>,
        };
        const fitBDest = {
            kind: 'FitB' as const,
            sourceTarget: 0,
            coordinates: [] as Array<number | null>,
        };
        const bookmarkItems = ref<IPdfBookmarkEntry[]>([
            {
                ...createBookmark('Part 1', [createBookmark('Sec 1')]),
                pageIndex: requirePageIndex(0),
                originalDestination: fitDest,
            },
            {
                ...createBookmark('Part 2'),
                pageIndex: requirePageIndex(0),
                originalDestination: fitBDest,
            },
        ]);
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                bookmarkItems,
                handleBookmarksChange: ({bookmarks}) => {
                    bookmarkItems.value = bookmarks;
                },
            }),
        );

        await agent.runAgentAction('bookmarks.add_batch', {
            bookmarks: [
                {
                    title: 'Preface',
                    parentPath: [],
                    index: 0,
                },
                {
                    title: 'Sec 2',
                    parentPath: [0],
                },
            ],
        });
        expect(bookmarkItems.value.map((entry) => entry.title)).toEqual(['Preface', 'Part 1', 'Part 2']);
        expect(bookmarkItems.value[1]?.items.map((entry) => entry.title)).toEqual(['Sec 1', 'Sec 2']);

        // Reordering Part 2 before Part 1 on the same page keeps each bookmark's own destination.
        await agent.runAgentAction('bookmarks.apply_plan', {
            entries: [
                {
                    level: 1,
                    title: 'Part 2',
                    page: 1,
                },
                {
                    level: 1,
                    title: 'Part 1',
                    page: 1,
                },
            ],
        });
        expect(bookmarkItems.value[0]?.originalDestination).toEqual(fitBDest);
        expect(bookmarkItems.value[1]?.originalDestination).toEqual(fitDest);

        // Ambiguous duplicate titles on the same page leave originalDestination unset instead of guessing.
        bookmarkItems.value = [
            {
                ...createBookmark('Dup'),
                pageIndex: requirePageIndex(0),
                originalDestination: fitDest,
            },
            {
                ...createBookmark('Dup'),
                pageIndex: requirePageIndex(0),
                originalDestination: fitBDest,
            },
        ];
        await agent.runAgentAction('bookmarks.apply_plan', {
            entries: [
                {
                    level: 1,
                    title: 'Dup',
                    page: 1,
                },
                {
                    level: 1,
                    title: 'Dup',
                    page: 1,
                },
            ],
        });
        expect(bookmarkItems.value[0]?.originalDestination).toBeUndefined();
        expect(bookmarkItems.value[1]?.originalDestination).toBeUndefined();
    });

    it('keeps error issues even when more than 50 warnings precede them in bookmark validation', async () => {
        const entries = [
            ...Array.from({length: 55}, () => ({
                level: 1,
                title: 'No target',
            })),
            {
                level: 1,
                title: 'Chapter',
                page: 1,
            },
            {
                level: 2,
                title: 'Section A',
                page: 1,
            },
            {
                level: 2,
                title: 'Section B',
                page: 1,
            },
        ];
        const agent = createDocumentWorkspaceAgent(createAgentOptions({totalPages: ref(3)}));
        const preview = await agent.runAgentAction('bookmarks.preview_tree', {entries});
        expect(preview.issues).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    severity: 'error',
                    code: 'bookmark_children_share_parent_destination',
                }),
            ]),
        );
    });

    it('awaits pending page-label load, applies updates after full labels, and computes exact large-document diffs', async () => {
        const pageLabelRanges = ref<IPdfPageLabelRange[]>([
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ]);
        let resolveLoad!: () => void;
        const loadGate = new Promise<void>((resolve) => {
            resolveLoad = resolve;
        });
        const whenPageLabelsSettled = vi.fn(async () => {
            await loadGate;
            pageLabelRanges.value = [
                {
                    startPage: 1,
                    style: 'r',
                    prefix: '',
                    startNumber: 1,
                },
            ];
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                totalPages: ref(4),
                pageLabelRanges,
                whenPageLabelsSettled,
                handlePageLabelRangesUpdate: (ranges) => {
                    pageLabelRanges.value = ranges;
                },
            }),
        );

        const pendingEdit = agent.runAgentAction('page_labels.apply_range', {
            startPage: 2,
            endPage: 2,
            style: null,
            prefix: 'Plate',
        });
        resolveLoad();
        await pendingEdit;
        expect(whenPageLabelsSettled).toHaveBeenCalledOnce();
        expect(pageLabelRanges.value[0]?.style).toBe('r');
        expect(pageLabelRanges.value[1]).toMatchObject({
            startPage: 2,
            style: null,
            prefix: 'Plate',
        });

        await agent.runAgentAction('page_labels.apply_plan', {
            labels: ['a', 'b', 'c', 'd'],
            updates: [
                {
                    page: 3,
                    label: 'Plate 3',
                },
            ],
        });
        expect(pageLabelRanges.value).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    startPage: 3,
                    prefix: 'Plate 3',
                }),
            ]),
        );

        await expect(
            agent.runAgentAction(
                'page_labels.apply_plan',
                {
                    segments: [
                        {
                            startPage: 4,
                            endPage: 2,
                        },
                    ],
                },
                {dryRun: true},
            ),
        ).rejects.toThrow(/endPage/iu);

        // Concurrent sparse page_labels.apply_plan calls must preserve both edits.
        pageLabelRanges.value = [
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ];
        await Promise.all([
            agent.runAgentAction('page_labels.apply_plan', {
                updates: [
                    {
                        page: 1,
                        label: 'Cover',
                    },
                ],
            }),
            agent.runAgentAction('page_labels.apply_plan', {
                updates: [
                    {
                        page: 2,
                        label: 'Contents',
                    },
                ],
            }),
        ]);
        expect(pageLabelRanges.value).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    startPage: 1,
                    prefix: 'Cover',
                }),
                expect.objectContaining({
                    startPage: 2,
                    prefix: 'Contents',
                }),
            ]),
        );

        const largeAgent = createDocumentWorkspaceAgent(
            createAgentOptions({
                totalPages: ref(2000),
                pageLabelRanges: ref([
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: '',
                        startNumber: 1,
                    },
                ]),
            }),
        );
        const largePreview = await largeAgent.runAgentAction('page_labels.preview', {
            ranges: [
                {
                    startPage: 1,
                    style: 'D',
                    prefix: '',
                    startNumber: 1,
                },
                {
                    startPage: 1500,
                    style: null,
                    prefix: 'Appendix',
                    startNumber: 1,
                },
            ],
        });
        expect(largePreview.diff).toMatchObject({
            changedPageCount: 501,
            unchangedPageCount: 1499,
            firstChangedPage: 1500,
            lastChangedPage: 2000,
        });
    });

    it('refuses note actions on non-note-eligible shape annotations and reports refused deletes and undo/redo', async () => {
        const shapeComment = createAnnotationComment({
            id: 'shape-1',
            stableKey: 'ann:0:shape-1',
            subtype: 'Square',
            annotationKind: 'shape',
            kindLabel: 'Rectangle',
            text: 'Box text',
            hasNote: false,
        });
        const textBoxComment = createAnnotationComment({
            id: 'textbox-1',
            stableKey: 'ann:0:textbox-1',
            subtype: 'FreeText',
            annotationKind: 'text-box',
            kindLabel: 'Text box',
            text: 'Original box',
            hasNote: false,
        });
        const handleOpenAnnotationNote = vi.fn();
        const viewerPort = createAgentViewerPort();
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                annotationComments: ref([shapeComment, textBoxComment]),
                canUndo: ref(true),
                canRedo: ref(true),
                handleOpenAnnotationNote,
                pdfViewerRef: ref(viewerPort),
                handleDeleteAnnotationComment: vi.fn(async () => false),
                handleUndo: vi.fn(async () => false),
                handleRedo: vi.fn(async () => false),
            }),
        );

        await expect(agent.runAgentAction('annotation.open_note', {stableKey: shapeComment.stableKey})).rejects.toThrow(
            /does not support a separate note/iu,
        );
        await expect(agent.runAgentAction('annotation.open_note', {stableKey: textBoxComment.stableKey})).rejects.toThrow(
            /does not support a separate note/iu,
        );
        await expect(
            agent.runAgentAction('annotation.update_note', {
                stableKey: shapeComment.stableKey,
                text: 'Edited',
            }),
        ).rejects.toThrow(/does not support a separate note/iu);
        await expect(
            agent.runAgentAction('annotation.update_note', {
                stableKey: textBoxComment.stableKey,
                text: 'Edited box',
            }),
        ).resolves.toMatchObject({
            ok: true,
            updated: true,
        });
        expect(handleOpenAnnotationNote).not.toHaveBeenCalled();
        expect(viewerPort.updateAnnotationComment).toHaveBeenCalledWith(
            expect.objectContaining({stableKey: textBoxComment.stableKey}),
            'Edited box',
        );
        await expect(agent.runAgentAction('annotation.delete', {stableKey: shapeComment.stableKey})).rejects.toThrow(
            /could not be deleted/iu,
        );
        await expect(agent.runAgentAction('history.undo', {})).rejects.toThrow(/did not replay/iu);
        await expect(agent.runAgentAction('history.redo', {})).rejects.toThrow(/did not replay/iu);
    });
});
