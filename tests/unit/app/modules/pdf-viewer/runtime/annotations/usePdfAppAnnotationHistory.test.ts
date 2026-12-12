import { afterEach, describe, expect, it, vi } from 'vitest';
import { usePdfAppAnnotationHistory } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAppAnnotationHistory';
import { useWorkspaceCommandLedger } from '@app/modules/workspace-shell/composables/useWorkspaceCommandLedger';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';

describe('usePdfAppAnnotationHistory', () => {
    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('transfers a canonical create command into the workspace stack on first attach', async () => {
        const ledger = useWorkspaceCommandLedger();
        let present = true;
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: vi.fn(),
            markModified: vi.fn(),
        });

        history.registerCommand({
            annotationIds: [asAnnotationId('canonical-shape')],
            cmd: () => {
                present = true;
            },
            undo: () => {
                present = false;
            },
        });
        history.setWorkspaceCommandSink({
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });

        expect(ledger.canUndoTimeline.value).toBe(true);
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(present).toBe(false);
        expect(ledger.canRedoTimeline.value).toBe(true);
        await expect(ledger.redoTimeline()).resolves.toBe(true);
        expect(present).toBe(true);
    });

    it('keeps the workspace command across a renderer target swap', async () => {
        const ledger = useWorkspaceCommandLedger();
        let present = true;
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: vi.fn(),
            markModified: vi.fn(),
        });
        const sink = {
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        };

        history.setWorkspaceCommandSink(sink);
        history.registerCommand({
            cmd: () => {
                present = true;
            },
            undo: () => {
                present = false;
            },
        });
        history.setWorkspaceCommandSink(null);
        history.setWorkspaceCommandSink(sink);

        expect(ledger.canUndoTimeline.value).toBe(true);
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(present).toBe(false);
    });

    it('restores local stacks when history trimming throws after a command applies', () => {
        const state = ['applied'];
        const trimFailure = new Error('history size read failed');
        let failSizeRead = false;
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: vi.fn(),
            markModified: vi.fn(),
        });
        const command = {
            cmd: () => state.push('applied'),
            undo: (registerFailureRollback?: (rollback: () => void) => void) => {
                state.pop();
                registerFailureRollback?.(() => state.push('applied'));
            },
            get estimatedBytes() {
                if (failSizeRead) {
                    throw trimFailure;
                }
                return 1024;
            },
        };
        history.registerExecutorCommand(command);
        failSizeRead = true;

        let received: unknown;
        try {
            history.undo();
        } catch (error) {
            received = error;
        }

        expect(received).toBe(trimFailure);
        expect(state).toEqual(['applied']);
        expect(history.canUndo.value).toBe(true);
        expect(history.canRedo.value).toBe(false);

        failSizeRead = false;
        expect(history.undo()).toBe(true);
        expect(state).toEqual([]);
        expect(history.canUndo.value).toBe(false);
        expect(history.canRedo.value).toBe(true);
    });

    it('keeps a failed redo available until its command succeeds', () => {
        let rejectRedo = true;
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: () => {},
            markModified: vi.fn(),
        });
        history.registerCommand({
            undo: vi.fn(),
            cmd: () => {
                if (rejectRedo) {
                    throw new Error('identity conflict');
                }
            },
        });
        history.undo();

        expect(() => history.redo()).toThrow('identity conflict');
        expect(history.canUndo.value).toBe(false);
        expect(history.canRedo.value).toBe(true);

        rejectRedo = false;
        expect(history.redo()).toBe(true);
        expect(history.canUndo.value).toBe(true);
        expect(history.canRedo.value).toBe(false);
    });

    it('groups canonical and executor commands into one user-visible history step', () => {
        const calls: string[] = [];
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: () => {},
            markModified: vi.fn(),
        });

        history.runTransaction(() => {
            history.registerExecutorCommand({
                cmd: () => calls.push('executor-redo'),
                undo: () => calls.push('executor-undo'),
            });
            history.registerCommand({
                cmd: () => calls.push('canonical-redo'),
                undo: () => calls.push('canonical-undo'),
            });
        });

        expect(history.undo()).toBe(true);
        expect(history.canUndo.value).toBe(false);
        expect(calls).toEqual(['canonical-undo', 'executor-undo']);
        expect(history.redo()).toBe(true);
        expect(calls).toEqual(['canonical-undo', 'executor-undo', 'executor-redo', 'canonical-redo']);
    });

    it('compensates a transaction redo that fails before or after its child effect', () => {
        const state = ['first', 'second'];
        const beforeFailure = new Error('second redo failed before mutation');
        const afterFailure = new Error('second redo failed after mutation');
        let failureTiming: 'before' | 'after' | null = 'before';
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: () => {},
            markModified: vi.fn(),
        });
        history.runTransaction(() => {
            history.registerCommand({
                cmd: () => state.push('first'),
                undo: () => state.pop(),
            });
            history.registerCommand({
                cmd: (registerFailureRollback) => {
                    if (failureTiming === 'before') {
                        throw beforeFailure;
                    }
                    state.push('second');
                    registerFailureRollback?.(() => state.pop());
                    if (failureTiming === 'after') {
                        throw afterFailure;
                    }
                },
                undo: () => state.pop(),
            });
        });
        history.undo();
        expect(state).toEqual([]);

        let received: unknown;
        try {
            history.redo();
        } catch (error) {
            received = error;
        }
        expect(received).toBe(beforeFailure);
        expect(state).toEqual([]);
        expect(history.canRedo.value).toBe(true);

        failureTiming = 'after';
        received = undefined;
        try {
            history.redo();
        } catch (error) {
            received = error;
        }
        expect(received).toBe(afterFailure);
        expect(state).toEqual([]);
        expect(history.canRedo.value).toBe(true);

        failureTiming = null;
        expect(history.redo()).toBe(true);
        expect(state).toEqual(['first', 'second']);
    });

    it('removes hard-forgotten annotation commands from the real workspace ledger', () => {
        const ledger = useWorkspaceCommandLedger();
        const forgottenId = asAnnotationId('forgotten-annotation');
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: vi.fn(),
            markModified: vi.fn(),
        });
        ledger.registerCommand({
            source: 'file',
            undo: () => true,
            cmd: () => true,
        });
        history.setWorkspaceCommandSink({
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });
        history.registerCommand({
            undo: vi.fn(),
            cmd: vi.fn(),
            annotationIds: [forgottenId],
        });

        expect(ledger.nextUndoSource.value).toBe('annotation');
        history.forgetCommands(new Set([forgottenId]));
        expect(ledger.nextUndoSource.value).toBe('file');
        expect(ledger.canRedoTimeline.value).toBe(false);
    });

    it('keeps unrelated annotation history undoable when one shape is hard-forgotten', async () => {
        const ledger = useWorkspaceCommandLedger();
        const forgottenId = asAnnotationId('replaced-shape');
        const keptId = asAnnotationId('sticky-note');
        const forgottenUndo = vi.fn();
        const forgottenRedo = vi.fn();
        const keptUndo = vi.fn();
        const keptRedo = vi.fn();
        const undoFile = vi.fn(() => true);
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: vi.fn(),
            markModified: vi.fn(),
        });
        ledger.registerCommand({
            source: 'file',
            undo: undoFile,
            cmd: () => true,
        });
        history.setWorkspaceCommandSink({
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });
        history.registerCommand({
            undo: forgottenUndo,
            cmd: forgottenRedo,
            annotationIds: [forgottenId],
        });
        history.registerCommand({
            undo: keptUndo,
            cmd: keptRedo,
            annotationIds: [keptId],
        });

        history.forgetCommands(new Set([forgottenId]));

        expect(ledger.nextUndoSource.value).toBe('annotation');
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(keptUndo).toHaveBeenCalledOnce();
        await expect(ledger.redoTimeline()).resolves.toBe(true);
        expect(keptRedo).toHaveBeenCalledOnce();
        await ledger.undoTimeline();
        await ledger.undoTimeline();
        expect(undoFile).toHaveBeenCalledOnce();
        expect(ledger.canUndoTimeline.value).toBe(false);
        expect(forgottenUndo).not.toHaveBeenCalled();
        expect(forgottenRedo).not.toHaveBeenCalled();
    });

    it('drops a multi-shape annotation command when any one of its shapes is forgotten', async () => {
        const ledger = useWorkspaceCommandLedger();
        const forgottenId = asAnnotationId('replaced-shape');
        const survivingId = asAnnotationId('surviving-shape');
        const pairedUndo = vi.fn();
        const history = usePdfAppAnnotationHistory({
            emitAnnotationState: vi.fn(),
            markModified: vi.fn(),
        });
        history.setWorkspaceCommandSink({
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });
        history.registerCommand({
            undo: pairedUndo,
            cmd: vi.fn(),
            annotationIds: [forgottenId, survivingId],
        });

        history.forgetCommands(new Set([forgottenId]));

        expect(ledger.canUndoTimeline.value).toBe(false);
        await expect(ledger.undoTimeline()).resolves.toBe(false);
        expect(pairedUndo).not.toHaveBeenCalled();
    });
});
