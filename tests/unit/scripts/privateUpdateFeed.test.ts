import { execFile } from 'node:child_process';
import { createHash, X509Certificate } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { promisify } from 'node:util';
import { createRequire } from 'node:module';
import { describe, expect, it } from 'vitest';
import * as v from 'valibot';
import {
    DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL,
    DEFAULT_UPDATES_MIRROR_METADATA_URL,
    DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL,
} from '@contracts/updateMirrorDefaults.mjs';

import { scrubPackageDiagnostics } from '../../../scripts/release/rehearsal/nativeDrill';

// The Vitest @electron alias points into the app source tree.
const { createPackage, extractFile }: typeof import('@electron/asar') = createRequire(import.meta.url)('@electron/asar');
const run = promisify(execFile);
const scripts = resolve('scripts/release/rehearsal');
const config = join(scripts, 'predecessorFeedConfig.mjs');
const origin = 'http://127.0.0.1:47191';
const bundle = [
    'const owner="evb0110",repo="evb-viewer",base=`https://github.com/${owner}/${repo}/releases/download`',
    JSON.stringify('https://evb-viewer.com/api/releases/latest'),
    JSON.stringify(DEFAULT_UPDATES_MIRROR_METADATA_URL),
    JSON.stringify(DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL),
    JSON.stringify(DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL),
].join(';\n');
const hash = (bytes: string | Buffer) => createHash('sha256').update(bytes).digest('hex');

