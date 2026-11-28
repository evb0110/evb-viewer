import {afterEach, describe, expect, it, vi} from 'vitest';
import type {IHostResourceProfileSnapshot} from '@contracts/hostResourceProfile';
import {encodeHostResourceProfileArgument} from '@electron/resources/hostResourceProfile';
import {encodeDiagnosticsPolicyArgument} from '@electron/platform-ipc/coreContract';
import {
    readHostEnvironmentArgument,
    readHostResourceProfileArgument,
    readUiScalePreferenceArgument,
} from '@electron/preload/startupArguments';
import {HOST_ENVIRONMENT_ARGUMENT_PREFIX} from '@contracts/hostPlatformFeature';
import {UI_SCALE_PREFERENCE_ARGUMENT_PREFIX} from '@contracts/settings';

function encodeHostEnvironment(value: unknown) {
    return `${HOST_ENVIRONMENT_ARGUMENT_PREFIX}${Buffer.from(JSON.stringify(value), 'utf8').toString('base64url')}`;
}

describe('readHostResourceProfileArgument', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        vi.resetModules();
    });

    it('imports and decodes startup arguments in a sandboxed preload without Node Buffer', async () => {
        const profile = {
            logicalCpus: 8,
            totalRamBytes: 24 * 1024 ** 3,
            safeMode: false,
            gpuStatus: {webgl: 'enabled'},
            detectedTier: 'high',
            performanceMode: 'low',
            tier: 'low',
        } satisfies IHostResourceProfileSnapshot;
        const argument = encodeHostResourceProfileArgument(profile);
        const diagnosticsArgument = encodeDiagnosticsPolicyArgument('granted');

        vi.resetModules();
        vi.stubGlobal('Buffer', undefined);

        const fresh = await import('@electron/preload/startupArguments');

        expect(fresh.readHostResourceProfileArgument(['electron', argument])).toEqual(profile);
        expect(fresh.readDiagnosticsPolicyArgument([diagnosticsArgument])).toEqual({mode: 'granted'});
    });

    it('rejects malformed or duplicate profile arguments', () => {
        expect(readHostResourceProfileArgument([])).toBeNull();
        expect(readHostResourceProfileArgument(['--evb-host-resource-profile=not-base64'])).toBeNull();
        expect(
            readHostResourceProfileArgument([
                '--evb-host-resource-profile=eyJ0aWVyIjoibG93In0',
                '--evb-host-resource-profile=eyJ0aWVyIjoibG93In0',
            ]),
        ).toBeNull();
    });
});

describe('readHostEnvironmentArgument', () => {
    it('decodes the host snapshot main passed to the window', () => {
        expect(
            readHostEnvironmentArgument([
                'electron',
                encodeHostEnvironment({
                    platform: 'win32',
                    osScaleFactor: 2,
                }),
            ]),
        ).toEqual({
            platform: 'win32',
            osScaleFactor: 2,
        });
    });

    it('rejects an absent, duplicate or invalid host snapshot', () => {
        const valid = encodeHostEnvironment({
            platform: 'linux',
            osScaleFactor: 1,
        });

        expect(readHostEnvironmentArgument([])).toBeNull();
        expect(readHostEnvironmentArgument([valid, valid])).toBeNull();
        expect(
            readHostEnvironmentArgument([
                encodeHostEnvironment({
                    platform: 'win32',
                    osScaleFactor: 0,
                }),
            ]),
        ).toBeNull();
        expect(readHostEnvironmentArgument([`${HOST_ENVIRONMENT_ARGUMENT_PREFIX}not-base64!`])).toBeNull();
    });
});

describe('readUiScalePreferenceArgument', () => {
    function encodeUiScale(value: unknown) {
        return `${UI_SCALE_PREFERENCE_ARGUMENT_PREFIX}${Buffer.from(JSON.stringify(value), 'utf8').toString('base64url')}`;
    }

    it('decodes the stored preference and rejects anything else', () => {
        expect(readUiScalePreferenceArgument([encodeUiScale('large')])).toBe('large');
        expect(readUiScalePreferenceArgument([])).toBeNull();
        expect(readUiScalePreferenceArgument([encodeUiScale('huge')])).toBeNull();
        expect(readUiScalePreferenceArgument([encodeUiScale('compact'), encodeUiScale('compact')])).toBeNull();
    });
});
