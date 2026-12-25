// Checks the five signed legs of a native stable release and leaves its public
// files in <root>/assets. Runs without a package install, like publish-next.mjs.
import assert from 'node:assert/strict';
import { run } from './cut-release.mjs';
import { verifyNativeMatrix } from './nativeArtifacts.ts';
import { collect } from './publish-next.mjs';

const root = process.argv[2];
const { EVB_RELEASE_TARGET_SHA: sha, EVB_RELEASE_VERSION: version } = process.env;
assert.ok(root && sha && version, 'Usage: verify-native-stable.mjs <directory with legs/>');
assert.equal(run('git', ['rev-parse', 'HEAD']), sha);
const { assets, receipts } = await collect(root, version, 'stable');
const files = await verifyNativeMatrix(sha, version, assets, receipts, 'stable');
console.log(JSON.stringify(files, null, 2));
