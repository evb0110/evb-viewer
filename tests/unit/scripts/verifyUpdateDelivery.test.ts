import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import { verifyUpdateDelivery } from '@scripts/release/verify-update-delivery.mjs';

const tag = 'v0.2.0';
const setup = 'EVB-Viewer-0.2.0-x64-setup.exe';
interface IAnswer {
    status?: number;
    body?: Buffer;
    cut?: boolean;
}

function feed(name: string, bytes: Buffer, floor = true) {
    const sha512 = createHash('sha512').update(bytes).digest('base64');
    return Buffer.from(
        `version: 0.2.0\nfiles:\n  - url: ${name}\n    sha512: ${sha512}\n    size: ${bytes.length}\npath: ${name}\nsha512: ${sha512}\n` +
            `${floor ? 'minimumSystemVersion: 10.0.17134\n' : ''}releaseDate: 2026-12-25T00:00:00.000Z\n`,
    );
}

function nativeRelease() {
    const files = new Map(
        ['arm64.dmg', 'arm64.zip', 'x64-setup.exe', 'arm64-setup.exe', 'amd64.deb', 'arm64.deb'].map((name) => [
            `EVB-Viewer-0.2.0-${name}`,
            Buffer.from(`bytes of ${name}`),
        ]),
    );
    const bytes = (name: string) => files.get(name) ?? Buffer.alloc(0);
    files.set('latest-win-x64.yml', feed(setup, bytes(setup)));
    files.set('latest-win-arm64.yml', feed('EVB-Viewer-0.2.0-arm64-setup.exe', bytes('EVB-Viewer-0.2.0-arm64-setup.exe')));
    files.set('latest-mac.yml', feed('EVB-Viewer-0.2.0-arm64.zip', bytes('EVB-Viewer-0.2.0-arm64.zip'), false));
    files.set('evb-viewer-native.json', Buffer.from('{}'));
    return files.set('release-shared-build.tar', Buffer.from('tar')).set('SHA256SUMS', Buffer.from('sums'));
}

/** GitHub, the mirror and the website on loopback. Like the real mirror, its HEAD answer has no length. */
async function startSources() {
    const files = nativeRelease();
    const answers = new Map<string, IAnswer[]>();
    let latest: unknown = { release: { tag }, assets: [] };
    const latestByOs = new Map<string, unknown>();
    const requests: string[] = [];
    const server = createServer((request, response) => {
        const path = request.url ?? '';
        requests.push(`${request.method} ${path}`);
        const parsed = new URL(path, 'http://127.0.0.1');
        const [, source = '', , name = ''] = parsed.pathname.split('/');
        const os = parsed.searchParams.get('os') ?? '';
        const known =
            source === 'website'
                ? Buffer.from(JSON.stringify(latestByOs.get(os) ?? latest))
                : name === 'release-shared-build.tar' && source === 'mirror'
                  ? undefined
                  : files.get(name);
        const queued = answers.get(`${source} ${name}`);
        const answer = (queued && queued.length > 1 ? queued.shift() : queued?.[0]) ?? {};
        const body = answer.body ?? known;
        if (!body || (answer.status ?? 200) !== 200) {
            response.writeHead(answer.status ?? 404).end();
            return;
        }
        if (request.method === 'HEAD') {
            response.writeHead(200, source === 'mirror' ? {} : { 'content-length': body.length }).end();
            return;
        }
        if (request.headers.range === 'bytes=0-0') {
            response.writeHead(206, { 'content-range': `bytes 0-0/${body.length}`, 'content-length': 1 }).end(body.subarray(0, 1));
            return;
        }
        response.writeHead(200, { 'content-length': body.length });
        if (answer.cut) {
            response.write(body.subarray(0, 3), () => response.destroy());
            return;
        }
        response.end(body);
    });
    await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
    const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    const directory = await createTestTemporaryDirectory('evb-delivery-');
    await Promise.all([...files].map(([name, bytes]) => writeFile(join(directory, name), bytes)));
    return {
        requests,
        setLatest: (value: unknown, os?: string) => (os === undefined ? (latest = value) : latestByOs.set(os, value)),
        answer: (source: 'github' | 'mirror' | 'website', name: string, ...list: IAnswer[]) => answers.set(`${source} ${name}`, list),
        check: (stage: 'before' | 'after', common?: string) =>
            verifyUpdateDelivery({
                stage,
                tag,
                directory,
                ...(common ? { common } : {}),
                retryDelayMs: 0,
                sources: { github: `${origin}/github`, mirror: `${origin}/mirror`, website: `${origin}/website/latest` },
            }),
        close: () => new Promise((done) => server.close(done)),
    };
}

