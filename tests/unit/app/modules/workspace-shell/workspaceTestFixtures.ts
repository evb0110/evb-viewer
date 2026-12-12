import { vi } from 'vitest';
import { ref, type Ref } from 'vue';
import { pick } from 'es-toolkit/object';
import {
    getDocumentWorkspace,
    type IDocumentMutationFrontier,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { cast } from '@tests/helpers/cast';
import { requireDocumentRef } from '@contracts/documentRef';
import {
    createDefaultWorkspaceToolbarSnapshot,
    type IWorkspaceAutomationStateSnapshot,
    type IWorkspaceExpose,
} from '@app/types/workspaceExpose';

function createWorkspaceAutomationStateSnapshot(
    overrides: Partial<IWorkspaceAutomationStateSnapshot> = {},
): IWorkspaceAutomationStateSnapshot {
    return {
        documentIdentity: null,
        annotationComments: [],
        annotationCommentsStatus: 'ready',
        annotationInventory: null,
        annotationDirty: false,
        originalPath: null,
        sortedAnnotationNoteWindows: [],
        workingCopyPath: null,
        ...overrides,
    };
}

const COMMAND_NAME_PATTERN =
    /^(?:handle|set|pageOps|capture|restore|wait|run|read|create|comment|highlight|scroll|getAll|getDeleted|close)/u;

/** A workspace command surface whose every command is a spy resolving to true. */
export function createWorkspaceExposeFixture(
    overrides: Partial<IWorkspaceExpose> = {},
    hasPdf: IWorkspaceExpose['hasPdf'] = true,
): IWorkspaceExpose {
    const surface: Record<string, unknown> = {
        hasPdf,
        getToolbarSnapshot: () => createDefaultWorkspaceToolbarSnapshot(),
        getOpenFailure: () => null,
        getAutomationStateSnapshot: () => createWorkspaceAutomationStateSnapshot(),
        getWorkspaceDocumentRefs: () => ({
            sourceRef: null,
            workingCopyRef: null,
            requiresSaveAsOnFirstSave: false,
        }),
        ...overrides,
    };
    return cast<IWorkspaceExpose>(
        new Proxy(surface, {
            get(target, key) {
                if (typeof key === 'string' && !(key in target) && COMMAND_NAME_PATTERN.test(key)) {
                    target[key] = vi.fn(async () => true);
                }
                return target[key as string];
            },
        }),
    );
}

export interface IKeyboardEventFixtureOptions {
    key: string;
    code?: string;
    target?: EventTarget | IKeyboardEventTargetFixture | null;
    metaKey?: boolean;
    ctrlKey?: boolean;
    altKey?: boolean;
    shiftKey?: boolean;
    preventDefault?: () => void;
    stopPropagation?: () => void;
    stopImmediatePropagation?: () => void;
}

interface IKeyboardEventTargetFixture {
    closest?: (selector: string) => unknown;
    isContentEditable?: boolean;
    nodeName?: string;
}

export function createKeyboardEventFixture(options: IKeyboardEventFixtureOptions): KeyboardEvent {
    // The node test environment has no DOM KeyboardEvent constructor. These
    // listeners only read the fields below, so keep the boundary fixture small.
    const event = {
        type: 'keydown',
        key: options.key,
        code: options.code ?? options.key,
        target: options.target ?? null,
        metaKey: options.metaKey ?? false,
        ctrlKey: options.ctrlKey ?? false,
        altKey: options.altKey ?? false,
        shiftKey: options.shiftKey ?? false,
        bubbles: true,
        cancelable: true,
        preventDefault: options.preventDefault ?? (() => undefined),
        stopPropagation: options.stopPropagation ?? (() => undefined),
        stopImmediatePropagation: options.stopImmediatePropagation ?? (() => undefined),
    } as KeyboardEvent;

    return event;
}

const testDirtyFlags = new WeakMap<IWorkspaceDocumentController, Ref<boolean>>();

/** Stands in for a document host's mutation frontier, whose dirty state the test sets. */
export function bindTestDocumentFrontier(
    controller: IWorkspaceDocumentController,
    frontier: Partial<Omit<IDocumentMutationFrontier, 'isDirty'>> = {},
) {
    const flag = testDirtyFlags.get(controller) ?? ref(false);
    testDirtyFlags.set(controller, flag);
    controller.bindMutationFrontier({
        read: () => String(flag.value),
        // The workspace a test mounts stands in for the host's save and history.
        edit: () =>
            pick(getDocumentWorkspace(controller)?.getToolbarSnapshot() ?? createDefaultWorkspaceToolbarSnapshot(), [
                'canSave',
                'canUndo',
                'canRedo',
                'isMutationLocked',
                'isSaving',
                'isSavingAs',
                'isAnySaving',
                'isHistoryBusy',
            ]),
        prepare: async () => {},
        close: async () => {},
        ...frontier,
        isDirty: () => flag.value,
    });
}

/** Loads the controller's document, if it is only assigned, and sets how dirty its host reports it. */
export function setTestDocumentDirty(controller: IWorkspaceDocumentController, dirty: boolean) {
    if (!testDirtyFlags.has(controller)) {
        bindTestDocumentFrontier(controller);
    }
    const { identity } = controller.snapshot.value;
    if (controller.file.value.workingCopyPath === null && !identity.isDjvu) {
        controller.commitFile({
            originalPath: identity.originalPath,
            revisionInfo: identity.revisionInfo,
            workingCopyPath: identity.workingCopyPath ?? identity.documentRef ?? requireDocumentRef('/test/working.pdf'),
        });
    }
    testDirtyFlags.get(controller)!.value = dirty;
}
