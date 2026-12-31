/** Native installers are built from the checkout.
 * Bind each leg to its final signed bytes and checkout before artifact upload.
 * Finalization runs without node_modules, so keep this module dependency-free.
 */
import { createHash } from 'node:crypto';
import { copyFile, lstat, mkdir, readdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { MAC_ONLY_MARKER, NATIVE_MARKER, isReleaseTagForChannel, parseNightlyTag } from '../../packages/contracts/releaseChannels.mjs';
import { assertDesktopAssetSize } from './desktopReleaseFiles.mjs';

export interface INativeTarget {
    readonly platform: 'linux' | 'win32' | 'darwin';
    readonly arch: 'x64' | 'arm64';
}

export const nativeMatrix = {
    'mac-arm64': { platform: 'darwin', arch: 'arm64' },
    'win-x64': { platform: 'win32', arch: 'x64' },
    'win-arm64': { platform: 'win32', arch: 'arm64' },
    'linux-x64': { platform: 'linux', arch: 'x64' },
    'linux-arm64': { platform: 'linux', arch: 'arm64' },
} as const satisfies Readonly<Record<string, INativeTarget>>;

export type TNativePlatforms = 'mac' | 'all';

export function nativeTargets(platforms: TNativePlatforms) {
    // Mac arm64 is the only supported partial release. Windows and Linux pins
    // reference complete releases until they have their own publication markers.
    if (platforms !== 'all' && platforms !== 'mac') {
        throw new Error('Only Mac arm64 may be released separately');
    }
    return platforms === 'mac' ? { 'mac-arm64': nativeMatrix['mac-arm64'] } : nativeMatrix;
}

export function nativeInstallerNames({ platform, arch }: INativeTarget, version: string, identity?: INativeBuild['identity']) {
    const stable = identity === 'stable' || isReleaseTagForChannel('v' + version, 'stable');
    const nightly = identity === 'native-nightly';
    const base = (stable || nightly ? 'EVB-Viewer-' : 'EVB-Viewer-Next-') + version + '-';
    const feed = stable ? 'latest-' : nightly ? 'native-nightly-' : 'next-';
    if (platform === 'linux') {
        return { primary: base + (arch === 'x64' ? 'amd64' : arch) + '.deb', other: [] };
    }
    if (platform === 'win32') {
        return { primary: base + arch + '-setup.exe', other: [feed + 'win-' + arch + '.yml'] };
    }
    if (arch !== 'arm64') {
        throw new Error('The native macOS package requires Apple silicon');
    }
    return { primary: base + 'arm64.dmg', other: [base + 'arm64.zip', feed + 'mac.yml'] };
}

export function requiredDesktopFiles(version: string, platforms: TNativePlatforms, signedMac = true) {
    const files = Object.values(nativeTargets(platforms)).flatMap((target) => {
        const { primary, other } = nativeInstallerNames(target, version, 'stable');
        return [primary, ...other];
    });
    return [
        ...files.filter((name) => signedMac || name !== 'latest-mac.yml'),
        NATIVE_MARKER,
        ...(platforms === 'mac' ? [MAC_ONLY_MARKER] : []),
    ];
}

export interface INativeBuild {
    readonly identity: 'native-nightly' | 'nightly' | 'stable';
    readonly version: string;
    readonly commit: string;
}

async function binding(target: INativeTarget, build: INativeBuild, directory: string) {
    const slot = parseNightlyTag('v' + build.version);
    const versionFits =
        build.identity === 'stable' ? isReleaseTagForChannel('v' + build.version, 'stable') : slot && slot.baseVersion !== '0.0.1';
    if (!versionFits || !/^[0-9a-f]{40}$/u.test(build.commit)) {
        throw new Error('Invalid native release version, identity or commit');
    }
    const leg = Object.entries(nativeMatrix).find(([, item]) => item.platform === target.platform && item.arch === target.arch)?.[0];
    if (!leg) {
        throw new Error('Unexpected native release target');
    }
    const { primary, other } = nativeInstallerNames(target, build.version, build.identity);
    const assets = [];
    for (const name of [primary, ...other]) {
        const file = join(directory, name);
        const stat = await lstat(file);
        if (!stat.isFile() || !stat.size) {
            throw new Error('Expected a regular native release asset ' + name);
        }
        assertDesktopAssetSize(name, stat.size);
        const sha256 = createHash('sha256')
            .update(await readFile(file))
            .digest('hex');
        assets.push({ name, sha256, size: stat.size });
    }
    const receipt = { schemaVersion: 1, leg, commit: build.commit, version: build.version, identity: build.identity, assets };
    return { name: 'native-build-binding-' + leg + '.json', text: JSON.stringify(receipt) + '\n', assets };
}

export async function stageNativeLeg(target: INativeTarget, build: INativeBuild, installers: string, output: string) {
    const receipt = await binding(target, build, installers);
    await mkdir(output);
    for (const { name } of receipt.assets) {
        await copyFile(join(installers, name), join(output, name));
    }
    await writeFile(join(output, receipt.name), receipt.text, { flag: 'wx' });
    await verifyNativeLeg(target, build, output, output);
}

async function verifyNativeLeg(target: INativeTarget, build: INativeBuild, assets: string, receipts: string) {
    const expected = await binding(target, build, assets);
    // Reconstruct the entire record. Reject extra fields and changed bytes.
    const file = join(receipts, expected.name);
    if (!(await lstat(file)).isFile() || (await readFile(file, 'utf8')) !== expected.text) {
        throw new Error('Mismatched native release inputs for ' + expected.name);
    }
    return expected;
}

export async function verifyNativeMatrix(
    commit: string,
    version: string,
    assets: string,
    receipts: string,
    identity: INativeBuild['identity'] = 'nightly',
    platforms: TNativePlatforms = 'all',
) {
    const installers = new Set<string>();
    const verified = [];
    const bindings = new Set<string>();
    for (const target of Object.values(nativeTargets(platforms))) {
        const leg = await verifyNativeLeg(target, { identity, commit, version }, assets, receipts);
        bindings.add(leg.name);
        verified.push(...leg.assets);
        for (const { name } of leg.assets) {
            installers.add(name);
        }
    }
    for (const [directory, allowed] of [
        [assets, installers],
        [receipts, bindings],
    ] as const) {
        for (const name of await readdir(directory)) {
            if (!allowed.has(name)) {
                throw new Error('Unexpected Next release file ' + name);
            }
        }
    }
    return verified;
}
