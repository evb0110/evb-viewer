import { afterEach, describe, expect, it, vi } from 'vitest';
import { effectScope, ref } from 'vue';
import type { IShutdownSaveFlushResponse } from '@contracts/systemPlatformFeature';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import {
    preventBrowserUnloadWhenDirty,
    useShutdownSaveFlushReporting,
} from '@app/modules/workspace-shell/composables/useShutdownSaveFlushReporting';

const mocks = vi.hoisted(() => ({ info: vi.fn() }));

vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { info: mocks.info } }));

type TShutdownSaveFlushCallback = () => Promise<IShutdownSaveFlushResponse> | IShutdownSaveFlushResponse;

function createHarness(
    options: {
        dirty?: boolean;
        workingCopyPath?: string | null;
        flushAdditionalState?: () => Promise<void> | void;
    } = {},
) {
    let callback: TShutdownSaveFlushCallback | null = null;
    const unsubscribe = vi.fn();
    const onShutdownSaveFlushRequest = vi.fn((nextCallback: TShutdownSaveFlushCallback) => {
        callback = nextCallback;
        return unsubscribe;
    });
    const systemCapability = { onShutdownSaveFlushRequest };
    const workingCopyPath = ref<TDocumentRef | null>(
        options.workingCopyPath === undefined
            ? requireDocumentRef('/tmp/document-working-copy.pdf')
            : options.workingCopyPath === null
              ? null
              : requireDocumentRef(options.workingCopyPath),
    );
    const hasPendingUnsavedChanges = ref(options.dirty ?? true);
    const scope = effectScope();

    scope.run(() => {
        useShutdownSaveFlushReporting({
            workingCopyPath,
            hasPendingUnsavedChanges,
            ...(options.flushAdditionalState === undefined ? {} : { flushAdditionalState: options.flushAdditionalState }),
            systemCapability,
        });
    });

    return {
        hasPendingUnsavedChanges,
        scope,
        systemCapability,
        unsubscribe,
        workingCopyPath,
        invoke: async () => {
            expect(callback).toEqual(expect.any(Function));
            return callback ? await callback() : {};
        },
    };
}

describe('useShutdownSaveFlushReporting', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('requests the browser confirmation dialog only for dirty documents', () => {
        const dirtyEvent = new Event('beforeunload', { cancelable: true }) as BeforeUnloadEvent;

        expect(preventBrowserUnloadWhenDirty(dirtyEvent, true)).toBe(true);
        expect(dirtyEvent.defaultPrevented).toBe(true);

        const cleanEvent = new Event('beforeunload', { cancelable: true }) as BeforeUnloadEvent;
        expect(preventBrowserUnloadWhenDirty(cleanEvent, false)).toBe(false);
        expect(cleanEvent.defaultPrevented).toBe(false);
    });

    it('leaves a dirty working copy for checkpoint recovery during shutdown', async () => {
        const harness = createHarness();

        await expect(harness.invoke()).resolves.toEqual({ dirtyWorkingCopyPaths: ['/tmp/document-working-copy.pdf'] });
        expect(mocks.info).toHaveBeenCalledWith(
            'workspace',
            expect.stringContaining('checkpoint recovery'),
            expect.objectContaining({ workingCopyPath: '/tmp/document-working-copy.pdf' }),
        );

        harness.scope.stop();
    });

    it('flushes additional persistence even when the document is clean or unopened', async () => {
        const flushCleanState = vi.fn(async () => {});
        const cleanHarness = createHarness({
            dirty: false,
            flushAdditionalState: flushCleanState,
        });

        await expect(cleanHarness.invoke()).resolves.toEqual({});
        expect(flushCleanState).toHaveBeenCalledOnce();
        cleanHarness.scope.stop();

        const flushUnopenedState = vi.fn(async () => {});
        const unopenedHarness = createHarness({
            workingCopyPath: null,
            flushAdditionalState: flushUnopenedState,
        });

        await expect(unopenedHarness.invoke()).resolves.toEqual({});
        expect(flushUnopenedState).toHaveBeenCalledOnce();
        unopenedHarness.scope.stop();
    });
});
