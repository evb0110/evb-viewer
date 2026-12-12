import { describe, expect, it, vi } from 'vitest';
import { useWorkspaceCommandLedger } from '@app/modules/workspace-shell/composables/useWorkspaceCommandLedger';

function createDeferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise;
        reject = rejectPromise;
    });
    return {
        promise,
        reject,
        resolve,
    };
}

describe('useWorkspaceCommandLedger', () => {
    it('uses direct producer registration as the natural cross-source order', async () => {
        const ledger = useWorkspaceCommandLedger();
        const calls: string[] = [];
        for (const source of ['file', 'annotation', 'metadata'] as const) {
            ledger.registerCommand({
                source,
                undo: () => {
                    calls.push(`undo:${source}`);
                    return true;
                },
                cmd: () => {
                    calls.push(`redo:${source}`);
                    return true;
                },
            });
        }

        expect(ledger.nextUndoSource.value).toBe('metadata');
        await ledger.undoTimeline();
        await ledger.undoTimeline();
        await ledger.undoTimeline();
        await ledger.redoTimeline();
        await ledger.redoTimeline();
        await ledger.redoTimeline();
        expect(calls).toEqual(['undo:metadata', 'undo:annotation', 'undo:file', 'redo:file', 'redo:annotation', 'redo:metadata']);
    });

    it('forgets only the entries that own a removed id inside one source', async () => {
        const ledger = useWorkspaceCommandLedger();
        const undoFile = vi.fn(() => true);
        const undoForgotten = vi.fn(() => true);
        const undoKept = vi.fn(() => true);
        ledger.registerCommand({
            source: 'file',
            undo: undoFile,
            cmd: () => true,
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: undoForgotten,
            cmd: () => true,
            entityIds: ['shape-1'],
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: undoKept,
            cmd: () => true,
            entityIds: ['note-2'],
        });

        ledger.forgetSourceEntries('annotation', new Set(['shape-1']));

        expect(ledger.nextUndoSource.value).toBe('annotation');
        await ledger.undoTimeline();
        expect(undoKept).toHaveBeenCalledOnce();
        expect(ledger.nextUndoSource.value).toBe('file');
        await ledger.undoTimeline();
        expect(undoFile).toHaveBeenCalledOnce();
        expect(undoForgotten).not.toHaveBeenCalled();
        expect(ledger.canUndoTimeline.value).toBe(false);
    });

    it('keeps an undone survivor redoable when a forgotten entry precedes it', async () => {
        const ledger = useWorkspaceCommandLedger();
        const redoKept = vi.fn(() => true);
        ledger.registerCommand({
            source: 'annotation',
            undo: () => true,
            cmd: () => true,
            entityIds: ['shape-1'],
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: () => true,
            cmd: redoKept,
            entityIds: ['note-2'],
        });
        await ledger.undoTimeline();

        ledger.forgetSourceEntries('annotation', new Set(['shape-1']));

        expect(ledger.canUndoTimeline.value).toBe(false);
        expect(ledger.canRedoTimeline.value).toBe(true);
        await ledger.redoTimeline();
        expect(redoKept).toHaveBeenCalledOnce();
    });

    it('retires a stale command when its inverse reports no work', async () => {
        const ledger = useWorkspaceCommandLedger();
        ledger.registerCommand({
            source: 'annotation',
            undo: () => false,
            cmd: () => true,
        });

        expect(await ledger.undoTimeline()).toBe(false);
        expect(ledger.nextUndoSource.value).toBeNull();
    });

    it('enforces one cross-source byte budget', async () => {
        const ledger = useWorkspaceCommandLedger();
        const undo = vi.fn(() => true);
        ledger.registerCommand({
            source: 'annotation',
            undo,
            cmd: () => true,
            estimatedBytes: 20 * 1024 * 1024,
        });
        ledger.registerCommand({
            source: 'file',
            undo,
            cmd: () => true,
            estimatedBytes: 20 * 1024 * 1024,
        });

        expect(await ledger.undoTimeline()).toBe(true);
        expect(ledger.canUndoTimeline.value).toBe(false);
        expect(undo).toHaveBeenCalledOnce();
    });

    it('keeps the newest command undoable when it alone exceeds the byte budget', async () => {
        const ledger = useWorkspaceCommandLedger();
        const undo = vi.fn(() => true);
        ledger.registerCommand({
            source: 'file',
            undo,
            cmd: () => true,
            estimatedBytes: 64 * 1024 * 1024,
        });

        expect(ledger.canUndoTimeline.value).toBe(true);
        expect(ledger.nextUndoSource.value).toBe('file');
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(undo).toHaveBeenCalledOnce();
    });
});

