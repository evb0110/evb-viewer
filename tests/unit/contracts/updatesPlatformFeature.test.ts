import { describe, expect, it } from 'vitest';
import { decodeAppUpdateStatus, UPDATES_PLATFORM_FEATURE } from '@contracts/updatesPlatformFeature';

describe('updates platform feature schemas', () => {
    const channels = UPDATES_PLATFORM_FEATURE.invokeChannels;
    const codecs = UPDATES_PLATFORM_FEATURE.ipcCodecs;
    const validStatus = {
        phase: 'downloading',
        origin: 'manual',
        version: '2.0.0',
        percent: 50,
        message: null,
    } as const;

    it('rejects malformed update arguments, results, and events', () => {
        expect(() => codecs[channels.skipVersion]!.decodeArgs([2])).toThrow('expected a string');
        expect(() => codecs[channels.check]!.decodeResult({ started: 'yes' })).toThrow('expected a started result');
        expect(() =>
            codecs[channels.getState]!.decodeResult({
                ...validStatus,
                percent: 101,
            }),
        ).toThrow('invalid app update status');
        expect(
            decodeAppUpdateStatus({
                ...validStatus,
                reason: 'arbitrary English',
            }),
        ).toBeNull();
        expect(
            decodeAppUpdateStatus({
                ...validStatus,
                phase: 'future',
            }),
        ).toBeNull();
    });
});
