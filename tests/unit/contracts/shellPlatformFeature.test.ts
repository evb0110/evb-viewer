import { describe, expect, it } from 'vitest';
import { SHELL_PLATFORM_FEATURE } from '@contracts/shellPlatformFeature';

describe('shell platform feature schemas', () => {
    const channels = SHELL_PLATFORM_FEATURE.invokeChannels;
    const codec = SHELL_PLATFORM_FEATURE.ipcCodecs[channels.openExternal]!;

    it('rejects malformed tuples and unsafe protocols', () => {
        expect(() => codec.decodeArgs([])).toThrow('expected 1 arguments, received 0');
        expect(() => codec.decodeArgs(['file:///tmp/book.pdf'])).toThrow('Unsupported external URL protocol: file:');
        expect(() => codec.decodeArgs(['javascript:alert(1)'])).toThrow('Unsupported external URL protocol: javascript:');
        expect(() => codec.decodeResult(null)).toThrow('expected an undefined IPC result');
    });
});