describe('private release rehearsal', () => {
    it('loads only the host artifacts and rejects foreign updater metadata on the private feed', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'private-matrix-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const result = await run(process.execPath, ['--import', 'tsx', resolve('tests/unit/scripts/privateUpdateMatrix.ts'), root], {
            timeout: 30000,
        });
        expect(result.stdout).toContain('Verified five private installer routes');
        expect(result.stdout).toContain('Next withdrawal fell back to earlier release');
        expect(result.stdout).toContain('Next withdrawal preserved both Electron channels');
        expect(result.stdout).toContain('Verified native Nightly bindings and rejected substitution');
    }, 35000);

    it('refuses local builds through the hosted drill entry point', async () => {
        await expect(
            run(process.execPath, ['--import', 'tsx', join(scripts, 'nativeDrill.ts')], {
                env: { ...process.env, GITHUB_REF_PROTECTED: 'false' },
                timeout: 10000,
            }),
        ).rejects.toThrow(/requires a protected release run on a hosted runner/u);
    }, 15000);

    it('scrubs signing secrets while keeping package rejection reasons visible', () => {
        const fakePfx = 'A'.repeat(72);
        const scrubbed = scrubPackageDiagnostics(
            `Error: Missing bundled DLL dependency "gdiplus.dll" for evb-viewer-next.exe\nsigntool /p super-secret-pw WIN_CSC_LINK=${fakePfx}`,
            ['super-secret-pw', fakePfx],
        );
        expect(scrubbed).toContain('Missing bundled DLL dependency "gdiplus.dll"');
        expect(scrubbed).not.toContain('super-secret-pw');
        expect(scrubbed).not.toContain(fakePfx);
        expect(scrubbed).toContain('[REDACTED]');
    });

    it('serves the Landing handlers and feeds for both channels and rejects inactive, withdrawn and corrupt releases', async ({
        onTestFinished,
    }) => {
        const root = await mkdtemp(join(tmpdir(), 'private-update-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const work = join(root, 'run');
        // A hosted toolchain can supply its own CA extensions. LibreSSL appends
        // -addext to these defaults, producing a duplicate rejected by webpki.
        const defaults = join(root, 'openssl.cnf');
        await writeFile(
            defaults,
            '[req]\ndistinguished_name=dn\nx509_extensions=v3_ca\n[dn]\n[v3_ca]\nbasicConstraints=critical,CA:TRUE\nsubjectAltName=DNS:host-default.invalid\n',
        );
        const result = await run(process.execPath, ['--import', 'tsx', join(scripts, 'privateFeed.ts'), '--smoke', '--work', work], {
            env: { ...process.env, OPENSSL_CONF: defaults },
            timeout: 30000,
        });
        expect(result.stdout).toContain('"ok":true');
        const ca = new X509Certificate(await readFile(join(work, 'tls', 'ca.der')));
        expect(ca.ca).toBe(true);
        expect(ca.subjectAltName).toBeUndefined();
        expect(ca.raw).toEqual(new X509Certificate(await readFile(join(work, 'tls', 'ca.pem'))).raw);
        for (const key of ['leaf.key', 'ca.key']) {
            await expect(readFile(join(work, 'tls', key))).rejects.toMatchObject({ code: 'ENOENT' });
        }
        const paths = v.parse(
            v.array(v.object({ path: v.string(), scheme: v.string() })),
            JSON.parse(await readFile(join(work, 'requests.json'), 'utf8')),
        );
        for (const prefix of [
            '/api/repos/evb0110/evb-viewer/releases/tags/',
            '/gh/evb0110/evb-viewer/releases/download/',
            '/assets/',
            '/objects/nightly/releases/',
            '/objects/releases/',
        ]) {
            expect(
                paths.some((r) => r.scheme === 'https' && r.path.startsWith(prefix)),
                prefix,
            ).toBe(true);
        }
    }, 35000);

    it('keeps one drill certificate for packages that are built before the feed runs', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'private-drill-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const tls = join(root, 'tls');
        const feed = (...args: string[]) =>
            run(process.execPath, ['--import', 'tsx', join(scripts, 'privateFeed.ts'), '--tls', tls, ...args], { timeout: 30000 });
        const printed = (await feed()).stdout.trim();
        expect(new X509Certificate(Buffer.from(printed, 'base64')).ca).toBe(true);
        await expect(readFile(join(tls, 'ca.key'))).rejects.toMatchObject({ code: 'ENOENT' });
        expect((await feed('--smoke', '--work', join(root, 'run'))).stdout).toContain('"ok":true');
        expect((await feed()).stdout.trim()).toBe(printed);
    }, 45000);

    it('rewrites only the private predecessor config and checks the recorded bytes after ASAR packaging', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'private-predecessor-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const source = join(root, 'export');
        const dist = join(source, 'dist-electron');
        await mkdir(dist, { recursive: true });
        const main = join(dist, 'main.js');
        await writeFile(main, bundle);
        const delta = join(root, 'delta.json');
        const rewrite = (url: string) =>
            run(process.execPath, [config, 'rewrite', '--origin', url, '--dist', dist, '--delta', delta], { timeout: 5000 });
        await expect(rewrite('https://example.invalid:1234')).rejects.toThrow(/loopback/u);
        await writeFile(main, bundle + ';' + bundle);
        await expect(rewrite(origin)).rejects.toThrow(/exactly once/u);
        expect(await readFile(main, 'utf8')).toBe(bundle + ';' + bundle);
        await writeFile(main, bundle);
        await rewrite(origin);
        const asar = join(root, 'app.asar');
        await createPackage(source, asar);
        const bytes = extractFile(asar, 'dist-electron/main.js');
        const recorded = v.parse(
            v.object({ files: v.array(v.object({ before: v.string(), after: v.string() })) }),
            JSON.parse(await readFile(delta, 'utf8')),
        );
        expect(recorded.files).toEqual([{ before: hash(bundle), after: hash(bytes) }]);
        for (const path of [
            '/landing/api/releases/latest',
            '/gh/evb0110/evb-viewer/releases/download',
            '/mirror/releases',
            '/mirror/nightly/releases',
        ]) {
            expect(bytes.toString()).toContain(origin + path);
        }
        const verify = (file: string) =>
            run(process.execPath, [config, 'verify-asar', '--asar', file, '--delta', delta], { timeout: 5000 });
        expect((await verify(asar)).stdout).toContain('"problems":[]');
        await writeFile(main, bundle);
        const stale = join(root, 'stale.asar');
        await createPackage(source, stale);
        await expect(verify(stale)).rejects.toMatchObject({ code: 1 });
    }, 15000);
});
