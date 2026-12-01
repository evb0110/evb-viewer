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

    it('prefers persisted architecture over frozen UA tokens for the same platform unless Sec-CH-UA-Arch overrides it', () => {
        const winUa = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36';

        // Windows ARM64 browsers report Win64; x64 in the frozen UA; keep the persisted arm64 cookie when no CH arch header is sent.
        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': winUa,
                },
                'windows-arm64',
            ),
        ).toEqual({platform: 'windows', arch: 'arm64'});

        // An explicit Sec-CH-UA-Arch header stays authoritative over an older cookie.
        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': winUa,
                    'sec-ch-ua-arch': '"x86"',
                },
                'windows-arm64',
            ),
        ).toEqual({platform: 'windows', arch: 'x64'});
    });

    it('ignores a cookie for a different platform or for unsupported mobile/Chrome OS clients', () => {
        const winUa = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36';
        const androidUa =
            'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Mobile Safari/537.36';
        const iosUa =
            'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';

        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': winUa,
                },
                'macos-arm64',
            ),
        ).toEqual({platform: 'windows', arch: 'x64'});

        expect(resolveInitialClientProfile({'user-agent': androidUa}, 'macos-arm64')).toEqual({
            platform: 'unknown',
            arch: 'unknown',
        });
        expect(resolveInitialClientProfile({'user-agent': iosUa}, 'windows-x64')).toEqual({
            platform: 'unknown',
            arch: 'unknown',
        });
        expect(resolveInitialClientProfile({'sec-ch-ua-platform': '"Chrome OS"'}, 'linux-x64')).toEqual({
            platform: 'unknown',
            arch: 'unknown',
        });
    });

    it('falls back to the persisted cookie when request headers carry no platform', () => {
        expect(resolveInitialClientProfile({}, 'linux-x64')).toEqual({platform: 'linux', arch: 'x64'});
        expect(resolveInitialClientProfile({}, 'corrupt')).toEqual({platform: 'unknown', arch: 'unknown'});
    });
});
