// Generates synthetic OTA vectors, never release artifacts or keys. The test
// seed is publicly specified by RFC 8032 §7.1, test 1.
import { createPrivateKey, createPublicKey, sign } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { androidNightlyVersionCode } from '../../../../packages/contracts/androidVersionCode.mjs';

const source = JSON.parse(readFileSync(new URL('./vectors.json', import.meta.url), 'utf8'));
const target = new URL('./nightly-vectors.json', import.meta.url);
const privateKey = createPrivateKey({
    key: Buffer.from('302e020100300506032b6570042204209d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60', 'hex'),
    format: 'der',
    type: 'pkcs8',
});
const key = createPublicKey(privateKey).export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');

/** @param {string} raw */
function signed(raw) {
    return { raw, signature: { alg: 'Ed25519', keyId: 'test', sig: sign(null, Buffer.from(raw), privateKey).toString('base64') } };
}

const vectors = Object.fromEntries(
    Object.entries(source.vectors).map(([name, fixture]) => {
        const manifest = JSON.parse(/** @type {{raw: string}} */ (fixture).raw);
        manifest.version += '-nightly.20261215.2';
        manifest.tag = 'v' + manifest.version;
        manifest.apk.name = 'EVB-Viewer-' + manifest.version + '-android-arm64.apk';
        manifest.apk.versionCode = androidNightlyVersionCode(manifest.version);
        return [name, signed(JSON.stringify(manifest, null, 2) + '\n')];
    }),
);
const wrong = JSON.parse(vectors.valid.raw);
wrong.apk.versionCode = 1_034_802; // Former independent allocator, never valid for this tag.
vectors.wrongApkCode = signed(JSON.stringify(wrong, null, 2) + '\n');

const content =
    JSON.stringify({ key, body: source.body, vectors, stableCompanion: signed(source.vectors.valid.raw) }, null, 2) + '\n';
if (process.argv.length === 2) {
    writeFileSync(target, content);
} else if (process.argv.length === 3 && process.argv[2] === '--check') {
    if (readFileSync(target, 'utf8') !== content) {
        throw new Error('Nightly Android OTA test vectors have drifted; rerun the fixture generator without --check.');
    }
} else {
    throw new Error('Usage: node tests/fixtures/android/ota/generate-shared-channel-vectors.mjs [--check]');
}
