import { afterEach, describe, expect, it, vi } from 'vitest';
import { BROWSER_CAPABILITY_TIER_SUPPORT, resolveBrowserCapabilityTier } from '@app/platform/browser/browserCapabilityTier';

interface IRuntimeShape {
    hasOpenPicker: boolean;
    hasSavePicker: boolean;
    hasIndexedDb: boolean;
}

const RUNTIME_SHAPES: readonly IRuntimeShape[] = [
    {
        hasOpenPicker: true,
        hasSavePicker: true,
        hasIndexedDb: true,
    },
    {
        hasOpenPicker: true,
        hasSavePicker: true,
        hasIndexedDb: false,
    },
    {
        hasOpenPicker: true,
        hasSavePicker: false,
        hasIndexedDb: true,
    },
    {
        hasOpenPicker: true,
        hasSavePicker: false,
        hasIndexedDb: false,
    },
    {
        hasOpenPicker: false,
        hasSavePicker: true,
        hasIndexedDb: true,
    },
    {
        hasOpenPicker: false,
        hasSavePicker: true,
        hasIndexedDb: false,
    },
    {
        hasOpenPicker: false,
        hasSavePicker: false,
        hasIndexedDb: true,
    },
    {
        hasOpenPicker: false,
        hasSavePicker: false,
        hasIndexedDb: false,
    },
];

function stubRuntime(shape: IRuntimeShape) {
    const receivers: unknown[] = [];
    const pickerWindow = {
        ...(shape.hasOpenPicker
            ? {
                  showOpenFilePicker(this: unknown) {
                      receivers.push(this);
                      return Promise.resolve([]);
                  },
              }
            : {}),
        ...(shape.hasSavePicker
            ? {
                  showSaveFilePicker(this: unknown) {
                      receivers.push(this);
                      return Promise.resolve({ name: 'picked.pdf' });
                  },
              }
            : {}),
    };
    const indexedDbFactory = shape.hasIndexedDb ? { open: vi.fn() } : undefined;

    vi.stubGlobal('window', pickerWindow);
    vi.stubGlobal('indexedDB', indexedDbFactory);
    return {
        indexedDbFactory,
        pickerWindow,
        receivers,
    };
}

describe('browser capability tier', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('resolves every runtime shape to its authoritative support policy', () => {
        for (const shape of RUNTIME_SHAPES) {
            const { indexedDbFactory } = stubRuntime(shape);
            const capabilities = resolveBrowserCapabilityTier();

            expect(capabilities.support).toBe(BROWSER_CAPABILITY_TIER_SUPPORT[capabilities.tier]);
            expect(capabilities.support.opensWithHandle).toBe(shape.hasOpenPicker);
            expect(capabilities.support.savesToChosenTarget).toBe(shape.hasSavePicker);
            expect(capabilities.support.persistentStorage).toBe(shape.hasIndexedDb);
            expect(capabilities.indexedDbFactory).toBe(indexedDbFactory ?? null);
        }
    });

    it('exposes picker commands already bound to the picker window', async () => {
        const runtime = stubRuntime(RUNTIME_SHAPES[0]!);
        const capabilities = resolveBrowserCapabilityTier();

        await capabilities.openFilePicker?.();
        await capabilities.saveFilePicker?.();

        expect(runtime.receivers).toEqual([runtime.pickerWindow, runtime.pickerWindow]);
    });

    it('degrades to volatile storage when IndexedDB access itself is denied', () => {
        vi.stubGlobal('window', {});
        Object.defineProperty(globalThis, 'indexedDB', {
            configurable: true,
            get() {
                throw new Error('IndexedDB access denied');
            },
        });

        expect(resolveBrowserCapabilityTier()).toMatchObject({
            tier: 'download-only-volatile',
            indexedDbFactory: null,
        });
    });
});
