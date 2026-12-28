// Checks the five signed legs of a native stable release and leaves its public
// files in <root>/assets. Runs without a package install, like publish-next.mjs.
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { run } from './cut-release.mjs';
import { MAC_ONLY_MARKER } from './releaseTag.mjs';
import { macOnlyMarker, nativeMarker, nativeMarkerFile } from './desktopReleaseFiles.mjs';
import { verifyNativeMatrix } from './nativeArtifacts.ts';
import { collect } from './publish-next.mjs';

const root = process.argv[2];
const { EVB_RELEASE_TARGET_SHA: sha, EVB_RELEASE_VERSION: version } = process.env;
assert.ok(root && sha && version, 'Usage: verify-native-stable.mjs <directory with legs/>');
assert.equal(run('git', ['rev-parse', 'HEAD']), sha);
const common = process.env.EVB_STABLE_MAC_COMMON;
const platforms = common ? 'mac' : 'all';
const { assets, receipts } = await collect(root, version, 'stable', platforms);
const files = await verifyNativeMatrix(sha, version, assets, receipts, 'stable', platforms);
if (common) {
    await writeFile(join(assets, MAC_ONLY_MARKER), macOnlyMarker(version, sha, common), { flag: 'wx' });
}
await writeFile(join(assets, nativeMarkerFile), nativeMarker(version, sha), { flag: 'wx' });
console.log(JSON.stringify(files, null, 2));
