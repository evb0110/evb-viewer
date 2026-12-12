import { readFile } from 'node:fs/promises';
import { describe, expect, it, vi } from 'vitest';
import {
    openCommandCancellationScope,
    registerCommandCancelHandler,
    trackCommandExitProof,
} from '@electron/native-tools/commandCancellationScope';

describe('command cancellation scope', () => {
    it('keeps a failed exit proof visible for the lifetime of the canceled job', async () => {
        const scope = openCommandCancellationScope();
        const exit = Promise.withResolvers<boolean>();
        const unregister = registerCommandCancelHandler(scope.name, () => exit.promise);
        try {
            expect(scope.cancel()).toBe(true);
            unregister();
            exit.resolve(false);
            await exit.promise;
            await expect(scope.cancelAndWait()).resolves.toBe(false);
        } finally {
            unregister();
            scope.close();
        }
    });

    it('deduplicates a proof shared by active and already-stopping stages', async () => {
        const scope = openCommandCancellationScope();
        const exit = Promise.withResolvers<boolean>();
        const observe = vi.spyOn(exit.promise, 'then');
        const unregister = registerCommandCancelHandler(scope.name, () => exit.promise);
        try {
            trackCommandExitProof(scope.name, exit.promise);
            trackCommandExitProof(scope.name, exit.promise);
            const cancel = scope.cancelAndWait();
            expect(scope.signal.aborted).toBe(true);
            expect(observe).toHaveBeenCalledTimes(2); // One registry observer and one wait.
            exit.resolve(true);
            await expect(cancel).resolves.toBe(true);
        } finally {
            unregister();
            scope.close();
        }
    });

    it('keeps the subprocess runner independent of WASM clients', async () => {
        const source = await readFile(new URL('../../../electron/native-tools/runNativeCommand.ts', import.meta.url), 'utf8');
        expect(source).not.toMatch(/(?:pdfPageOps|qpdfWasm)WorkerClient/u);
    });
});