let sources: Awaited<ReturnType<typeof startSources>>;
const log: string[] = [];
beforeEach(async () => {
    log.length = 0;
    vi.spyOn(console, 'log').mockImplementation((line: unknown) => void log.push(String(line)));
    sources = await startSources();
});
afterEach(async () => {
    vi.restoreAllMocks();
    await sources.close();
});

describe('what installed apps download', () => {
    it('is read completely from the mirror before the release is public', async () => {
        await sources.check('before');
        for (const name of [setup, 'EVB-Viewer-0.2.0-arm64-setup.exe', 'EVB-Viewer-0.2.0-arm64.zip']) {
            expect(sources.requests).toContain(`GET /mirror/${tag}/${name}`);
        }
        expect(sources.requests.filter((request) => !request.includes('/mirror/'))).toEqual([]);
        expect(sources.requests.join('\n'), 'the Store input is not on the mirror').not.toContain('release-shared-build.tar');
    });

    it('is read from GitHub and offered by the website after it is public', async () => {
        await sources.check('after');
        expect(sources.requests).toContain(`GET /github/${tag}/${setup}`);
        expect(sources.requests).toContain('GET /website/latest');
        expect(sources.requests.some((request) => request.includes('/mirror/'))).toBe(false);
    });

    it('may come after a cut or refused download', async () => {
        sources.answer('mirror', setup, { status: 503 }, {}, { cut: true }, {});
        await expect(sources.check('before')).resolves.toBeUndefined();
    });

    it.each<[string, string, IAnswer, string]>([
        ['a missing package', setup, { status: 404 }, 'HTTP 404'],
        ['other bytes of the same size', setup, { body: Buffer.from('bytes of x64-setup.exX') }, 'sha512'],
        ['a missing feed', 'latest-win-arm64.yml', { status: 404 }, 'HTTP 404'],
        ['another feed', 'latest-win-arm64.yml', { body: Buffer.from('version: 0.1.637\n') }, 'latest-win-arm64.yml'],
        ['a Linux package of another size', 'EVB-Viewer-0.2.0-amd64.deb', { body: Buffer.from('x') }, 'size'],
    ])('stops the promotion for %s and says that nobody has it yet', async (_, name, answer, reason) => {
        sources.answer('mirror', name, answer);
        const failure = await sources.check('before').then(
            () => '',
            (error: unknown) => String(error),
        );
        expect(failure).toContain(name);
        expect(failure).toContain(reason);
        expect(failure).toContain('still a draft');
        expect(failure).toContain('Run the failed job again');
    });

    it('names the two ways on when a public release fails', async () => {
        sources.answer('github', setup, { body: Buffer.from('bytes of x64-setup.exX') });
        await expect(sources.check('after')).rejects.toThrow(/already public[\s\S]*tag=v0\.2\.0[\s\S]*Withdraw a release/u);
    });

    it('accepts that the website still offers an earlier release, and says so', async () => {
        sources.setLatest({ release: { tag: 'v0.1.637' } });
        await sources.check('after');
        expect(log.join('\n')).toContain('::notice::The website offers v0.1.637, not v0.2.0');
    });

    it.each<[string, IAnswer, string]>([
        ['no release', { status: 503 }, 'HTTP 503'],
        ['more than installed apps read', { body: Buffer.alloc(16 * 1024 + 1, 0x20) }, '16384'],
        ['no stable release', { body: Buffer.from('{"release":{"tag":"v0.2.1-nightly.20261226.1"}}') }, 'no Stable release'],
    ])('fails when the website answers with %s', async (_, answer, reason) => {
        sources.answer('website', '', answer);
        await expect(sources.check('after')).rejects.toThrow(reason);
    });

    it('keeps bare, Windows and Linux website answers on common during a Mac-only release', async () => {
        sources.setLatest({ release: { tag: 'v0.1.9' } });
        sources.setLatest({ release: { tag } }, 'macos');
        await expect(sources.check('after', 'v0.1.9')).resolves.toBeUndefined();
        expect(sources.requests).toContain('GET /website/latest');
        expect(sources.requests).toContain('GET /website/latest?os=windows&arch=x64');
        expect(sources.requests).toContain('GET /website/latest?os=linux&arch=x64');
        expect(sources.requests).toContain('GET /website/latest?os=macos&arch=arm64');
        expect(log.join('\n')).toContain('keeps v0.1.9 for other systems');

        sources.setLatest({ release: { tag } }, 'windows');
        await expect(sources.check('after', 'v0.1.9')).rejects.toThrow('expected common fallback v0.1.9');
    });
});
