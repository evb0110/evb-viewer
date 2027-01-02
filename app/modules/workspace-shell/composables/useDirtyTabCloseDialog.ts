import type { InjectionKey } from 'vue';
import type { TDocumentInstanceId } from '@contracts/documentInstanceId';
import { isWhiteboardDocument } from '@pdf-core/whiteboard';
import {
    describeTabDocument,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

interface IDirtyCloseKind {
    canSave: boolean;
    hasReviewDrafts: boolean;
}

interface IUseDirtyTabCloseDialogDeps {
    getSession: (tabId: string) => IWorkspaceDocumentController | null;
    getDirtyCloseKind?: (session: IWorkspaceDocumentController) => IDirtyCloseKind;
}

export type TDirtyCloseDecision = 'save' | 'discard' | 'cancel';
export type TDirtyTabCloseConfirmation = (tabId: string) => Promise<TDirtyCloseDecision>;

export const dirtyTabCloseConfirmationKey: InjectionKey<TDirtyTabCloseConfirmation> = Symbol('dirty-tab-close-confirmation');

interface IDirtyTabCloseTarget {
    id: string;
    documentInstanceId: TDocumentInstanceId | null;
    name: string | null;
    canSave: boolean;
    hasReviewDrafts: boolean;
}

export const useDirtyTabCloseDialog = (deps: IUseDirtyTabCloseDialogDeps) => {
    const { t } = useTypedI18n();
    const dirtyTabCloseDialogOpen = ref(false);
    const dirtyTabCloseTarget = shallowRef<IDirtyTabCloseTarget | null>(null);
    let dirtyTabCloseDialogResolver: ((decision: TDirtyCloseDecision) => void) | null = null;

    const dirtyTabCloseTargetName = computed(() => dirtyTabCloseTarget.value?.name ?? t('tabs.newTab'));
    const dirtyTabCloseCanSave = computed(() => dirtyTabCloseTarget.value?.canSave ?? true);
    const dirtyTabCloseHasReviewDrafts = computed(() => dirtyTabCloseTarget.value?.hasReviewDrafts ?? false);

    function readTargetInstanceId(tabId: string) {
        return deps.getSession(tabId)?.snapshot.value.identity.documentInstanceId ?? null;
    }

    function resolveDirtyTabCloseDialog(decision: TDirtyCloseDecision | boolean) {
        const resolver = dirtyTabCloseDialogResolver;
        dirtyTabCloseDialogResolver = null;
        dirtyTabCloseDialogOpen.value = false;
        if (resolver) {
            resolver(typeof decision === 'boolean' ? (decision ? 'discard' : 'cancel') : decision);
        }
    }

    function requestDirtyTabCloseConfirmation(tabId: string) {
        if (dirtyTabCloseDialogResolver) {
            resolveDirtyTabCloseDialog(false);
        }
        const session = deps.getSession(tabId);
        if (!session) {
            return Promise.resolve<TDirtyCloseDecision>('cancel');
        }
        const { canSave, hasReviewDrafts } = deps.getDirtyCloseKind?.(session) ?? { canSave: true, hasReviewDrafts: false };
        // A whiteboard keeps its strokes without asking, unless it also holds unapplied Text Review edits.
        if (isWhiteboardDocument(session.snapshot.value.identity) && !hasReviewDrafts) {
            return Promise.resolve<TDirtyCloseDecision>('save');
        }
        dirtyTabCloseTarget.value = {
            id: tabId,
            documentInstanceId: session.snapshot.value.identity.documentInstanceId,
            name: describeTabDocument(session.snapshot.value).fileName,
            canSave,
            hasReviewDrafts,
        };
        const confirmation = new Promise<TDirtyCloseDecision>((resolve) => {
            dirtyTabCloseDialogResolver = resolve;
        });
        dirtyTabCloseDialogOpen.value = true;
        return confirmation;
    }

    if (getCurrentInstance()) {
        provide(dirtyTabCloseConfirmationKey, requestDirtyTabCloseConfirmation);
    }

    // The prompt names one document. If the tab closes or now holds another
    // document, the question no longer applies.
    watch(
        () => {
            const target = dirtyTabCloseTarget.value;
            return target ? deps.getSession(target.id) !== null && readTargetInstanceId(target.id) === target.documentInstanceId : true;
        },
        (current) => {
            if (!current && dirtyTabCloseDialogResolver) {
                resolveDirtyTabCloseDialog(false);
            }
        },
    );

    if (getCurrentScope()) {
        onScopeDispose(() => {
            resolveDirtyTabCloseDialog(false);
        });
    }

    return {
        dirtyTabCloseDialogOpen,
        dirtyTabCloseTargetName,
        dirtyTabCloseCanSave,
        dirtyTabCloseHasReviewDrafts,
        requestDirtyTabCloseConfirmation,
        resolveDirtyTabCloseDialog,
    };
};
