// Check what the updater will read against what the signing job actually staged.
// Keep the YAML parser on the build runner, outside the publishing job.
import { hash } from 'node:crypto';
import { lstat, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import * as v from 'valibot';
import { parse } from 'yaml';
import { isReleaseTagForChannel } from '../../packages/contracts/releaseChannels.mjs';
import { assertDesktopAssetSize, windowsFloor } from './desktopReleaseFiles.mjs';
import { nativeInstallerNames, type INativeBuild, type INativeTarget } from './nativeArtifacts';

export async function verifyNativeFeed(target: INativeTarget, version: string, directory: string, identity?: INativeBuild['identity']) {
    if (target.platform === 'linux') {
        return;
    }
    const { primary, other } = nativeInstallerNames(target, version, identity);
    const [url, metadata] = target.platform === 'darwin' ? other : [primary, ...other];
    if (!url || !metadata) {
        throw new Error('Missing native update pair');
    }
    assertDesktopAssetSize(url, (await lstat(join(directory, url))).size);
    assertDesktopAssetSize(metadata, (await lstat(join(directory, metadata))).size);
    const installer = await readFile(join(directory, url));
    const sha512 = hash('sha512', installer, 'base64');
    const needsWindowsFloor =
        target.platform === 'win32' && (identity === 'native-nightly' || isReleaseTagForChannel('v' + version, 'stable'));
    const schema = v.strictObject({
        version: v.literal(version),
        path: v.literal(url),
        sha512: v.literal(sha512),
        files: v.strictTuple([v.strictObject({ url: v.literal(url), sha512: v.literal(sha512), size: v.literal(installer.length) })]),
        minimumSystemVersion: needsWindowsFloor ? v.literal(windowsFloor) : v.optional(v.undefined()),
        releaseDate: v.pipe(v.string(), v.isoTimestamp()),
    });
    v.parse(schema, parse(await readFile(join(directory, metadata), 'utf8')));
}
