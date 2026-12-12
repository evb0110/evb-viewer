import { describe, expect, it } from 'vitest';
import { resolvePlatformArch } from '@electron/utils/platformArch';

describe('platform/arch resolution', () => {
    it('throws for unsupported platform values', () => {
        expect(() =>
            resolvePlatformArch({
                platform: 'freebsd',
                arch: 'x64',
            }),
        ).toThrow(/Unsupported platform: freebsd/);
    });

    it('respects architecture allowlists where required', () => {
        expect(() =>
            resolvePlatformArch({
                platform: 'win32',
                arch: 'arm64',
                allowedArchs: ['x64'],
            }),
        ).toThrow(/Architecture "arm64" is not supported in this context/);
    });
});
