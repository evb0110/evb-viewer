import { execFile } from 'node:child_process';
import { X509Certificate } from 'node:crypto';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { promisify } from 'node:util';
import { describe, expect, it } from 'vitest';
import * as v from 'valibot';
import { scrubPackageDiagnostics } from '../../../scripts/release/rehearsal/nativeDrill';

const run = promisify(execFile);
const scripts = resolve('scripts/release/rehearsal');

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
});
