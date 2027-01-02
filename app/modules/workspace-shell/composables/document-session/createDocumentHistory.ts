import {
    invertPageIdentityDelta,
    getPageIdentityDeltaNextPageCount,
    mapPageNumberThroughPageIdentityDelta,
    type IPageIdentityDelta,
} from '@contracts/electronApiPageOps';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPdfSource } from '@app/types/pdfUi';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IDocumentsFileIoCapability, IDocumentsWorkingCopyCapability } from '@contracts/electronApiDocuments';
import type { IDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { IWorkspaceCommandSink } from '@app/types/workspaceCommand';
import type { TPdfDocumentAnnotations } from '@app/modules/pdf-viewer/public/annotations';

export interface IPdfLoadedState {
    pdfData: Uint8Array | null;
    pdfSrc: TPdfSource;
}

/**
 * One undoable change of the document's bytes, between two revisions its working copy keeps. Undo and redo make
 * one of them current again; nothing is copied.
 */
interface IFileCommand {
    id: string;
    before: TDocumentRevisionToken;
    after: TDocumentRevisionToken;
    beforeState: object;
    afterState: object;
    pageIdentityDelta?: IPageIdentityDelta;
}

interface IApplyLoadedPdfStateOptions {
    markDirty?: boolean;
    preserveHistory?: boolean;
    previousPath?: TDocumentRef | null;
    beforeSourceCommit?: (revision: TDocumentRevisionToken | null) => Promise<(() => void) | undefined>;
    isCurrent?: (() => boolean) | undefined;
}

type TDocumentHistoryWorkingCopyDeps = Pick<
    IDocumentsWorkingCopyCapability,
    'cleanupFile' | 'restoreDocumentRevision' | 'retainDocumentRevisions'
>;

export interface IHistoryRevisionSwapOptions {
    documentAnnotations?: () => TPdfDocumentAnnotations;
    mapPageIdentity?: (delta: IPageIdentityDelta, checkpoint?: string) => void;
    prepareHistoryRevisionSwap?: (
        revision: TDocumentRevisionToken,
        delta: IPageIdentityDelta | undefined,
        checkpoint?: string,
    ) => Promise<(() => void) | undefined>;
}

interface ICreateDocumentHistoryDeps extends IHistoryRevisionSwapOptions {
    applyLoadedPdfState: (
        path: TDocumentRef,
        nextState: IPdfLoadedState,
        options?: IApplyLoadedPdfStateOptions,
    ) => Promise<boolean | undefined>;
    documentFiles: () => Pick<IDocumentsFileIoCapability, 'getDocumentRevision'>;
    documentWorkingCopy: () => TDocumentHistoryWorkingCopyDeps;
    /** The controller's open and logical document: work applies only in the document it began in; a replay, only outside an open it did not start. */
    readOpenTransactionId: () => string | null;
    readDocumentSessionKey: () => string | null;
    readPdfStateFromPath: (path: TDocumentRef) => Promise<IPdfLoadedState>;
}

// Retain 20 file states, so at most 19 page-operation transitions can be
// undone. A batched page operation contributes one state after it succeeds.
// The working copy keeps exactly the revisions these states name.
const MAX_HISTORY_ENTRIES = 20;

export function createDocumentHistory(state: IDocumentSessionState, deps: ICreateDocumentHistoryDeps) {
    const commands = shallowRef<IFileCommand[]>([]);
    const currentFileState = shallowRef<object>({});
    let savedFileState = currentFileState.value;
    let currentCheckpoint: TDocumentRevisionToken | null = null;
    let stagedBaseline: TDocumentRevisionToken | null = null;
    const fileHistoryMutationVersion = ref(0);
    let workspaceCommandSink: IWorkspaceCommandSink | null = null;
    let mutationHistoryBaselineStaging: Promise<boolean> | null = null;

    function setWorkspaceCommandSink(sink: IWorkspaceCommandSink | null) {
        workspaceCommandSink = sink;
    }

    /** Tells the working copy which revisions history names; it lets the others go. */
    function retainRevisions() {
        const path = state.workingCopyPath.value;
        if (!path) {
            return;
        }
        const revisions = new Set([
            ...commands.value.flatMap((command) => [command.before, command.after]),
            ...[currentCheckpoint, stagedBaseline].filter((revision) => revision !== null),
        ]);
        deps.documentWorkingCopy()
            .retainDocumentRevisions(path, [...revisions])
            .catch((error: unknown) => {
                BrowserLogger.warn('pdf-file', 'Failed to retain the undo revisions', { path, error });
            });
    }

    function clearHistory() {
        workspaceCommandSink?.reset('file');
        commands.value = [];
        currentCheckpoint = stagedBaseline = null;
        retainRevisions();
    }

    /** History starts over at the revision the document has now. */
    function resetHistory(options?: { isCurrent?: (() => boolean) | undefined }) {
        if (options?.isCurrent?.() === false) {
            return Promise.resolve(false);
        }
        clearHistory();
        currentFileState.value = {};
        savedFileState = currentFileState.value;
        currentCheckpoint = state.documentRevisionToken.value;
        return Promise.resolve(true);
    }

    function syncDirtyFromHistory() {
        state.isDirty.value = state.recoveryDirtyBaseline.value || currentFileState.value !== savedFileState;
    }

    async function cleanupPreviousWorkingCopy(path: TDocumentRef, nextPath: TDocumentRef) {
        if (path === nextPath) {
            return;
        }

        try {
            await deps.documentWorkingCopy().cleanupFile(path);
        } catch (cleanupError) {
            BrowserLogger.warn('pdf-file', 'Failed to cleanup previous working copy', {
                path,
                error: cleanupError,
            });
        }
    }

    function captureHistoryCleanState() {
        const frontier = currentFileState.value;
        const session = deps.readDocumentSessionKey();
        return () => {
            if (session === deps.readDocumentSessionKey()) {
                savedFileState = frontier;
                state.recoveryDirtyBaseline.value = false;
                if (currentFileState.value === frontier) {
                    currentCheckpoint = stagedBaseline = null;
                    retainRevisions();
                }
                syncDirtyFromHistory();
            }
            return Promise.resolve();
        };
    }

    /** The revision a mutation is about to replace becomes the `before` of its history entry. */
    async function stageHistoryBaselineForMutation() {
        const path = state.workingCopyPath.value;
        if (!path) {
            return false;
        }
        const session = deps.readDocumentSessionKey();
        const { token } = await deps.documentFiles().getDocumentRevision(path);
        if (
            !state.isActiveWorkingCopy(path) ||
            session !== deps.readDocumentSessionKey() ||
            (state.documentRevisionToken.value !== null && state.documentRevisionToken.value !== token)
        ) {
            return false;
        }
        stagedBaseline = token;
        retainRevisions();
        return true;
    }

    async function ensureHistoryBaselineForMutation() {
        if (mutationHistoryBaselineStaging) {
            return mutationHistoryBaselineStaging;
        }

        const staging = stageHistoryBaselineForMutation().catch((error: unknown) => {
            BrowserLogger.warn('pdf-file', 'Failed to stage mutation history baseline', {
                path: state.workingCopyPath.value,
                error,
            });
            return false;
        });
        mutationHistoryBaselineStaging = staging;
        try {
            return await staging;
        } finally {
            if (mutationHistoryBaselineStaging === staging) {
                mutationHistoryBaselineStaging = null;
            }
        }
    }

    async function reloadWorkingCopyRevision() {
        const path = state.workingCopyPath.value;
        if (!path) {
            return false;
        }
        const nextState = await deps.readPdfStateFromPath(path);
        return (
            state.isActiveWorkingCopy(path) &&
            (await deps.applyLoadedPdfState(path, nextState, {
                preserveHistory: true,
                isCurrent: () => state.isActiveWorkingCopy(path),
            })) !== false
        );
    }

    /** The revision a byte mutation wrote becomes a history entry; returns the job that loads it, or null. */
    async function reloadWorkingCopyIntoHistory(opts?: {
        pageIdentityDelta?: IPageIdentityDelta;
        beforePageIdentityMap?: () => (() => void) | undefined;
    }) {
        const path = state.workingCopyPath.value;
        if (!path) {
            return null;
        }
        const nextState = await deps.readPdfStateFromPath(path);
        if (!state.isActiveWorkingCopy(path)) {
            return null;
        }
        const revision = await deps.documentFiles().getDocumentRevision(path);
        const commandId = state.isActiveWorkingCopy(path) ? pushHistoryEntry(revision.token, opts?.pageIdentityDelta) : null;
        if (!commandId) {
            return null;
        }
        const afterPageIdentityMap = opts?.beforePageIdentityMap?.();
        if (opts?.pageIdentityDelta) {
            deps.mapPageIdentity?.(opts.pageIdentityDelta, commandId);
        }
        afterPageIdentityMap?.();
        state.documentRevisionInfo.value = revision;
        state.pdfData.value = nextState.pdfData;
        return state.publishPdfSource(nextState.pdfSrc, 'reload');
    }

    function pushHistoryEntry(after: TDocumentRevisionToken, pageIdentityDelta?: IPageIdentityDelta) {
        const before = stagedBaseline ?? currentCheckpoint;
        if (!before || !workspaceCommandSink) {
            return null;
        }
        const command: IFileCommand = {
            id: crypto.randomUUID(),
            before,
            after,
            beforeState: currentFileState.value,
            afterState: {},
            ...(pageIdentityDelta ? { pageIdentityDelta } : {}),
        };
        currentCheckpoint = after;
        stagedBaseline = null;
        commands.value = [...commands.value, command];
        const store = deps.documentAnnotations?.().application.value.store;
        const releaseAnnotations = store?.retainHistoryTargets();
        // A page operation's Undo shows the annotations as they were right before it, its Redo as they were
        // right after it: each swaps the current state with the one the other side left.
        const pageStore = pageIdentityDelta ? store : undefined;
        let otherAnnotations = pageStore?.snapshotState();
        if (pageIdentityDelta) {
            pageStore?.remapPages(pageIdentityDelta);
        }
        const swapAnnotations = () => {
            if (pageStore && otherAnnotations) {
                otherAnnotations = pageStore.exchangeState(otherAnnotations);
            }
        };
        const replay = async (direction: 'undo' | 'redo') => {
            const restored = await restoreRevision(
                direction === 'undo' ? before : after,
                direction === 'undo' && pageIdentityDelta ? invertPageIdentityDelta(pageIdentityDelta) : pageIdentityDelta,
                swapAnnotations,
                command.id,
            );
            if (restored) {
                currentFileState.value = direction === 'undo' ? command.beforeState : command.afterState;
                currentCheckpoint = direction === 'undo' ? before : after;
                stagedBaseline = null;
                syncDirtyFromHistory();
            }
            return restored;
        };
        workspaceCommandSink.register({
            source: 'file',
            entityIds: [command.id],
            undo: () => replay('undo'),
            cmd: () => replay('redo'),
            onDiscard: () => {
                releaseAnnotations?.();
                commands.value = commands.value.filter((retained) => retained !== command);
                retainRevisions();
            },
        });
        currentFileState.value = command.afterState;
        while (commands.value.length > 1 && commands.value.length >= MAX_HISTORY_ENTRIES) {
            workspaceCommandSink.forget('file', new Set([commands.value[0]!.id]));
        }
        retainRevisions();
        fileHistoryMutationVersion.value += 1;
        syncDirtyFromHistory();
        return command.id;
    }

    /** Makes `revision` current in the working copy and shows it: undo or redo, without a copy. */
    async function restoreRevision(
        revision: TDocumentRevisionToken,
        delta?: IPageIdentityDelta,
        applyAnnotations?: () => void,
        checkpoint?: string,
    ) {
        const session = deps.readDocumentSessionKey();
        const openTransactionId = deps.readOpenTransactionId();
        const canApplyRestore = () => session === deps.readDocumentSessionKey() && deps.readOpenTransactionId() === openTransactionId;
        const path = state.workingCopyPath.value;
        if (!path || !canApplyRestore()) {
            return false;
        }
        const expected = state.documentRevisionToken.value;
        await deps
            .documentWorkingCopy()
            .restoreDocumentRevision(path, revision, expected ? { expectedDocumentRevisionToken: expected } : undefined);
        if (!canApplyRestore()) {
            return false;
        }
        const nextState = await deps.readPdfStateFromPath(path);
        if (!canApplyRestore()) {
            return false;
        }
        return (
            (await deps.applyLoadedPdfState(path, nextState, {
                preserveHistory: true,
                isCurrent: canApplyRestore,
                beforeSourceCommit: async (token) => {
                    const commit = token ? await deps.prepareHistoryRevisionSwap?.(token, delta, checkpoint) : undefined;
                    return () => {
                        commit?.();
                        applyAnnotations?.();
                    };
                },
            })) !== false
        );
    }

    function mapHistoryPage(direction: 'undo' | 'redo', page: number) {
        const command = commands.value.find(
            (entry) => (direction === 'undo' ? entry.afterState : entry.beforeState) === currentFileState.value,
        );
        const delta =
            direction === 'undo' && command?.pageIdentityDelta
                ? invertPageIdentityDelta(command.pageIdentityDelta)
                : command?.pageIdentityDelta;
        return delta
            ? (mapPageNumberThroughPageIdentityDelta(delta, requirePageNumber(page)) ??
                  Math.max(1, Math.min(page, getPageIdentityDeltaNextPageCount(delta) ?? page)))
            : page;
    }

    function resetCommandSink() {
        workspaceCommandSink?.reset();
    }

    function getHistoryDebugState() {
        return {
            retainedFileCommandCount: commands.value.length,
            isFileStateSaved: currentFileState.value === savedFileState,
        };
    }

    return {
        captureHistoryCleanState,
        cleanupPreviousWorkingCopy,
        clearHistory,
        ensureHistoryBaselineForMutation,
        fileHistoryMutationVersion,
        getHistoryDebugState,
        mapHistoryPage,
        resetCommandSink,
        pushHistoryEntry,
        reloadWorkingCopyIntoHistory,
        reloadWorkingCopyRevision,
        resetHistory,
        setWorkspaceCommandSink,
        syncDirtyFromHistory,
    };
}
