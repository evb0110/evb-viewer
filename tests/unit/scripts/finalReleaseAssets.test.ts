import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

const stable = '0.2.0';
const nightly = '0.2.1-nightly.20261226.1';
const floor = 'minimumSystemVersion: 10.0.17134';
type TProduct = 'electron' | 'native';
type TFiles = Map<string, string>;

const directories: string[] = [];
afterEach(async () => {
    await Promise.all(directories.splice(0).map((directory) => rm(directory, { force: true, recursive: true })));
});

const sha512 = (content: string) => createHash('sha512').update(content).digest('base64');
const entry = (name: string, content: string) => [`  - url: ${name}`, `    sha512: ${sha512(content)}`, `    size: ${content.length}`];

const marker = 'evb-viewer-native.json';
const commit = 'a'.repeat(40);

/** Both publish the same names. Electron adds block maps and Windows provenance, the native app its marker. */
function release(product: TProduct, version: string): TFiles {
    const prefix = `EVB-Viewer-${version}-`;
    const names = ['arm64.dmg', 'arm64.zip', 'x64-setup.exe', 'arm64-setup.exe', 'amd64.deb', 'arm64.deb'];
    const files: TFiles = new Map(names.map((name) => [prefix + name, `bytes of ${name}`]));
    if (product === 'electron') {
        for (const name of ['arm64.dmg', 'arm64.zip', 'x64-setup.exe', 'arm64-setup.exe']) {
            files.set(`${prefix}${name}.blockmap`, 'blocks');
        }
        files.set(`${prefix}win-x64-provenance.json`, '{}').set(`${prefix}win-arm64-provenance.json`, '{}');
    }
    if (product === 'native') {
        files.set(marker, JSON.stringify({ schema: 1, version, commit }) + '\n');
    }
    const feed = (listed: string[], extra: string[] = []) => {
        const [first = ''] = listed;
        return [
            `version: ${version}`,
            'files:',
            ...listed.flatMap((name) => entry(name, files.get(name) ?? '')),
            `path: ${first}`,
            `sha512: ${sha512(files.get(first) ?? '')}`,
            ...extra,
            "releaseDate: '2026-12-25T00:00:00.000Z'",
            '',
        ].join('\n');
    };
    const windowsExtra = product === 'native' ? [floor] : [];
    files.set('latest-win-x64.yml', feed([`${prefix}x64-setup.exe`], windowsExtra));
    files.set('latest-win-arm64.yml', feed([`${prefix}arm64-setup.exe`], windowsExtra));
    files.set('latest-mac.yml', feed([`${prefix}arm64.zip`, ...(product === 'electron' ? [`${prefix}arm64.dmg`] : [])]));
    return files;
}

async function check(files: TFiles, version = stable, env: Record<string, string> = {}) {
    const directory = await mkdtemp(join(tmpdir(), 'evb-final-assets-'));
    directories.push(directory);
    await Promise.all([...files].map(([name, content]) => writeFile(join(directory, name), content)));
    const { status, stderr } = spawnSync(
        process.execPath,
        ['scripts/release/assert-final-release-assets.mjs', directory, version, 'true'],
        {
            encoding: 'utf8',
            env: { EVB_RELEASE_CHANNEL: version.includes('-nightly.') ? 'nightly' : 'stable', ...env },
        },
    );
    return { status, stderr };
}

function edit(files: TFiles, name: string, change: (text: string) => string) {
    const before = files.get(name) ?? '';
    const after = change(before);
    expect(after, `the edit of ${name} changes nothing`).not.toBe(before);
    return new Map(files).set(name, after);
}

