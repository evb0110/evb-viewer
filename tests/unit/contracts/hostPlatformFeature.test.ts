import { describe, expect, it } from 'vitest';
import { decodeHostEnvironmentSnapshot, HOST_PLATFORM_FEATURE } from '@contracts/hostPlatformFeature';
import { HOST_WINDOW_RASTER_SHARE_MIN_BYTES } from '@contracts/hostResourceProfile';

const MIB = 1024 ** 2;

describe('host platform feature schemas', () => {
    const channels = HOST_PLATFORM_FEATURE.invokeChannels;
    const codecs = HOST_PLATFORM_FEATURE.ipcCodecs;

    it('rejects malformed host arguments, results, and events', () => {
        expect(() => codecs[channels.setZenMode]!.decodeArgs(['true'])).toThrow('expected a boolean IPC result');
        expect(() =>
            codecs[channels.getEnvironment]!.decodeResult({
                platform: 'freebsd',
                osScaleFactor: 1,
            }),
        ).toThrow('invalid host environment');
        expect(() =>
            codecs[channels.getRasterBudget]!.decodeResult({
                maxRasterSurfaceBytes: HOST_WINDOW_RASTER_SHARE_MIN_BYTES - 1,
                hostPoolBytes: 1536 * MIB,
                windowCount: 2,
            }),
        ).toThrow('invalid host raster budget');
        expect(() =>
            codecs[channels.getRasterBudget]!.decodeResult({
                maxRasterSurfaceBytes: 768 * MIB,
                hostPoolBytes: 1536 * MIB,
                windowCount: 0,
            }),
        ).toThrow('invalid host raster budget');
        expect(() =>
            codecs[channels.getRasterBudget]!.decodeResult({
                maxRasterSurfaceBytes: 768 * MIB,
                hostPoolBytes: 1536 * MIB,
                windowCount: 2,
                extra: true,
            }),
        ).toThrow('invalid host raster budget');
        expect(() =>
            codecs[channels.getRasterBudget]!.decodeResult({
                maxRasterSurfaceBytes: 512 * MIB,
                hostPoolBytes: 256 * MIB,
                windowCount: 1,
            }),
        ).toThrow('invalid host raster budget');
        expect(() =>
            codecs[channels.getZenModeState]!.decodeResult({
                active: false,
                supported: 'yes',
            }),
        ).toThrow('invalid host zen mode state');
        expect(() =>
            codecs[channels.restoreNormalWindow]!.decodeResult({
                fullScreen: false,
                supported: true,
            }),
        ).toThrow('invalid host window state');
        expect(
            decodeHostEnvironmentSnapshot({
                platform: 'linux',
                osScaleFactor: 0,
            }),
        ).toBeNull();
    });

    it('accepts a window content size only as whole pixels from 1 to 32768', () => {
        const decode = codecs[channels.restoreNormalWindow]!.decodeArgs;
        expect(decode([])).toEqual([]);
        for (const size of [
            {
                width: 1,
                height: 1,
            },
            {
                width: 640,
                height: 480,
            },
            {
                width: 32_768,
                height: 32_768,
            },
        ]) {
            expect(decode([size])).toEqual([size]);
        }
        for (const size of [
            {
                width: 640.5,
                height: 480,
            },
            {
                width: 0,
                height: 480,
            },
            {
                width: 640,
                height: 32_769,
            },
            {
                width: 640,
                height: -480,
            },
            {
                width: 640,
                height: Number.POSITIVE_INFINITY,
            },
            {
                width: 640,
                height: 480,
                x: 0,
            },
        ]) {
            expect(() => decode([size]), JSON.stringify(size)).toThrow();
        }
    });
});
