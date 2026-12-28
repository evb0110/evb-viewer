import { createHash } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { formatReleaseStatus, summarizeReleaseStatus } from '@scripts/release/release-status.mjs';

import { androidAssetNames } from '@scripts/release/androidReleaseArtifacts.mjs';
import { verifyMirrorObjects } from '@scripts/release/verifyReleaseMirror.mjs';

const version = '1.2.3';
const assets = [
    `EVB-Viewer-${version}-arm64.dmg`,
    `EVB-Viewer-${version}-arm64.zip`,
    'latest-mac.yml',
    `EVB-Viewer-${version}-x64-setup.exe`,
    `EVB-Viewer-${version}-arm64-setup.exe`,
    'latest-win-x64.yml',
    'latest-win-arm64.yml',
    `EVB-Viewer-${version}-amd64.deb`,
    `EVB-Viewer-${version}-arm64.deb`,
    `EVB-Viewer-${version}-win-x64-provenance.json`,
    `EVB-Viewer-${version}-win-arm64-provenance.json`,
    'SHA256SUMS',
];
const checksums = (names: string[]) =>
    names
        .filter((name) => name !== 'SHA256SUMS')
        .map((name) => `${'a'.repeat(64)}  ${name}`)
        .join('\n');
const servedMirror = async ({ tag }: { tag: string }) => ({
    publicRoute: true,
    tag,
});
const deps = (
    releaseAssets: string[],
    isDraft = false,
    {
        conclusion = 'success',
        recorded = releaseAssets,
        verifyMirrorObjectsFn = servedMirror,
    }: {
        conclusion?: string;
        recorded?: string[];
        verifyMirrorObjectsFn?: (options: { tag: string }) => Promise<{
            publicRoute: boolean;
            tag: string;
        }>;
    } = {},
) => ({
    env: {},
    runCommand: (_command: string, args: string[]) =>
        args[1] === 'download'
            ? checksums(recorded)
            : JSON.stringify({
                  assets: releaseAssets.map((name) => ({ name })),
                  isDraft,
                  publishedAt: null,
                  tagName: 'v1.2.3',
              }),
    listWorkflowRunsFn: () => [
        {
            displayTitle: 'Release v1.2.30',
            status: 'completed',
            conclusion: 'success',
            url: 'https://example.test/run-v1.2.30',
        },
        {
            displayTitle: 'Release v1.2.3',
            status: 'completed',
            conclusion,
            url: 'https://example.test/run',
        },
    ],
    verifyMirrorObjectsFn,
});

