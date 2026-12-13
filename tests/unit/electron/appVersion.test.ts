import { afterEach, describe, expect, it, vi } from 'vitest';

async function importAppVersion(buildGitSha: string | undefined) {
    vi.stubEnv('EVB_BUILD_GIT_SHA', buildGitSha);
    vi.resetModules();
    return import('@electron/appVersion');
}

describe('application version truth', () => {
    afterEach(() => {
        vi.unstubAllEnvs();
        vi.resetModules();
    });

    it('uses signed bundle metadata in packaged builds', async () => {
        const { resolveApplicationVersion } = await importAppVersion(undefined);

        expect(
            resolveApplicationVersion({
                isPackaged: true,
                getVersion: () => '0.1.999',
            }),
        ).toBe('0.1.999');
    });

    it('exposes the build commit in generic Electron development runs', async () => {
        const gitSha = 'a'.repeat(40);
        const { canonicalBundledApplicationVersion, resolveApplicationVersion } = await importAppVersion(gitSha);
        const expectedVersion = `${canonicalBundledApplicationVersion}+${gitSha}`;

        expect(
            resolveApplicationVersion({
                isPackaged: false,
                getVersion: () => '42.3.3',
            }),
        ).toBe(expectedVersion);
    });

    it.each(['g'.repeat(40)])('falls back to the bare version for malformed build commit %s', async (gitSha) => {
        const { canonicalBundledApplicationVersion, resolveApplicationVersion } = await importAppVersion(gitSha);

        expect(
            resolveApplicationVersion({
                isPackaged: false,
                getVersion: () => '42.3.3',
            }),
        ).toBe(canonicalBundledApplicationVersion);
    });

    it('resolves the display version without commit metadata while keeping packaged metadata authoritative', async () => {
        const gitSha = 'b'.repeat(40);
        const { canonicalBundledApplicationVersion, resolveDisplayApplicationVersion } = await importAppVersion(gitSha);

        expect(
            resolveDisplayApplicationVersion({
                isPackaged: true,
                getVersion: () => '0.1.586',
            }),
        ).toBe('0.1.586');

        expect(
            resolveDisplayApplicationVersion({
                isPackaged: false,
                getVersion: () => '42.3.3',
            }),
        ).toBe(canonicalBundledApplicationVersion);
    });
});
