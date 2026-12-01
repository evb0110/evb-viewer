import {describe, expect, it} from 'vitest';
import {parseClientProfileCookie, resolveInitialClientProfile, serializeClientProfileCookie} from '@landing/shared/clientProfileCookie';

describe('clientProfileCookie', () => {
    it('serializes and parses valid platform and architecture pairs', () => {
        expect(serializeClientProfileCookie({platform: 'macos', arch: 'arm64'})).toBe('macos-arm64');
        expect(serializeClientProfileCookie({platform: 'windows', arch: 'unknown'})).toBe('windows-unknown');
        expect(serializeClientProfileCookie({platform: 'unknown', arch: 'arm64'})).toBeNull();

        expect(parseClientProfileCookie('macos-arm64')).toEqual({platform: 'macos', arch: 'arm64'});
        expect(parseClientProfileCookie('linux-x64')).toEqual({platform: 'linux', arch: 'x64'});
        expect(parseClientProfileCookie('windows-invalid')).toEqual({platform: 'windows', arch: 'unknown'});
        expect(parseClientProfileCookie('invalid-arm64')).toBeNull();
        expect(parseClientProfileCookie(null)).toBeNull();
    });

    it('prefers Client Hints headers and fills unknown architecture from a matching cookie', () => {
        const macUa =
            'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36';

        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': macUa,
                    'sec-ch-ua-platform': '"macOS"',
                    'sec-ch-ua-arch': '"arm"',
                },
                'windows-x64',
            ),
        ).toEqual({platform: 'macos', arch: 'arm64'});

        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': macUa,
                    'sec-ch-ua-platform': '"macOS"',
                },
                'macos-arm64',
            ),
        ).toEqual({platform: 'macos', arch: 'arm64'});
    });

    it('ignores a cookie for a different platform than the request headers', () => {
        const winUa = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36';

        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': winUa,
                },
                'macos-arm64',
            ),
        ).toEqual({platform: 'windows', arch: 'x64'});
    });

    it('falls back to the persisted cookie when request headers carry no platform', () => {
        expect(resolveInitialClientProfile({}, 'linux-x64')).toEqual({platform: 'linux', arch: 'x64'});
        expect(resolveInitialClientProfile({}, 'corrupt')).toEqual({platform: 'unknown', arch: 'unknown'});
    });
});