describe('release status', () => {
    it('requires every package target, checksums, and release completion', async () => {
        const status = await summarizeReleaseStatus('v1.2.3', deps(assets));
        expect(status.complete).toBe(true);
        expect(status.missing).toEqual([]);
        expect(formatReleaseStatus(status)).toContain('required assets: complete');
        expect(status.workflow?.conclusion).toBe('success');
        expect(status.workflow?.url, 'the run of this exact tag, not of v1.2.30').toBe('https://example.test/run');
    });

    it('checks Mac-only digests against the immutable mirror and keeps both common pointers', async () => {
        const common = 'v1.2.2';
        const tag = 'v1.2.3';
        const marker = 'evb-viewer-mac-only.json';
        const body = JSON.stringify({ schema: 1, version, commit: 'a'.repeat(40), common }) + '\n';
        const files = [...assets.slice(0, 3), 'evb-viewer-native.json', marker].map((name) => ({
            name,
            sha256: createHash('sha256')
                .update(name === marker ? body : name)
                .digest('hex'),
        }));
        const release = {
            tagName: tag,
            isDraft: false,
            isPrerelease: false,
            publishedAt: '2026-12-28T00:00:00Z',
            assets: [...files.map(({ name, sha256 }) => ({ name, digest: 'sha256:' + sha256 })), { name: 'SHA256SUMS' }],
        };
        const check = (latest: string, pointer: string, damaged = false) =>
            summarizeReleaseStatus(tag, {
                ...deps([]),
                runCommand: (_command, args) => {
                    if (args[0] === 'api') {
                        return JSON.stringify({ tag_name: latest, draft: false, prerelease: false });
                    }
                    if (args[1] === 'download') {
                        return args.includes(marker) ? body : files.map(({ name, sha256 }) => sha256 + '  ' + name).join('\n');
                    }
                    return JSON.stringify(release);
                },
                verifyMirrorObjectsFn: (options) =>
                    verifyMirrorObjects({
                        ...options,
                        fetchFn: async (url) => {
                            if (String(url).endsWith('stable.json')) {
                                return Response.json({ release: { tag: pointer } });
                            }
                            if (String(url).endsWith('manifest.json')) {
                                return Response.json({
                                    release: { tag },
                                    assets: [...files, { name: 'SHA256SUMS' }].map((file) =>
                                        damaged && file.name === marker ? { ...file, sha256: '0'.repeat(64) } : file,
                                    ),
                                });
                            }
                            return new Response(null);
                        },
                    }),
            });
        expect((await check(common, common)).complete).toBe(true);
        expect((await check(tag, common)).complete).toBe(false);
        expect((await check(common, tag)).complete).toBe(false);
        expect((await check(common, common, true)).complete).toBe(false);
    });

    it('accepts the native app, which has no Windows provenance files', async () => {
        const native = [...assets.filter((name) => !name.endsWith('-provenance.json')), 'evb-viewer-native.json'];
        expect((await summarizeReleaseStatus('v1.2.3', deps(native))).complete).toBe(true);
        const half = assets.filter((name) => !name.endsWith('win-x64-provenance.json'));
        expect((await summarizeReleaseStatus('v1.2.3', deps(half))).missing).toEqual([`EVB-Viewer-${version}-win-x64-provenance.json`]);
    });

    it('misses an Android package that the release was built with, although every file of it is gone', async () => {
        const android = Object.values(androidAssetNames('v1.2.3'));
        const built = [...assets, ...android];
        expect((await summarizeReleaseStatus('v1.2.3', deps(built))).complete).toBe(true);
        let requireAndroid: boolean | undefined;
        const status = await summarizeReleaseStatus(
            'v1.2.3',
            deps(assets, false, {
                recorded: built,
                verifyMirrorObjectsFn: async (options: { tag: string; requireAndroid?: boolean }) => {
                    requireAndroid = options.requireAndroid;
                    return servedMirror(options);
                },
            }),
        );
        expect(status).toMatchObject({ complete: false, state: 'blocked', missing: android });
        expect(requireAndroid).toBe(true);
        const optional = `EVB-Viewer-${version}-x64-setup.exe.blockmap`;
        const lost = await summarizeReleaseStatus('v1.2.3', deps(assets, false, { recorded: [...assets, optional] }));
        expect(lost.missing).toEqual([optional]);
    });

    it('requires a published nightly, stable latest, exact workflow and complete signed Android set', async () => {
        const tag = 'v1.2.4-nightly.20261215.5';
        const desktop = assets.map((name) => name.replace(version, tag.slice(1)));
        const apk = androidAssetNames(tag);
        const files = [...desktop, ...Object.values(apk)];
        const release = { tagName: tag, isDraft: false, isPrerelease: true, publishedAt: '2026-12-15T04:00:00Z' };
        const latest = { tag_name: 'v1.2.3', draft: false, prerelease: false };
        const options = {
            env: {
                EVB_ANDROID_SIGNING_CERT_SHA256: 'shared-cert',
            },
            runCommand: (_command: string, args: string[]) => {
                if (args[0] === 'variable') {
                    expect(args).toEqual(['variable', 'get', 'EVB_ANDROID_TRUSTED_OTA_KEYS']);
                    return 'shared-keys\n';
                }
                if (args[1] === 'download') {
                    return checksums(files);
                }
                return JSON.stringify(args[0] === 'api' ? latest : { ...release, assets: files.map((name) => ({ name })) });
            },
            listWorkflowRunsFn: () => [
                { displayTitle: `Release ${tag}`, url: 'wrong-run' },
                { displayTitle: `Nightly ${tag}`, url: 'correct-run' },
            ],
            verifyMirrorObjectsFn: async (input: Parameters<typeof verifyMirrorObjects>[0]) => {
                expect(input).toMatchObject({
                    channel: 'nightly',
                    requireAndroid: true,
                    env: { EVB_ANDROID_SIGNING_CERT_SHA256: 'shared-cert', EVB_ANDROID_TRUSTED_OTA_KEYS: 'shared-keys' },
                });
                return servedMirror(input);
            },
        };
        await expect(summarizeReleaseStatus(tag, options)).resolves.toMatchObject({ complete: true, workflow: { url: 'correct-run' } });
        const missingPins = await summarizeReleaseStatus(tag, {
            ...options,
            runCommand: (command: string, args: string[]) => {
                if (args[0] === 'variable') {
                    throw new Error('Shared signing pin not provisioned');
                }
                return options.runCommand(command, args);
            },
        });
        expect(missingPins.complete).toBe(false);
        expect(missingPins.mirror).toContain('Shared signing pin not provisioned');
        release.isPrerelease = false;
        expect((await summarizeReleaseStatus(tag, options)).complete).toBe(false);
        release.isPrerelease = true;
        latest.tag_name = tag;
        expect((await summarizeReleaseStatus(tag, options)).complete).toBe(false);
        latest.tag_name = 'v1.2.3';
        files.splice(files.indexOf(apk.signature), 1);
        await expect(summarizeReleaseStatus(tag, options)).resolves.toMatchObject({ complete: false, missing: [apk.signature] });
        files.splice(desktop.length);
        await expect(summarizeReleaseStatus(tag, options)).resolves.toMatchObject({
            complete: false,
            state: 'blocked',
            missing: Object.values(apk),
        });
        await expect(summarizeReleaseStatus('v1.2.4-nightly.20260230.1', options)).rejects.toThrow('Expected a release tag');
    });

    it('reports missing assets and keeps drafts in progress', async () => {
        const status = await summarizeReleaseStatus('v1.2.3', deps(assets.slice(0, 4), true));
        expect(status.complete).toBe(false);
        expect(status.state).toBe('in-progress');
        expect(status.missing).toContain('EVB-Viewer-1.2.3-arm64-setup.exe');
    });

    it('keeps a public release incomplete until the updater mirror is shown to serve it', async () => {
        for (const conclusion of ['failure', 'success']) {
            const status = await summarizeReleaseStatus(
                'v1.2.3',
                deps(assets, false, {
                    conclusion,
                    verifyMirrorObjectsFn: async () => {
                        throw new Error('Mirror channel points to v1.2.2, expected v1.2.3');
                    },
                }),
            );
            expect(status.complete, `${conclusion} run, mirror on the previous tag`).toBe(false);
            expect(status.mirror).toContain('v1.2.2');
        }
    });

    it('reports complete when the served result is proven, even after a failed earlier run', async () => {
        const status = await summarizeReleaseStatus('v1.2.3', deps(assets, false, { conclusion: 'failure' }));
        expect(status.complete).toBe(true);
        expect(status.mirror).toBe('matches v1.2.3');
    });

    it('keeps status incomplete when the manifest serves only its first asset', async () => {
        const status = await summarizeReleaseStatus('v1.2.3', {
            ...deps(assets, false, {
                verifyMirrorObjectsFn: (options) =>
                    verifyMirrorObjects({
                        ...options,
                        fetchFn: async (url) => {
                            const requestUrl = String(url);
                            if (requestUrl.endsWith('/stable.json')) {
                                return Response.json({ release: { tag: 'v1.2.3' } });
                            }
                            if (requestUrl.endsWith('/manifest.json')) {
                                return Response.json({
                                    release: { tag: 'v1.2.3' },
                                    assets: assets.map((name) => ({ name })),
                                });
                            }
                            return new Response(null, { status: requestUrl.endsWith(`/${assets[0]}`) ? 200 : 404 });
                        },
                    }),
            }),
            env: {
                MIRROR_S3_ENDPOINT: 'fixture',
                MIRROR_S3_BUCKET: 'fixture',
                MIRROR_S3_ACCESS_KEY_ID: 'fixture',
                MIRROR_S3_SECRET_KEY: 'fixture',
            },
            runCommand: deps(assets).runCommand,
        });
        expect(status.missing).toEqual([]);
        expect(status.complete).toBe(false);
        expect(status.mirror).toContain(`${assets[1]} returned HTTP 404`);
    });
    it('verifies the mirror with the repository Android pins when the shell lacks them', async () => {
        const base = deps(assets);
        let mirrorEnv: Record<string, string | undefined> = {};
        const status = await summarizeReleaseStatus('v1.2.3', {
            ...base,
            env: { EVB_ANDROID_SIGNING_CERT_SHA256: 'local-cert' },
            runCommand: (_command: string, args: string[]) =>
                args[0] === 'variable' ? `repo-${args[2]}\n` : base.runCommand(_command, args),
            verifyMirrorObjectsFn: async (options: { tag: string; env?: Record<string, string | undefined> }) => {
                mirrorEnv = options.env ?? {};
                return servedMirror(options);
            },
        });
        expect(status.complete).toBe(true);
        expect(mirrorEnv.EVB_ANDROID_TRUSTED_OTA_KEYS).toBe('repo-EVB_ANDROID_TRUSTED_OTA_KEYS');
        expect(mirrorEnv.EVB_ANDROID_SIGNING_CERT_SHA256, 'an explicit value wins').toBe('local-cert');
    });
});
