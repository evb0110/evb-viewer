import {describe, expect, it} from 'vitest';
import {verify, verifyMirrorObjects} from '@scripts/release/verifyReleaseMirror.mjs';

function response(body: unknown, status = 200) {
    return new Response(JSON.stringify(body), {status});
}

describe('public release mirror verification', () => {
    it('requires GitHub latest, the updater channel and a served release asset to match', async () => {
        const requests: Array<[string, RequestInit | undefined]> = [];
        const fetchFn: typeof fetch = async (url, init) => {
            const requestUrl = url instanceof Request ? url.url : String(url);
            requests.push([requestUrl, init]);
            const value = requestUrl.includes('/releases/latest')
                ? {tag_name: 'v1.2.3'}
                : requestUrl.endsWith('/manifest.json')
                  ? {
                        release: {tag: 'v1.2.3'},
                        assets: [{name: 'package.deb'}, {name: 'package two.exe'}],
                    }
                  : {
                        release: {tag: 'v1.2.3'},
                        assets: [{name: 'package.deb'}, {name: 'package two.exe'}],
                    };
            return response(value);
        };

        await expect(
            verify('v1.2.3', {
                repository: 'owner/repo',
                fetchFn,
                env: {GH_TOKEN: 'run-token'},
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
                return response({release: {tag: 'v1.2.3'}});
            }
            if (requestUrl.endsWith('manifest.json')) {
                return response({
                    release: {tag: 'v1.2.3'},
                    assets: [{name: 'first.deb'}, {name: 'second.exe'}],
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
            await expect(verification).resolves.toMatchObject({publicRoute: true});
        } else {
            await expect(verification).rejects.toThrow('Mirror release asset second.exe returned HTTP 404');
        }
        expect(attempts.map(([url, init]) => [url.split('/').at(-1), init])).toEqual([
            ['first.deb', {method: 'HEAD'}],
            ['second.exe', {method: 'HEAD'}],
            ['second.exe', {headers: {Range: 'bytes=0-0'}}],
        ]);
    });
});
