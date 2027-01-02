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
        expect(maxActiveHeadRequests).toBe(8);
    });

    it('falls back to isolated S3 drill objects for stable when HTTP is unavailable', async () => {
        const tag = 'v0.0.0-drill.99';
        const root = 'evb-viewer/drill/99/';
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
                channel: 'stable',
                drillRunId: '99',
                env: { GITHUB_RUN_ID: '99' },
                fetchFn,
                createMirrorClientFn: createMirrorClientFn as never,
            }),
        ).resolves.toEqual({ publicRoute: false, tag });
        expect(commands[0]).toMatchObject({ input: { Key: `${root}channels/stable.json` } });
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

    it('verifies a Mac-only release while keeping GitHub latest and mirror stable.json on the common fallback', async () => {
        const sums = [
            { name: 'EVB-Viewer-1.2.4-arm64.dmg', sha256: 'a'.repeat(64) },
            { name: 'evb-viewer-mac-only.json', sha256: 'b'.repeat(64) },
        ];
        const makeFetch = (overrides: { latest?: unknown; macRelease?: unknown } = {}): typeof fetch => {
            const latest = overrides.latest ?? { tag_name: 'v1.2.3', draft: false, prerelease: false, assets: [] };
            const macRelease = overrides.macRelease ?? {
                tag_name: 'v1.2.4',
                draft: false,
                prerelease: false,
                assets: [{ name: 'evb-viewer-mac-only.json' }],
            };
            return async (url) => {
                const requestUrl = String(url);
                if (requestUrl.endsWith('/releases/latest')) {
                    return response(latest);
                }
                if (requestUrl.endsWith('/releases/tags/v1.2.4')) {
                    return response(macRelease);
                }
                if (requestUrl.endsWith('/channels/stable.json')) {
                    return response({ release: { tag: 'v1.2.3' } });
                }
                if (requestUrl.endsWith('/releases/v1.2.4/manifest.json')) {
                    return response({
                        release: { tag: 'v1.2.4' },
                        assets: [...sums, { name: 'SHA256SUMS', sha256: 'c'.repeat(64) }],
                    });
                }
                return response({}, 200);
            };
        };

        await expect(verify('v1.2.4', { repository: 'owner/repo', common: 'v1.2.3', sums, fetchFn: makeFetch() })).resolves.toMatchObject({
            publicRoute: true,
            tag: 'v1.2.4',
        });
        await expect(
            verify('v1.2.4', {
                repository: 'owner/repo',
                common: 'v1.2.3',
                sums,
                fetchFn: makeFetch({ latest: { tag_name: 'v1.2.4', draft: false, prerelease: false, assets: [] } }),
            }),
        ).rejects.toThrow('expected v1.2.3');
        await expect(
            verify('v1.2.4', {
                repository: 'owner/repo',
                common: 'v1.2.3',
                sums,
                fetchFn: makeFetch({
                    latest: { tag_name: 'v1.2.3', draft: false, prerelease: false, assets: [{ name: 'evb-viewer-mac-only.json' }] },
                }),
            }),
        ).rejects.toThrow('evb-viewer-mac-only.json');
        await expect(
            verify('v1.2.4', {
                repository: 'owner/repo',
                common: 'v1.2.3',
                sums,
                fetchFn: makeFetch({ macRelease: { tag_name: 'v1.2.4', draft: false, prerelease: false, assets: [] } }),
            }),
        ).rejects.toThrow('missing evb-viewer-mac-only.json');
    });
});
