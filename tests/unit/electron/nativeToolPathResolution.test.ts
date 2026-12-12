import { describe, expect, it } from 'vitest';
import { resolveNativeResourcesBase } from '@electron/native-tools/resolveNativeResourcesBase';

describe('native resource base resolution', () => {
    it('keeps packaged resources on Electron resourcesPath', () => {
        expect(
            resolveNativeResourcesBase('/app/Contents/Resources/app.asar/dist-electron', true, {
                resourcesPath: '/app/Contents/Resources',
            }),
        ).toBe('/app/Contents/Resources');
    });
});
