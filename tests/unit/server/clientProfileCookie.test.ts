import { describe, expect, it } from 'vitest';
import { parseClientProfileCookie, resolveInitialClientProfile, serializeClientProfileCookie } from '@landing/shared/clientProfileCookie';

describe('clientProfileCookie', () => {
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
        ).toEqual({ platform: 'macos', arch: 'arm64' });

        expect(
            resolveInitialClientProfile(
                {
                    'user-agent': macUa,
                    'sec-ch-ua-platform': '"macOS"',
                },
                'macos-arm64',
            ),
        ).toEqual({ platform: 'macos', arch: 'arm64' });
    });

    it('round trips an Android cookie and respects explicit architecture hints', () => {
        const profile = { platform: 'android', arch: 'arm64' } as const;
        const value = serializeClientProfileCookie(profile);
        expect(parseClientProfileCookie(value)).toEqual(profile);
        expect(resolveInitialClientProfile({ 'sec-ch-ua-platform': '"Android"', 'sec-ch-ua-arch': '"x86"' }, value)).toEqual({
            platform: 'android',
            arch: 'x64',
        });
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
        ).toEqual({ platform: 'windows', arch: 'x64' });

        expect(resolveInitialClientProfile({ 'user-agent': androidUa }, 'macos-arm64')).toEqual({
            platform: 'android',
            arch: 'unknown',
        });
        expect(resolveInitialClientProfile({ 'user-agent': iosUa }, 'windows-x64')).toEqual({
            platform: 'unknown',
            arch: 'unknown',
        });
        expect(resolveInitialClientProfile({ 'sec-ch-ua-platform': '"Chrome OS"' }, 'linux-x64')).toEqual({
            platform: 'unknown',
            arch: 'unknown',
        });
    });
});
