import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type * as ElectronConfigModule from '@electron/config';

const mocks = vi.hoisted(() => ({ app: { isPackaged: false } }));

vi.mock('electron', () => ({ app: mocks.app }));

const originalResourcesPath = process.resourcesPath;

function setResourcesPath(value: string | undefined) {
    Object.defineProperty(process, 'resourcesPath', {
        configurable: true,
        value,
    });
}

describe('electron config runtime mode', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllEnvs();
        mocks.app.isPackaged = false;
        setResourcesPath('/Applications/EVB Viewer.app/Contents/Resources');
    });

    afterAll(() => {
        setResourcesPath(originalResourcesPath);
    });

    it('rejects non-loopback runtime server hosts', async () => {
        const { config }: typeof ElectronConfigModule = await import('@electron/config');

        config.server.setHost('example.com');

        expect(config.server.host).toBe('127.0.0.1');
        expect(config.renderer.trustedOrigin).toBe('http://127.0.0.1:3235');
    });
});
