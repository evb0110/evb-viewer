import path from 'node:path';
import {describe, expect, it} from 'vitest';
import {getNativeResourcesBaseCandidates, resolveNativeResourcesBase} from '@electron/native-tools/resolveNativeResourcesBase';

describe('native resource base resolution', () => {
    it('probes cwd resources before module-relative resources directories', () => {
        expect(getNativeResourcesBaseCandidates('/repo/dist-electron', '/worktree')).toEqual([
            path.join('/worktree', 'resources'),
            path.join('/repo', 'resources'),
            path.join('/', 'resources'),
            path.join('/', 'resources'),
        ]);
    });

    it('resolves a generic native resource root without requiring OCR resources', () => {
        expect(
            resolveNativeResourcesBase('/repo/dist-electron', false, {
                cwd: '/worktree',
                exists: (candidate) => candidate === path.join('/repo', 'resources', 'pdf-page-ops'),
            }),
        ).toBe(path.join('/repo', 'resources'));
    });

    it('keeps packaged resources on Electron resourcesPath', () => {
        expect(
            resolveNativeResourcesBase('/app/Contents/Resources/app.asar/dist-electron', true, {resourcesPath: '/app/Contents/Resources'}),
        ).toBe('/app/Contents/Resources');
    });
});
