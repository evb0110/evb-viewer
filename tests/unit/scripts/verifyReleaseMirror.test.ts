import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ASSET_VERIFY_CONCURRENCY, verify, verifyMirrorObjects } from '@scripts/release/verifyReleaseMirror.mjs';
import { shippedUpdaterLimits } from '@scripts/release/desktopReleaseFiles.mjs';
import { GetObjectCommand, HeadObjectCommand } from '@scripts/release/s3-sigv4-client.mjs';

function response(body: unknown, status = 200) {
    return new Response(JSON.stringify(body), { status });
}

const mirrorChannel = {
    release: { tag: 'v1.2.3' },
    assets: [{ name: 'package.deb' }],
};

function recordDelays() {
    const delays: number[] = [];
    return {
        delays,
        delayFn: async (milliseconds: number) => {
            delays.push(milliseconds);
        },
    };
}

describe('public release mirror verification', () => {
    let stderr: ReturnType<typeof vi.spyOn>;

    beforeEach(() => {
        stderr = vi.spyOn(process.stderr, 'write').mockReturnValue(true);
    });

    afterEach(() => {
        stderr.mockRestore();
    });

    it('requires GitHub latest, the updater channel and a served release asset to match', async () => {
        const requests: Array<[string, RequestInit | undefined]> = [];
        const fetchFn: typeof fetch = async (url, init) => {
            const requestUrl = url instanceof Request ? url.url : String(url);
            requests.push([requestUrl, init]);
            const value = requestUrl.includes('/releases/latest')
                ? { tag_name: 'v1.2.3' }
                : requestUrl.endsWith('/manifest.json')
                  ? {
                        release: { tag: 'v1.2.3' },
                        assets: [{ name: 'package.deb' }, { name: 'package two.exe' }],
                    }
                  : {
                        release: { tag: 'v1.2.3' },
                        assets: [{ name: 'package.deb' }, { name: 'package two.exe' }],
                    };
            return response(value);
        };

        await expect(
            verify('v1.2.3', {
                repository: 'owner/repo',
                fetchFn,
                env: { GH_TOKEN: 'run-token' },
            }),
        ).resolves.toMatchObject({
            publicRoute: true,
            tag: 'v1.2.3',
        });
        expect(requests.map(([url]) => url)).toHaveLength(5);
        // GitHub's API is asked as the run; the mirror's public routes stay anonymous.
        expect(requests.map(([, init]) => new Headers(init?.headers).get('authorization'))).toEqual([
            'Bearer run-token',
            null,
            null,
            null,
            null,
        ]);
        expect(requests.slice(3).map(([url, init]) => [url.split('/').at(-1), init?.method])).toEqual([
            ['package.deb', 'HEAD'],
            ['package%20two.exe', 'HEAD'],
        ]);
    });

    it('verifies a public nightly without using the production mirror or leaking credentials', async () => {
        const tag = 'v0.1.605-nightly.20261215.10';
        const requests: string[] = [];
        const fetchFn: typeof fetch = async (input, init) => {
            const url = new URL(String(input));
            requests.push(url.pathname);
            if (url.hostname === 'api.github.com') {
                expect(new Headers(init?.headers).get('authorization')).toBe('Bearer fixture');
                return url.pathname.endsWith('/latest')
                    ? response({ tag_name: 'v0.1.604', prerelease: false, draft: false })
                    : response({ tag_name: tag, prerelease: true, draft: false, published_at: '2026-12-15T03:00:00Z' });
            }
            expect(new Headers(init?.headers).has('authorization')).toBe(false);
            expect(url.pathname).toContain('/evb-viewer/nightly/');
            return response({ release: { tag }, assets: [{ name: 'test.deb' }] });
        };
        const opts = { channel: 'nightly', repository: 'owner/repo', env: { GH_TOKEN: 'fixture' }, fetchFn };
        await expect(verify(tag, opts)).resolves.toEqual({ tag, publicRoute: true });
        expect(requests).toEqual([
            '/repos/owner/repo/releases/latest',
            `/repos/owner/repo/releases/tags/${tag}`,
            expect.stringMatching(/\/nightly\/channels\/nightly\.json$/u),
            expect.stringContaining(`/nightly/releases/${tag}/manifest.json`),
            expect.stringContaining(`/nightly/releases/${tag}/test.deb`),
        ]);
        await expect(verify(tag, { ...opts, fetchFn: async () => response({ tag_name: tag }) })).rejects.toThrow('latest');
        await expect(
            verify(tag, { ...opts, fetchFn: async () => response({ tag_name: 'v0.1.604', draft: false, prerelease: false }) }),
        ).rejects.toThrow('published prerelease');
        await expect(verify(tag, { ...opts, channel: 'stable' })).rejects.toThrow('stable');
        await expect(verify('--latest', opts)).rejects.toThrow('nightly');
    });

    it('isolates nightly drills by run, including fallbacks; refuses a wrong public channel', async () => {
        const tag = 'v0.0.0-nightly.drill.102';
        const options = { channel: 'nightly', tag, drillRunId: '102', env: { GITHUB_RUN_ID: '102' } };
        const paths: string[] = [];
        const fetchFn: typeof fetch = async (input) => {
            paths.push(new URL(String(input)).pathname);
            return response({ release: { tag }, assets: [{ name: 'drill.zip' }] });
        };
        await expect(verifyMirrorObjects({ ...options, fetchFn })).resolves.toEqual({ tag, publicRoute: true });
        expect(paths).toHaveLength(3);
        expect(paths[0]).toContain('/evb-viewer/nightly/drill/102/channels/nightly.json');
        expect(paths[2]).toContain(`/evb-viewer/nightly/drill/102/releases/${tag}/drill.zip`);
        const noIo = vi.fn(fetchFn);
        await expect(verifyMirrorObjects({ ...options, drillRunId: '12', fetchFn: noIo })).rejects.toThrow('run ID');
        await expect(verifyMirrorObjects({ ...options, fetchFn: noIo, env: { GITHUB_RUN_ID: '12' } })).rejects.toThrow('GITHUB_RUN_ID');
        await expect(verifyMirrorObjects({ ...options, fetchFn: noIo, env: {} })).rejects.toThrow('GITHUB_RUN_ID');
        await expect(verifyMirrorObjects({ ...options, channel: 'stable', fetchFn: noIo })).rejects.toThrow('stable drill tag');
        await expect(verifyMirrorObjects({ ...options, tag: 'v0.0.0-drill.102', fetchFn: noIo })).rejects.toThrow('nightly drill tag');
        expect(noIo).not.toHaveBeenCalled();
        await expect(verifyMirrorObjects({ ...options, fetchFn: async () => response(mirrorChannel) })).rejects.toThrow(
            'Mirror channel points',
        );
    });

    it.each([200, 404])('requires the second public asset, allowing a Range fallback (status=%s)', async (secondStatus) => {
        const attempts: Array<[string, RequestInit | undefined]> = [];
        const fetchFn: typeof fetch = async (url, init) => {
            const requestUrl = String(url);
            if (requestUrl.endsWith('stable.json')) {
                return response({ release: { tag: 'v1.2.3' } });
            }
            if (requestUrl.endsWith('manifest.json')) {
                return response({
                    release: { tag: 'v1.2.3' },
                    assets: [{ name: 'first.deb' }, { name: 'second.exe' }],
                });
            }
            attempts.push([requestUrl, init]);
            return response({}, requestUrl.endsWith('/second.exe') ? (init?.method === 'HEAD' ? 405 : secondStatus) : 200);
        };
        const verification = verifyMirrorObjects({
            tag: 'v1.2.3',
            fetchFn,
        });
        if (secondStatus === 200) {
            await expect(verification).resolves.toMatchObject({ publicRoute: true });
        } else {
            await expect(verification).rejects.toThrow('Mirror release asset second.exe returned HTTP 404');
        }
        expect(attempts.map(([url, init]) => [url.split('/').at(-1), init])).toEqual([
            ['first.deb', { method: 'HEAD' }],
            ['second.exe', { method: 'HEAD' }],
            ['second.exe', { headers: { Range: 'bytes=0-0' } }],
        ]);
    });

    it('retries a rejected mirror read and then verifies the release', async () => {
        const { delays, delayFn } = recordDelays();
        const requests: string[] = [];
        const fetchFn: typeof fetch = async (url) => {
            const requestUrl = String(url);
            requests.push(requestUrl);
            if (requests.length === 1) {
                throw new TypeError('fetch failed', { cause: new Error('Connect Timeout Error') });
            }
            return response(mirrorChannel);
        };

        await expect(verifyMirrorObjects({ tag: 'v1.2.3', fetchFn, delayFn })).resolves.toMatchObject({ publicRoute: true });
        expect(requests).toHaveLength(4);
        expect(requests[0]).toBe(requests[1]);
        expect(delays).toEqual([5_000]);
        expect(stderr).toHaveBeenCalledTimes(1);
        expect(String(stderr.mock.calls[0]?.[0])).toBe(
            `GET ${requests[0]} failed (fetch failed: Connect Timeout Error); retrying in 5s (2/3).\n`,
        );
    });

    it('fails with the network reason after three rejected mirror reads', async () => {
        const { delays, delayFn } = recordDelays();
        const requests: string[] = [];
        const fetchFn: typeof fetch = async (url) => {
            requests.push(String(url));
            throw new TypeError('fetch failed', { cause: new Error('read ECONNRESET') });
        };

        await expect(verifyMirrorObjects({ tag: 'v1.2.3', fetchFn, delayFn })).rejects.toThrow(
            /^GET https:\/\/\S+\/stable\.json failed: fetch failed: read ECONNRESET$/u,
        );
        expect(requests).toHaveLength(3);
        expect(delays).toEqual([5_000, 15_000]);
        expect(stderr).toHaveBeenCalledTimes(2);
    });

    it.each([502, 503, 504])('retries a gateway status from the mirror (status=%s)', async (status) => {
        const { delays, delayFn } = recordDelays();
        let channelReads = 0;
        const fetchFn: typeof fetch = async (url) => {
            if (String(url).endsWith('stable.json')) {
                channelReads += 1;
                return channelReads < 3 ? response({}, status) : response(mirrorChannel);
            }
            return response(mirrorChannel);
        };

        await expect(verifyMirrorObjects({ tag: 'v1.2.3', fetchFn, delayFn })).resolves.toMatchObject({ publicRoute: true });
        expect(channelReads).toBe(3);
        expect(delays).toEqual([5_000, 15_000]);
        expect(String(stderr.mock.calls[0]?.[0])).toContain(`failed (HTTP ${status}); retrying in 5s (2/3).`);
    });

    it.each([
        ['a missing channel', response({}, 404), 'returned HTTP 404'],
        ['a server error', response({}, 500), 'returned HTTP 500'],
        ['a channel naming another tag', response({ release: { tag: 'v1.2.2' } }), 'Mirror channel points to v1.2.2, expected v1.2.3'],
    ])('fails on %s without retrying', async (_case, channel, message) => {
        const { delays, delayFn } = recordDelays();
        const requests: string[] = [];
        const fetchFn: typeof fetch = async (url) => {
            requests.push(String(url));
            return channel.clone();
        };

        await expect(verifyMirrorObjects({ tag: 'v1.2.3', fetchFn, delayFn })).rejects.toThrow(message);
        expect(requests).toHaveLength(1);
        expect(delays).toEqual([]);
        expect(stderr).not.toHaveBeenCalled();
    });

    it('parallelizes public asset HEAD checks up to ASSET_VERIFY_CONCURRENCY', async () => {
        const assetNames = Array.from({ length: 16 }, (_, index) => `asset-${String(index).padStart(2, '0')}.bin`);
        let activeHeadRequests = 0;
        let maxActiveHeadRequests = 0;
        const firstBatchGate = Promise.withResolvers<void>();
        const fetchFn: typeof fetch = async (url, init) => {
            const requestUrl = String(url);
            if (requestUrl.endsWith('stable.json')) {
                return response({ release: { tag: 'v1.2.3' } });
            }
            if (requestUrl.endsWith('manifest.json')) {
                return response({
                    release: { tag: 'v1.2.3' },
                    assets: assetNames.map((name) => ({ name })),
                });
            }
            expect(init?.method).toBe('HEAD');
            activeHeadRequests += 1;
            maxActiveHeadRequests = Math.max(maxActiveHeadRequests, activeHeadRequests);
            if (activeHeadRequests === ASSET_VERIFY_CONCURRENCY) {
                firstBatchGate.resolve();
            }
            await firstBatchGate.promise;
            activeHeadRequests -= 1;
            return response({}, 200);
        };

        await expect(verifyMirrorObjects({ tag: 'v1.2.3', fetchFn })).resolves.toMatchObject({ publicRoute: true, tag: 'v1.2.3' });
        expect(ASSET_VERIFY_CONCURRENCY).toBe(8);
        expect(maxActiveHeadRequests).toBe(ASSET_VERIFY_CONCURRENCY);
    });

    it.each([
        { channel: 'stable', tag: 'v0.0.0-drill.99', root: 'evb-viewer/drill/99/' },
        { channel: 'nightly', tag: 'v0.0.0-nightly.drill.99', root: 'evb-viewer/nightly/drill/99/' },
    ])('falls back to isolated S3 drill objects for $channel when HTTP is unavailable', async ({ channel, tag, root }) => {
        const commands: unknown[] = [];
        const fetchFn: typeof fetch = async () => response({}, 404);
        const manifest = {
            release: { tag },
            assets: [{ name: 'a.deb' }, { name: 'b.dmg' }],
        };
        const createMirrorClientFn = vi.fn(() => ({
            bucket: 'releases',
            client: {
                send: vi.fn(async (command: unknown) => {
                    commands.push(command);
                    if (command instanceof GetObjectCommand) {
                        return {
                            Body: {
                                transformToString: async () => JSON.stringify(manifest),
                            },
                        };
                    }
                    if (command instanceof HeadObjectCommand) {
                        return { ContentLength: 10 };
                    }
                    throw new Error(`Unexpected drill command: ${String(command)}`);
                }),
            },
        }));

        await expect(
            verifyMirrorObjects({
                tag,
                channel,
                drillRunId: '99',
                env: { GITHUB_RUN_ID: '99' },
                fetchFn,
                createMirrorClientFn: createMirrorClientFn as never,
            }),
        ).resolves.toEqual({ publicRoute: false, tag });
        expect(commands[0]).toMatchObject({ input: { Key: `${root}channels/${channel}.json` } });
        expect(commands[1]).toMatchObject({ input: { Key: `${root}releases/${tag}/manifest.json` } });
        expect(commands.filter((command) => command instanceof HeadObjectCommand).map((command) => command.input.Key)).toEqual([
            `${root}releases/${tag}/a.deb`,
            `${root}releases/${tag}/b.dmg`,
        ]);
    });

    it('accepts a public GitHub release record at 2 MiB and refuses 2 MiB + 1 byte', async () => {
        const limit = shippedUpdaterLimits.releaseRecordBytes;
        const makeRecord = (targetBytes: number) => {
            const base = JSON.stringify({ tag_name: 'v1.2.3', draft: false, prerelease: false, body: '' });
            const text = JSON.stringify({
                tag_name: 'v1.2.3',
                draft: false,
                prerelease: false,
                body: 'r'.repeat(targetBytes - Buffer.byteLength(base, 'utf8')),
            });
            expect(Buffer.byteLength(text, 'utf8')).toBe(targetBytes);
            return text;
        };
        const fetchWithRecord =
            (recordText: string): typeof fetch =>
            async (url) => {
                const requestUrl = String(url);
                if (requestUrl.includes('/releases/latest')) {
                    return new Response(recordText, { status: 200 });
                }
                return response({ release: { tag: 'v1.2.3' }, assets: [{ name: 'package.deb' }] });
            };

        await expect(verify('v1.2.3', { repository: 'owner/repo', fetchFn: fetchWithRecord(makeRecord(limit)) })).resolves.toMatchObject({
            publicRoute: true,
            tag: 'v1.2.3',
        });
        await expect(verify('v1.2.3', { repository: 'owner/repo', fetchFn: fetchWithRecord(makeRecord(limit + 1)) })).rejects.toThrow(
            String(limit),
        );
    });
});
