import { describe, expect, it, vi } from 'vitest';
import { FEATURE_REGISTRATION_DESCRIPTORS } from '@electron/platform-ipc/featureRegistrationDescriptors';
import { createRawIpcRegistrationAudit } from '@electron/platform-ipc/rawIpcRegistration';
import { createFeatureRegistrationRuntime } from '@electron/platform-ipc/registerFeatureIpcAdapters';

describe('main-process feature registration table', () => {
    it('rejects duplicate and orphan raw registrations at the runtime seam', () => {
        const audit = createRawIpcRegistrationAudit();

        audit.register('renderer-log', () => undefined);
        expect(() => audit.register('renderer-log', () => undefined)).toThrow('Duplicate raw IPC registration: renderer-log (global)');
        expect(audit.getRegisteredNames()).toEqual(['renderer-log']);
    });

    it('disposes retained registrations in reverse order exactly once', async () => {
        const calls: string[] = [];
        const registrations = FEATURE_REGISTRATION_DESCRIPTORS.slice(0, 3).map((descriptor) => ({
            descriptor,
            dispose: vi.fn(async () => {
                calls.push(descriptor.name);
            }),
        }));
        const runtime = createFeatureRegistrationRuntime(registrations);

        await runtime.disposeAll();
        await runtime.disposeAll();

        expect(calls).toEqual(['documentWorkingCopy', 'documentOpen', 'documentPicker']);
        expect(registrations.map((registration) => registration.dispose.mock.calls.length)).toEqual([1, 1, 1]);
    });

    it('shares the in-flight disposal promise with concurrent shutdown callers', async () => {
        let release!: () => void;
        const blocker = new Promise<void>((resolve) => {
            release = resolve;
        });
        const registration = {
            descriptor: FEATURE_REGISTRATION_DESCRIPTORS[0]!,
            dispose: vi.fn(async () => blocker),
        };
        const runtime = createFeatureRegistrationRuntime([registration]);

        const first = runtime.disposeAll();
        const second = runtime.disposeAll();

        expect(second).toBe(first);
        expect(registration.dispose).toHaveBeenCalledOnce();
        let secondSettled = false;
        void second.then(() => {
            secondSettled = true;
        });
        await Promise.resolve();
        expect(secondSettled).toBe(false);

        release();
        await expect(first).resolves.toBeUndefined();
        expect(secondSettled).toBe(true);
    });
});
