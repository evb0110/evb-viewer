// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { resolveRendererAppVersion } from '@app/utils/appVersion';

describe('resolveRendererAppVersion', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('falls back to runtimeConfig.public.appVersion', () => {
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
