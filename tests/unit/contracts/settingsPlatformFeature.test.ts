import { describe, expect, it } from 'vitest';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { SETTINGS_PLATFORM_FEATURE } from '@contracts/settingsPlatformFeature';

describe('settings platform feature schemas', () => {
    const channels = SETTINGS_PLATFORM_FEATURE.invokeChannels;
    const codecs = SETTINGS_PLATFORM_FEATURE.ipcCodecs;

    it('rejects malformed and normalized-away settings fields', () => {
        expect(() => codecs[channels.save]!.decodeArgs([])).toThrow('expected 1 arguments, received 0');
        expect(() => codecs[channels.save]!.decodeArgs([{ rememberDocumentView: 'true' }])).toThrow(
            'invalid settings field: rememberDocumentView',
        );
        expect(() => codecs[channels.save]!.decodeArgs([{ equalizePageWidths: 'true' }])).toThrow(
            'invalid settings field: equalizePageWidths',
        );
        expect(codecs[channels.save]!.decodeArgs([{ equalizePageWidths: true }])).toEqual([{ equalizePageWidths: true }]);
        expect(() => codecs[channels.save]!.decodeArgs([{ theme: 'sepia' }])).toThrow('invalid settings field: theme');
        expect(() => codecs[channels.save]!.decodeArgs([{ unknown: true }])).toThrow('invalid settings field: unknown');
        expect(() => codecs[channels.save]!.decodeArgs([{ agentMcpEnabled: true }])).toThrow('invalid settings field: agentMcpEnabled');
        expect(() => codecs[channels.save]!.decodeArgs([{ updateChannel: 'nightly' }])).toThrow('invalid settings field: updateChannel');
        expect(() => codecs[channels.save]!.decodeArgs([{ skippedUpdateVersion: '1.2.3' }])).toThrow(
            'invalid settings field: skippedUpdateVersion',
        );
        expect(() => codecs[channels.save]!.decodeArgs([{ version: Number.POSITIVE_INFINITY }])).toThrow('invalid settings field: version');
        expect(() =>
            codecs[channels.get]!.decodeResult({
                ...DEFAULT_SETTINGS,
                theme: 'sepia',
            }),
        ).toThrow('invalid settings result field: theme');
        expect(() =>
            codecs[channels.get]!.decodeResult({
                ...DEFAULT_SETTINGS,
                version: Number.NaN,
            }),
        ).toThrow('invalid settings result field: version');
    });
});