describe('useWorkspaceCommandLedger pruning during an in-flight command', () => {
    it('does not skip a survivor when the pending undo target is forgotten mid-flight', async () => {
        const ledger = useWorkspaceCommandLedger();
        const undoFile = vi.fn(() => true);
        const forgottenUndo = createDeferred<boolean>();
        ledger.registerCommand({
            source: 'file',
            undo: undoFile,
            cmd: () => true,
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: () => forgottenUndo.promise,
            cmd: () => true,
            entityIds: ['shape-1'],
        });

        const pendingUndo = ledger.undoTimeline();
        ledger.forgetSourceEntries('annotation', new Set(['shape-1']));
        forgottenUndo.resolve(true);

        await expect(pendingUndo).resolves.toBe(true);
        expect(ledger.nextUndoSource.value).toBe('file');
        expect(ledger.canRedoTimeline.value).toBe(false);
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(undoFile).toHaveBeenCalledOnce();
        expect(ledger.canUndoTimeline.value).toBe(false);
    });

    it('stays empty when a full reset lands during a pending undo', async () => {
        const ledger = useWorkspaceCommandLedger();
        const undoFile = vi.fn(() => true);
        const annotationUndo = createDeferred<boolean>();
        ledger.registerCommand({
            source: 'file',
            undo: undoFile,
            cmd: () => true,
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: () => annotationUndo.promise,
            cmd: () => true,
            entityIds: ['shape-1'],
        });

        const pendingUndo = ledger.undoTimeline();
        ledger.resetSource();
        annotationUndo.resolve(true);

        await expect(pendingUndo).resolves.toBe(true);
        expect(ledger.canUndoTimeline.value).toBe(false);
        expect(ledger.canRedoTimeline.value).toBe(false);
        expect(ledger.nextUndoSource.value).toBeNull();
        expect(ledger.nextRedoSource.value).toBeNull();
        await expect(ledger.undoTimeline()).resolves.toBe(false);
        await expect(ledger.redoTimeline()).resolves.toBe(false);
        expect(undoFile).not.toHaveBeenCalled();

        const undoNext = vi.fn(() => true);
        ledger.registerCommand({
            source: 'metadata',
            undo: undoNext,
            cmd: () => true,
        });

        expect(ledger.nextUndoSource.value).toBe('metadata');
        expect(ledger.canRedoTimeline.value).toBe(false);
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(undoNext).toHaveBeenCalledOnce();
        expect(ledger.canUndoTimeline.value).toBe(false);
    });

    it('keeps a rejected undo target retryable at its rebased position', async () => {
        const ledger = useWorkspaceCommandLedger();
        const undoFile = vi.fn(() => true);
        const firstAttempt = createDeferred<boolean>();
        let attempts = 0;
        const undoSurvivor = vi.fn(() => {
            attempts += 1;
            return attempts === 1 ? firstAttempt.promise : true;
        });
        ledger.registerCommand({
            source: 'file',
            undo: undoFile,
            cmd: () => true,
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: () => true,
            cmd: () => true,
            entityIds: ['shape-1'],
        });
        ledger.registerCommand({
            source: 'annotation',
            undo: undoSurvivor,
            cmd: () => true,
            entityIds: ['note-2'],
        });

        const pendingUndo = ledger.undoTimeline();
        ledger.forgetSourceEntries('annotation', new Set(['shape-1']));
        firstAttempt.reject(new Error('annotation replay failed'));

        await expect(pendingUndo).rejects.toThrow('annotation replay failed');
        expect(ledger.nextUndoSource.value).toBe('annotation');
        expect(ledger.canRedoTimeline.value).toBe(false);
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(undoSurvivor).toHaveBeenCalledTimes(2);
        expect(ledger.nextUndoSource.value).toBe('file');
        await expect(ledger.undoTimeline()).resolves.toBe(true);
        expect(undoFile).toHaveBeenCalledOnce();
    });
});