describe('final release files', () => {
    it.each([
        ['electron', stable],
        ['native', stable],
        ['electron', nightly],
        ['electron', '0.0.0-nightly.drill.1'],
        ['electron', '0.0.0-drill.1'],
    ] as const)('accepts a complete %s release %s', async (product, version) => {
        const files = release(product, version).set('release-shared-build.tar', 'tar').set('SHA256SUMS', 'sums');
        expect(await check(files, version)).toEqual({ status: 0, stderr: '' });
    });

    it.each([
        ['electron', stable],
        ['native', stable],
        ['electron', nightly],
        ['electron', '0.0.0-nightly.drill.1'],
    ] as const)('refuses swapped Windows feeds of an %s release %s', async (product, version) => {
        const files = release(product, version);
        const swapped = new Map(files)
            .set('latest-win-x64.yml', files.get('latest-win-arm64.yml') ?? '')
            .set('latest-win-arm64.yml', files.get('latest-win-x64.yml') ?? '');
        const result = await check(swapped, version);
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(`latest-win-x64.yml must list only EVB-Viewer-${version}-x64-setup.exe`);
    });

    const x64 = 'latest-win-x64.yml';
    const mac = 'latest-mac.yml';
    const dmg = `EVB-Viewer-${stable}-arm64.dmg`;
    const line =
        (pattern: RegExp, by = '') =>
        (text: string) =>
            text.replace(pattern, by);
    it.each<[string, TProduct, string, (text: string) => string, string]>([
        ['a native Windows feed without the oldest Windows', 'native', x64, line(/^minimumSystemVersion.*\n/mu), 'minimumSystemVersion'],
        ['a native Windows feed with another oldest Windows', 'native', x64, line(/17134/u, '19041'), 'minimumSystemVersion'],
        ['an Electron Windows feed with an oldest Windows', 'electron', x64, (text) => `${text}${floor}\n`, 'minimumSystemVersion'],
        ['a macOS feed with an oldest system', 'native', mac, (text) => `${text}minimumSystemVersion: 14.0.0\n`, 'minimumSystemVersion'],
        ['a feed without the size', 'native', x64, line(/^ {4}size.*\n/mu), 'size'],
        ['a feed without the hash of the entry', 'native', x64, line(/^ {4}sha512.*\n/mu), 'sha512'],
        ['a feed without the second hash', 'native', x64, line(/^sha512.*\n/mu), 'sha512'],
        ['a feed with a wrong size', 'native', x64, line(/size: \d+/u, 'size: 7'), 'size'],
        ['a second Windows entry', 'electron', x64, (text) => text.replace(/^(?: {2,}.*\n)+/mu, '$&$&'), x64],
        ['a second Windows entry in one line', 'electron', x64, line(/^path/mu, '  - { url: other.exe }\npath'), x64],
        ['a share of the users', 'native', x64, (text) => `${text}stagingPercentage: 10\n`, 'stagingPercentage'],
        ['a second path', 'native', mac, (text) => `${text}path: ${dmg}\n`, 'path'],
        [
            'a macOS feed that updates from the disk image',
            'native',
            mac,
            () =>
                [
                    'version: 0.2.0',
                    'files:',
                    ...entry(dmg, 'bytes of arm64.dmg'),
                    `path: ${dmg}`,
                    `sha512: ${sha512('bytes of arm64.dmg')}`,
                ].join('\n'),
            'arm64.zip',
        ],
    ])('refuses %s', async (_, product, name, change, message) => {
        const result = await check(edit(release(product, stable), name, change));
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(name);
        expect(result.stderr).toContain(message);
    });

    it.each([`EVB-Viewer-${stable}-ia32-setup.exe`, 'EVB-Viewer-0.1.637-arm64.zip', 'notes.txt', 'latest.yml', 'latest-linux.yml'])(
        'refuses the unexpected file %s',
        async (name) => {
            const files = release('native', stable);
            const result = await check(files.set(name, files.get('latest-win-x64.yml') ?? ''));
            expect(result.status).toBe(1);
            expect(result.stderr).toContain(`Unexpected final release asset: ${name}`);
        },
    );

    it('takes no release for the native app without its marker', async () => {
        const files = release('native', stable);
        files.delete(marker);
        expect((await check(files)).stderr).toContain('Missing final release asset');
        expect((await check(files, stable, { EVB_RELEASE_DESKTOP: 'native' })).stderr).toContain('ordered with the native desktop app');
    });

    it('refuses the marker of the native app in an Electron release', async () => {
        for (const version of [stable, nightly]) {
            const files = release('electron', version).set(marker, JSON.stringify({ schema: 1, version, commit }));
            expect((await check(files, version)).stderr).toContain('Unexpected final release asset');
        }
    });

    it('refuses a marker of another release', async () => {
        const wrong = edit(release('native', stable), marker, (text) => text.replace(stable, '0.2.1'));
        expect((await check(wrong)).stderr).toContain(marker);
        const files = release('native', stable);
        expect(await check(files, stable, { EVB_RELEASE_TARGET_SHA: commit })).toEqual({ status: 0, stderr: '' });
        expect((await check(files, stable, { EVB_RELEASE_TARGET_SHA: 'b'.repeat(40) })).stderr).toContain(marker);
    });

    it('refuses a Nightly that lost its Windows provenance instead of taking it for the native app', async () => {
        const files = release('electron', nightly);
        files.delete(`EVB-Viewer-${nightly}-win-x64-provenance.json`);
        files.delete(`EVB-Viewer-${nightly}-win-arm64-provenance.json`);
        expect((await check(files, nightly)).stderr).toContain('Missing final release asset');
    });

    it('refuses an Electron build where the native app was ordered, and the other way round', async () => {
        for (const [ordered, built] of [
            ['native', 'electron'],
            ['electron', 'native'],
        ] as const) {
            const result = await check(release(built, stable), stable, { EVB_RELEASE_DESKTOP: ordered });
            expect(result.status).toBe(1);
            expect(result.stderr).toContain(`ordered with the ${ordered} desktop app`);
        }
    });
});
