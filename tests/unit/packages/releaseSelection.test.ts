import { describe, expect, it } from 'vitest';
import type { IReleaseInstaller } from '@contracts/release';
import { requireIsoTimestamp } from '@contracts/timestamps';
import type { SetRequired, Simplify } from 'type-fest';
import {
    buildClientProfile,
    detectArchitecture,
    detectPlatform,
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
