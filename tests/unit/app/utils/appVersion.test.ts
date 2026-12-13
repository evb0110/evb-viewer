// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

describe('resolveRendererAppVersion', () => {
    afterEach(() => {
        Reflect.deleteProperty(window, 'electronAPI');
        vi.unstubAllGlobals();
    });

    it('prefers Electron main startupAppVersion over a stale runtimeConfig appVersion', () => {
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: '0.1.459' } }));
        Object.defineProperty(window, 'electronAPI', {
            configurable: true,
            value: createElectronPlatformApiFixture({ startupAppVersion: '0.1.586' }),
        });

        expect(resolveRendererAppVersion()).toBe('0.1.586');
    });

    it('falls back to runtimeConfig.public.appVersion when running outside Electron', () => {
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: '0.1.586' } }));

        expect(resolveRendererAppVersion()).toBe('0.1.586');
    });

    it('falls back to the explicit version when runtimeConfig is unavailable', () => {
        vi.stubGlobal('useRuntimeConfig', () => {
            throw new Error('Nuxt instance unavailable');
        });

        expect(resolveRendererAppVersion('0.1.586')).toBe('0.1.586');
    });
});
