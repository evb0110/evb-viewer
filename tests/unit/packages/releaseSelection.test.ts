import { describe, expect, it } from 'vitest';
import type { IReleaseInstaller } from '@contracts/release';
import { requireIsoTimestamp } from '@contracts/timestamps';
import type { SetRequired, Simplify } from 'type-fest';
import {
    buildClientProfile,
    detectArchitecture,
    detectBrowserOnlyPlatform,
    detectPlatform,
    formatInstallerLabel,
    parsePlatformHint,
    isInstallerAsset,
    normalizeInstallers,
    parseUserAgent,
    recommendInstaller,
    selectPreferredInstallers,
} from '@releaseSelection';

type TInstallerFixture = Simplify<SetRequired<Partial<IReleaseInstaller>, 'id' | 'name' | 'extension' | 'arch'>>;

function createInstaller(partial: TInstallerFixture): IReleaseInstaller {
    return {
        contentType: 'application/octet-stream',
        downloadUrl: `https://example.test/${partial.name}`,
        platform: 'macos',
        size: 1,
        updatedAt: requireIsoTimestamp('2026-01-01T00:00:00.000Z'),
        ...partial,
    };
}

describe('release selection', () => {
    it.each([
        'Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/130.0 Mobile Safari/537.36',
        'Mozilla/5.0 (Linux; Android 13; SM-S901B) SamsungBrowser/25.0 Chrome/122 Mobile',
        'Mozilla/5.0 (Android 14; Mobile; rv:130.0) Gecko/130.0 Firefox/130.0',
        'Mozilla/5.0 (Linux; Android 13; Pixel Tablet) Chrome/130 Safari/537.36',
    ])('recognizes Android ahead of Linux and Mobile: %s', (ua) => {
        expect(parseUserAgent(ua)).toEqual({ platform: 'android', arch: 'unknown' });
        expect(detectBrowserOnlyPlatform(ua)).toBeNull();
    });

    it('prefers Android client hints to the Linux desktop-site compatibility UA', () => {
        const ua = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36';
        const platform = parsePlatformHint('"Android"');
        expect(parseUserAgent(ua, platform)).toEqual({ platform: 'android', arch: 'unknown' });
        expect(buildClientProfile(ua, platform)).toEqual({ platform: 'android', arch: 'unknown' });
        expect(buildClientProfile(ua, platform, 'x64')).toEqual({ platform: 'android', arch: 'x64' });
    });

    it('only recommends the ARM64 APK for Android when architecture is unknown or matches', () => {
        const name = 'EVB-Viewer-0.1.534-android-arm64.apk';
        const apk = createInstaller({ id: 1, name, extension: 'apk', platform: detectPlatform(name), arch: detectArchitecture(name) });
        expect(isInstallerAsset(name)).toBe(true);
        expect(isInstallerAsset(name + '.sha256')).toBe(false);
        expect(formatInstallerLabel(apk)).toBe('Android ARM64 (APK)');
        expect(recommendInstaller([apk], { platform: 'android', arch: 'unknown' })).toBe(apk);
        expect(recommendInstaller([apk], { platform: 'android', arch: 'arm64' })).toBe(apk);
        expect(recommendInstaller([apk], { platform: 'android', arch: 'x64' })).toBeNull();
        expect(recommendInstaller([apk], { platform: 'linux', arch: 'arm64' })).toBeNull();
    });

    it.each([
        ['Mozilla/5.0 (iPad; CPU OS 17_2 like Mac OS X)', 'ios'],
        ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15) Mobile/15E148', 'ios'],
        ['Mozilla/5.0 (X11; CrOS x86_64 15662.0.0)', 'chromeos'],
        ['Mozilla/5.0 (Windows NT 6.1; Win64; x64; rv:115.0) Gecko/20100101 Firefox/115.0', 'legacy-windows'],
        ['Mozilla/5.0 (Windows NT 6.3; WOW64; rv:115.0) Gecko/20100101 Firefox/115.0', 'legacy-windows'],
        ['Mozilla/5.0 (Windows NT 6.1; Win64; x64) AppleWebKit/537.36 Chrome/109.0.0.0 Safari/537.36', 'legacy-windows'],
    ])('selects the browser fallback for %s', (ua, expected) => {
        expect(detectBrowserOnlyPlatform(ua)).toBe(expected);
        expect(buildClientProfile(ua).platform).toBe('unknown');
    });

    it('recommends Windows installers on Windows 10 and 11, which report NT 10.0', () => {
        const ua = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:146.0) Gecko/20100101 Firefox/146.0';
        expect(detectBrowserOnlyPlatform(ua)).toBeNull();
        expect(buildClientProfile(ua)).toEqual({ platform: 'windows', arch: 'x64' });
    });

    it('offers only the shipped installers from a release that still carries retired assets', () => {
        const v0_1_459Assets = [
            'diagnostics-evidence.json',
            'EVB-Viewer-0.1.459-amd64.deb',
            'EVB-Viewer-0.1.459-arm64-setup.exe',
            'EVB-Viewer-0.1.459-arm64-setup.exe.blockmap',
            'EVB-Viewer-0.1.459-arm64.AppImage',
            'EVB-Viewer-0.1.459-arm64.deb',
            'EVB-Viewer-0.1.459-arm64.dmg',
            'EVB-Viewer-0.1.459-arm64.dmg.blockmap',
            'EVB-Viewer-0.1.459-arm64.zip',
            'EVB-Viewer-0.1.459-arm64.zip.blockmap',
            'EVB-Viewer-0.1.459-win-arm64-provenance.json',
            'EVB-Viewer-0.1.459-x64-setup.exe',
            'EVB-Viewer-0.1.459-x64.zip',
            'EVB-Viewer-0.1.459-x86_64.AppImage',
            'EVB-Viewer-0.1.459-win7-legacy-x64-setup.exe',
            'latest-mac.yml',
            'latest-win-x64.yml',
            'SHA256SUMS',
        ];

        expect(v0_1_459Assets.filter(isInstallerAsset).map((name) => [name, detectPlatform(name), detectArchitecture(name)])).toEqual([
            ['EVB-Viewer-0.1.459-amd64.deb', 'linux', 'x64'],
            ['EVB-Viewer-0.1.459-arm64-setup.exe', 'windows', 'arm64'],
            ['EVB-Viewer-0.1.459-arm64.deb', 'linux', 'arm64'],
            ['EVB-Viewer-0.1.459-arm64.dmg', 'macos', 'arm64'],
            ['EVB-Viewer-0.1.459-x64-setup.exe', 'windows', 'x64'],
        ]);
    });

    it.each([['iPad desktop mode', 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15) Mobile/15E148']])(
        'does not classify %s as a desktop installer platform',
        (_label, userAgent) => {
            expect(parseUserAgent(userAgent)).toEqual({
                platform: 'unknown',
                arch: 'unknown',
            });
            expect(buildClientProfile(userAgent, 'macos', 'arm64')).toEqual({
                platform: 'unknown',
                arch: 'unknown',
            });
        },
    );

    it('does not treat the frozen Intel Mac compatibility token as a hardware signal', () => {
        const intelMacUserAgent = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)';

        expect(buildClientProfile(intelMacUserAgent)).toEqual({
            platform: 'macos',
            arch: 'unknown',
        });
        expect(buildClientProfile(intelMacUserAgent, 'macos', 'x64')).toEqual({
            platform: 'macos',
            arch: 'x64',
        });
        expect(buildClientProfile(intelMacUserAgent, 'macos', 'arm64')).toEqual({
            platform: 'macos',
            arch: 'arm64',
        });
    });

    it('does not guess that an unlabelled generic ZIP is a macOS installer', () => {
        const [installer] = normalizeInstallers([
            createInstaller({
                arch: 'unknown',
                extension: 'zip',
                id: 1,
                name: 'EVB-Viewer-portable.zip',
                platform: 'unknown',
            }),
        ]);

        expect(installer?.platform).toBe('unknown');
    });

    it('filters unknown Windows exe assets only when arch-specific exes are present', () => {
        const installers = normalizeInstallers([
            createInstaller({
                arch: 'x64',
                extension: 'exe',
                id: 1,
                name: 'EVB-Viewer-win-x64.exe',
                platform: 'windows',
            }),
            createInstaller({
                arch: 'arm64',
                extension: 'exe',
                id: 2,
                name: 'EVB-Viewer-win-arm64.exe',
                platform: 'windows',
            }),
            createInstaller({
                arch: 'unknown',
                extension: 'exe',
                id: 3,
                name: 'EVB-Viewer-win.exe',
                platform: 'windows',
            }),
        ]);

        expect(installers.map((installer) => installer.name)).toEqual(['EVB-Viewer-win-x64.exe', 'EVB-Viewer-win-arm64.exe']);
    });

    it('requires a known compatible desktop platform and architecture', () => {
        const installers = [
            createInstaller({
                arch: 'arm64',
                extension: 'dmg',
                id: 1,
                name: 'EVB-Viewer-mac-arm64.dmg',
            }),
            createInstaller({
                arch: 'x64',
                extension: 'exe',
                id: 2,
                name: 'EVB-Viewer-win-x64.exe',
                platform: 'windows',
            }),
        ];

        expect(
            recommendInstaller(installers, {
                platform: 'unknown',
                arch: 'unknown',
            }),
        ).toBeNull();
        expect(
            recommendInstaller(installers, {
                platform: 'linux',
                arch: 'x64',
            }),
        ).toBeNull();
        expect(
            recommendInstaller(installers, {
                platform: 'macos',
                arch: 'x64',
            }),
        ).toBeNull();
        expect(
            recommendInstaller(installers, {
                platform: 'windows',
                arch: 'unknown',
            }),
        ).toBeNull();

        const universalMac = createInstaller({
            arch: 'universal',
            extension: 'dmg',
            id: 3,
            name: 'EVB-Viewer-mac-universal.dmg',
        });
        expect(
            recommendInstaller([universalMac], {
                platform: 'macos',
                arch: 'unknown',
            }),
        ).toBe(universalMac);

        const unknownWindows = createInstaller({
            arch: 'unknown',
            extension: 'exe',
            id: 4,
            name: 'EVB-Viewer-win.exe',
            platform: 'windows',
        });
        expect(
            recommendInstaller([unknownWindows], {
                platform: 'windows',
                arch: 'x64',
            }),
        ).toBeNull();
    });

    it('prioritizes an exact macOS architecture over a universal installer', () => {
        const universal = createInstaller({ id: 1, name: 'a-universal.dmg', extension: 'dmg', arch: 'universal' });
        const arm64 = createInstaller({ id: 2, name: 'z-arm64.dmg', extension: 'dmg', arch: 'arm64' });

        expect(recommendInstaller([universal, arm64], { platform: 'macos', arch: 'arm64' })).toBe(arm64);
    });

    it('declines an unlabelled macOS installer for a client with unknown architecture', () => {
        const unlabelled = createInstaller({ id: 1, name: 'mac.dmg', extension: 'dmg', arch: 'unknown' });

        expect(recommendInstaller([unlabelled], { platform: 'macos', arch: 'unknown' })).toBeNull();
    });

    it('selects one preferred installer per effective architecture', () => {
        const preferred = selectPreferredInstallers([
            createInstaller({
                arch: 'x64',
                extension: 'zip',
                id: 1,
                name: 'EVB-Viewer-mac-x64.zip',
            }),
            createInstaller({
                arch: 'x64',
                extension: 'dmg',
                id: 2,
                name: 'EVB-Viewer-mac-x64.dmg',
            }),
            createInstaller({
                arch: 'arm64',
                extension: 'pkg',
                id: 3,
                name: 'EVB-Viewer-mac-arm64.pkg',
            }),
        ]);

        expect(preferred.map((installer) => installer.name)).toEqual(['EVB-Viewer-mac-x64.dmg', 'EVB-Viewer-mac-arm64.pkg']);
    });
});
