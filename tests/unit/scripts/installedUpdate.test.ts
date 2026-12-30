import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import { nativeMarker } from '@scripts/release/desktopReleaseFiles.mjs';
import { finish, plan, verifiedStage } from '@scripts/release/rehearsal/update/plan';

const commit = 'a'.repeat(40);
const nightly = '0.2.3-nightly.20261228.3';
async function packages(system: string, suffix: string, current = '0.2.2', candidate = '0.2.3') {
    const root = await createTestTemporaryDirectory('installed-release-');
    async function installer(version: string) {
        const dir = join(root, version);
        await mkdir(dir);
        const file = join(dir, 'EVB-Viewer-' + version + '-' + suffix);
        await writeFile(file, version);
        if (suffix.endsWith('.dmg')) {
            await writeFile(file.replace(/dmg$/u, 'zip'), 'ZIP ' + version);
        }
        await writeFile(join(dir, 'evb-viewer-native.json'), nativeMarker(version, commit));
        return file;
    }
    const outgoing = await installer('0.1.999');
    const published = await installer(current);
    const incoming = await installer(candidate);
    const common = [
        '--commit',
        commit,
        '--system',
        system,
        '--version',
        candidate,
        '--public-version',
        current,
        '--incoming',
        incoming,
        '--public',
        published,
        '--receipt',
        join(root, system + '.json'),
    ];
    return { root, incoming, outgoing, published, common, installer, args: [...common, '--outgoing', outgoing] };
}

describe('installed release package evidence', () => {
    it('keeps automatic updates distinct from interrupted-session replacement and binds both Mac formats', async () => {
        const { args, installer, common } = await packages('mac-arm64', 'arm64.dmg');
        const { receipt, routes } = await plan([...args, '--nightly', await installer(nightly), '--nightly-version', nightly]);
        expect(receipt.routes).toEqual([
            'outgoing-to-public',
            'public-to-incoming-replacement',
            'outgoing-to-nightly',
            'nightly-to-incoming-replacement',
            'public-to-nightly',
        ]);
        expect(routes.map(({ from, to, automatic }) => [from.version, to.version, automatic])).toEqual([
            ['0.1.999', '0.2.2', true],
            ['0.2.2', '0.2.3', false],
            ['0.1.999', nightly, true],
            [nightly, '0.2.3', false],
            ['0.2.2', nightly, true],
        ]);
        expect(receipt.incoming).toEqual({
            name: 'EVB-Viewer-0.2.3-arm64.dmg',
            sha256: createHash('sha256').update('0.2.3').digest('hex'),
            zip: { name: 'EVB-Viewer-0.2.3-arm64.zip', sha256: createHash('sha256').update('ZIP 0.2.3').digest('hex') },
        });
        const live = await plan([...common, '--live']);
        expect(live.receipt.routes).toEqual(['public-to-incoming']);
        expect(live.routes.map((route) => route.automatic)).toEqual([true]);
        await expect(plan([...args, '--live'])).rejects.toThrow();
    });

    it('selects the restart control of the installed reader, even when both readers target the same Nightly', async () => {
        const { args, common, installer } = await packages('mac-arm64', 'arm64.dmg', '0.2.4', '0.2.5');
        const preview = '0.2.5-nightly.20261230.5';
        const { routes } = await plan([...args, '--nightly', await installer(preview), '--nightly-version', preview]);
        expect(routes.map((route) => route.restartButton)).toEqual([
            'Version 0.2.4 is ready. Click to install and restart.',
            undefined,
            `Version ${preview} is ready. Click to install and restart.`,
            undefined,
            'Install and Restart',
        ]);
        expect((await plan([...common, '--live'])).routes[0]?.restartButton).toBe('Install and Restart');
        const next = await packages('linux-x64', 'amd64.deb', '0.2.5', '0.2.6');
        expect((await plan([...next.common, '--live'])).routes[0]?.restartButton).toBe(
            'Version 0.2.6 is ready. Click to install and restart.',
        );
    });

    it('withholds evidence for partial runs or changed packages and never overwrites a previous result', async () => {
        const { args, incoming } = await packages('linux-x64', 'amd64.deb');
        const check = await plan(args);
        const { destination, receipt } = check;
        await expect(finish(args, check, ['outgoing-to-public'])).rejects.toThrow('Incomplete');
        await writeFile(incoming, 'replacement');
        await expect(finish(args, check, receipt.routes)).rejects.toThrow('Package inputs changed');
        await expect(readFile(destination)).rejects.toMatchObject({ code: 'ENOENT' });
        await writeFile(incoming, '0.2.3');
        await finish(args, check, receipt.routes);
        expect(JSON.parse(await readFile(destination, 'utf8'))).toMatchObject({ result: 'passed', commit, routes: receipt.routes });
        await expect(finish(args, check, receipt.routes)).rejects.toMatchObject({ code: 'EEXIST' });
    });

    it.each(['amd64', 'arm64'])('rejects a mismatched %s Linux aggregate or commit', async (arch) => {
        const { args, outgoing, incoming } = await packages(arch === 'amd64' ? 'linux-x64' : 'linux-arm64', arch + '.deb');
        const { receipt } = await plan(args);
        expect(receipt.outgoing?.name).toBe(basename(outgoing));
        expect(receipt.incoming.name).toBe(basename(incoming));
        await expect(plan(args.map((value) => (value === commit ? 'b'.repeat(40) : value)))).rejects.toThrow();
        await expect(plan(args.map((value) => (value === incoming ? outgoing : value)))).rejects.toThrow();
    });

    it.each(['x64', 'arm64'])('checks the actual staged Windows %s bytes, version and installation scope', async (arch) => {
        const { args, root } = await packages('win-' + arch, arch + '-setup.exe');
        const { routes, receipt } = await plan(args);
        expect(receipt).toMatchObject({ installScope: 'current user', notCovered: ['all users, with elevation'] });
        const target = routes.at(0)?.to;
        if (!target) {
            throw new Error('Missing public target');
        }
        const { sha256, name } = target.payload;
        const path = join(root, sha256.slice(0, 16) + '-EVB-setup.exe');
        const stage = async (tag: string) =>
            writeFile(join(root, 'stage.json'), JSON.stringify({ schema: 1, tag, sha256, artifact: name, size: 5 }));
        await writeFile(path, '0.2.2');
        await stage('v0.2.1');
        await expect(verifiedStage(root, target, true)).rejects.toThrow();
        await stage('v0.2.2');
        await verifiedStage(root, target, true);
        await writeFile(path, '0.2.1');
        await expect(verifiedStage(root, target, true)).rejects.toThrow();
    });
});
