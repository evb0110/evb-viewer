import { createHash, createPrivateKey, createPublicKey, sign, verify } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { lstat, mkdir, readFile, readdir, writeFile } from 'node:fs/promises';
import { join, posix, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { gzipSync, gunzipSync } from 'node:zlib';
import { androidVersionCode } from './androidVersionCode.mjs';
import { hashFile } from './release-hash.mjs';
import { DRILL_TAG_PATTERN, RELEASE_TAG_PATTERN } from './releaseTag.mjs';

const shaPattern = /^[a-f0-9]{64}$/u;
const keyPattern = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/u;
const maxFileBytes = 128 * 1024 * 1024;
const maxBundleBytes = 256 * 1024 * 1024;
const maxEntries = 25_000;
const Ed25519Spki = Buffer.from('302a300506032b6570032100', 'hex');
const sha256 = (/** @type {Buffer} */ bytes) => createHash('sha256').update(bytes).digest('hex');
const isPositive = (/** @type {unknown} */ value) => typeof value === 'number' && Number.isSafeInteger(value) && value > 0;
/** @param {string} value */
const isArchiveFile = (value) =>
    /^[A-Za-z0-9_][A-Za-z0-9_.@/-]{0,511}$/u.test(value) && value.split('/').every((part) => part !== '' && part !== '.' && part !== '..');

/** @param {string} tag */
export function androidAssetNames(tag) {
    if (!RELEASE_TAG_PATTERN.test(tag) && !DRILL_TAG_PATTERN.test(tag)) {
        throw new Error('Invalid Android release tag');
    }
    const prefix = `EVB-Viewer-${tag.slice(1)}-android`;
    return {
        apk: `${prefix}-arm64.apk`,
        manifest: `${prefix}-web-manifest.json`,
        signature: `${prefix}-web-manifest.json.sig`,
        zip: `${prefix}-web.zip`,
        provenance: `${prefix}-arm64-provenance.json`,
    };
}

/** @param {string} pins */
export function parseAndroidOtaTrust(pins) {
    const trust = new Map();
    for (const entry of pins.split(',').filter(Boolean)) {
        const [id, b64, extra] = entry.split(':');
        const raw = Buffer.from(b64 ?? '', 'base64');
        if (!keyPattern.test(id ?? '') || extra !== undefined || raw.length !== 32 || raw.toString('base64') !== b64 || trust.has(id)) {
            throw new Error('Invalid or duplicate Ed25519 OTA public-key pin');
        }
        trust.set(id, createPublicKey({ key: Buffer.concat([Ed25519Spki, raw]), type: 'spki', format: 'der' }));
    }
    if (trust.size === 0 || trust.size > 2) {
        throw new Error('Exactly one or two trusted Android OTA public keys must be pinned');
    }
    return trust;
}

/** @param {string} root @param {string} [current] @returns {Promise<string[]>} */
async function bundleFiles(root, current = '') {
    const entries = await readdir(join(root, current), { withFileTypes: true });
    const files = [];
    for (const entry of entries) {
        const name = posix.join(current, entry.name);
        if (!isArchiveFile(name)) {
            throw new Error(`Non-portable Android bundle path: ${name}`);
        }
        if (entry.isDirectory()) {
            files.push(...(await bundleFiles(root, name)));
        } else if (entry.isFile()) {
            files.push(name);
        } else {
            throw new Error(`Android bundle entry is not a regular file: ${name}`);
        }
    }
    return files.sort();
}

/** @param {string} path @returns {Promise<Buffer>} */
async function readBounded(path) {
    const info = await lstat(path);
    if (!info.isFile() || info.size > maxFileBytes) {
        throw new Error(`Android release file too large or not regular: ${path}`);
    }
    return readFile(path);
}

function jsonBytes(/** @type {unknown} */ value) {
    return Buffer.from(`${JSON.stringify(value, null, 2)}\n`);
}

/** @param {{tag: string, artifactDirectory: string, bundle: string, metadataFile: string, blobDirectory: string,
 * apkSigningCert: string, apkVersionCode: number, minShellVersionCode: number, keyId: string, privateKeyFile: string,
 * trustedKeys: string, commitSha: string}} options */
export async function createAndroidReleaseArtifacts({
    tag,
    artifactDirectory,
    bundle,
    metadataFile,
    blobDirectory,
    apkSigningCert,
    apkVersionCode,
    minShellVersionCode,
    keyId,
    privateKeyFile,
    trustedKeys,
    commitSha,
}) {
    const names = androidAssetNames(tag);
    const version = tag.slice(1);
    const metadata = JSON.parse((await readBounded(metadataFile)).toString('utf8'));
    const wantedCode = androidVersionCode(DRILL_TAG_PATTERN.test(tag) ? '0.0.0' : version, DRILL_TAG_PATTERN.test(tag));
    if (
        metadata.version !== version ||
        apkVersionCode !== wantedCode ||
        !shaPattern.test(apkSigningCert) ||
        !/^[a-f0-9]{40}$/u.test(commitSha) ||
        !isPositive(minShellVersionCode) ||
        minShellVersionCode > apkVersionCode
    ) {
        throw new Error('Android release metadata does not match the exact tag, commit, shell floor, or signing identity');
    }
    const trust = parseAndroidOtaTrust(trustedKeys);
    const pinned = trust.get(keyId);
    const signer = createPrivateKey(await readBounded(privateKeyFile));
    if (!pinned || signer.asymmetricKeyType !== 'ed25519' || !createPublicKey(signer).equals(pinned)) {
        throw new Error('OTA private key does not match the pinned Ed25519 public key');
    }
    const paths = await bundleFiles(bundle);
    if (paths.length > maxEntries || !paths.includes(metadata.entry)) {
        throw new Error('Android web bundle is incomplete or too large');
    }
    const files = [];
    let totalBytes = 0;
    await mkdir(blobDirectory, { recursive: true });
    for (const path of paths) {
        const bytes = await readBounded(join(bundle, path));
        totalBytes += bytes.length;
        if (totalBytes > maxBundleBytes) {
            throw new Error('Android web bundle exceeds its size budget');
        }
        const sha = sha256(bytes);
        const gz = gzipSync(bytes, { level: 9 });
        await writeFile(join(blobDirectory, `${sha}.gz`), gz);
        files.push({ path, sha256: sha, size: bytes.length, gzSize: gz.length });
    }
    const apkPath = join(artifactDirectory, names.apk);
    const apkInfo = await lstat(apkPath);
    if (!apkInfo.isFile() || !isPositive(apkInfo.size)) {
        throw new Error('Expected a regular, non-empty signed Android APK');
    }
    const manifest = {
        schema: 'evb-android-web-bundle/1',
        tag,
        version,
        commitSha,
        bridgeAbi: metadata.bridgeAbi,
        minShellVersionCode,
        minWebViewMajor: metadata.minWebViewMajor,
        storageSchema: metadata.storageSchema,
        entry: metadata.entry,
        files,
        totalBytes,
        apk: {
            name: names.apk,
            sha256: await hashFile(apkPath),
            size: apkInfo.size,
            versionCode: apkVersionCode,
            signingCertSha256: apkSigningCert,
        },
    };
    validateManifest(manifest, tag, apkSigningCert);
    const manifestBytes = jsonBytes(manifest);
    await writeFile(join(artifactDirectory, names.manifest), manifestBytes, { flag: 'wx' });
    await writeFile(
        join(artifactDirectory, names.signature),
        jsonBytes({ keyId, alg: 'Ed25519', sig: sign(null, manifestBytes, signer).toString('base64') }),
        { flag: 'wx' },
    );
    const zipPath = resolve(artifactDirectory, names.zip);
    execFileSync('zip', ['-q', '-X', zipPath, '-@'], { cwd: bundle, input: `${paths.join('\n')}\n` });
    // Package digest plus the complete byte inventory of APK ZIP entries.
    const apkEntries = apkInventory(apkPath);
    await writeFile(
        join(artifactDirectory, names.provenance),
        jsonBytes({
            schemaVersion: 2,
            commitSha,
            version,
            arch: 'arm64',
            apk: manifest.apk,
            webBundleManifestSha256: sha256(manifestBytes),
            apkEntries,
        }),
        { flag: 'wx' },
    );
    return manifest;
}

/** @param {string} archive */
function getArchiveEntries(archive) {
    const listing = execFileSync('unzip', ['-Z1', resolve(archive)], { encoding: 'utf8' })
        .trimEnd()
        .split('\n')
        .filter((entry) => !entry.endsWith('/'));
    if (listing.length > maxEntries || new Set(listing).size !== listing.length || listing.some((path) => !isArchiveFile(path))) {
        throw new Error('Unsafe or duplicate Android ZIP entries');
    }
    return listing.sort();
}

/** @param {string} archive @param {string} entry */
function readArchiveEntry(archive, entry) {
    return execFileSync('unzip', ['-p', resolve(archive), entry], { maxBuffer: maxFileBytes });
}

/** @param {string} archive */
function apkInventory(archive) {
    return getArchiveEntries(archive).map((path) => {
        const bytes = readArchiveEntry(archive, path);
        return { path, sha256: sha256(bytes), size: bytes.length };
    });
}

function validateManifest(/** @type {any} */ manifest, /** @type {string} */ tag, /** @type {string} */ certificate) {
    const expected = androidAssetNames(tag);
    const drill = DRILL_TAG_PATTERN.test(tag);
    if (
        manifest?.schema !== 'evb-android-web-bundle/1' ||
        manifest.tag !== tag ||
        manifest.version !== tag.slice(1) ||
        !/^[a-f0-9]{40}$/u.test(manifest.commitSha) ||
        !isPositive(manifest.bridgeAbi) ||
        !isPositive(manifest.minWebViewMajor) ||
        !isPositive(manifest.minShellVersionCode) ||
        !isPositive(manifest.storageSchema?.writes) ||
        !Array.isArray(manifest.storageSchema?.reads) ||
        !manifest.storageSchema.reads.every(isPositive) ||
        !manifest.storageSchema.reads.includes(manifest.storageSchema.writes) ||
        manifest.entry !== 'index.html' ||
        !Array.isArray(manifest.files) ||
        manifest.files.length > maxEntries ||
        manifest.apk?.name !== expected.apk ||
        !shaPattern.test(manifest.apk.sha256) ||
        !isPositive(manifest.apk.size) ||
        manifest.apk.versionCode !== androidVersionCode(drill ? '0.0.0' : manifest.version, drill) ||
        manifest.minShellVersionCode > manifest.apk.versionCode ||
        !shaPattern.test(certificate) ||
        manifest.apk.signingCertSha256 !== certificate
    ) {
        throw new Error('Invalid Android signed web manifest or APK identity');
    }
    /** @type {Set<string>} */
    const paths = new Set();
    let total = 0;
    for (const file of manifest.files) {
        if (
            typeof file.path !== 'string' ||
            !isArchiveFile(file.path) ||
            paths.has(file.path.toLowerCase()) ||
            !shaPattern.test(file.sha256) ||
            !Number.isSafeInteger(file.size) ||
            file.size < 0 ||
            file.size > maxFileBytes ||
            !isPositive(file.gzSize) ||
            file.gzSize > maxFileBytes
        ) {
            throw new Error('Invalid or duplicate Android manifest file entry');
        }
        paths.add(file.path.toLowerCase());
        total += file.size;
    }
    if (
        !manifest.files.some((/** @type {{path: string}} */ file) => file.path === manifest.entry) ||
        total !== manifest.totalBytes ||
        total > maxBundleBytes
    ) {
        throw new Error('Android manifest has a wrong total byte count or missing entry point');
    }
}

/** @param {Buffer} bytes @param {string} detachedSignature @param {{tag: string, trustedKeys: string, certificate: string}} options */
export function verifySignedAndroidManifest(bytes, detachedSignature, { tag, trustedKeys, certificate }) {
    if (bytes.length > 8 * 1024 * 1024 || detachedSignature.length > 2_048) {
        throw new Error('Oversized Android OTA metadata');
    }
    const signature = JSON.parse(detachedSignature);
    const key = parseAndroidOtaTrust(trustedKeys).get(signature.keyId);
    const sig = Buffer.from(signature.sig ?? '', 'base64');
    if (
        !key ||
        signature.alg !== 'Ed25519' ||
        sig.length !== 64 ||
        sig.toString('base64') !== signature.sig ||
        !verify(null, bytes, key, sig)
    ) {
        throw new Error('Android OTA manifest signature verification failed');
    }
    const manifest = JSON.parse(bytes.toString('utf8'));
    validateManifest(manifest, tag, certificate);
    return manifest;
}

/** @param {{artifactDirectory: string, tag: string, trustedKeys: string, certificate: string, commitSha?: string | undefined}} options */
export async function assertAndroidReleaseAssets({ artifactDirectory, tag, trustedKeys, certificate, commitSha }) {
    const names = androidAssetNames(tag);
    const path = (/** @type {string} */ name) => join(artifactDirectory, name);
    const bytes = await readBounded(path(names.manifest));
    const manifest = verifySignedAndroidManifest(bytes, (await readBounded(path(names.signature))).toString('utf8'), {
        tag,
        trustedKeys,
        certificate,
    });
    if (commitSha && manifest.commitSha !== commitSha) {
        throw new Error('Android release artifacts do not name the expected commit');
    }
    const apk = path(names.apk);
    const apkInfo = await lstat(apk);
    if (!apkInfo.isFile() || apkInfo.size !== manifest.apk.size || (await hashFile(apk)) !== manifest.apk.sha256) {
        throw new Error('Signed Android APK bytes do not match the OTA manifest');
    }
    const zip = path(names.zip);
    const entryNames = getArchiveEntries(zip);
    if (
        entryNames.join('\n') !==
        manifest.files
            .map((/** @type {{path: string}} */ file) => file.path)
            .sort()
            .join('\n')
    ) {
        throw new Error('Android web ZIP entries do not match the signed manifest');
    }
    for (const file of manifest.files) {
        const entry = readArchiveEntry(zip, file.path);
        if (entry.length !== file.size || sha256(entry) !== file.sha256) {
            throw new Error(`Android web ZIP bytes do not match for ${file.path}`);
        }
    }
    const apkEntries = apkInventory(apk);
    const embeddedFiles = apkEntries.filter(({ path }) => path.startsWith('assets/public/'));
    const signedFiles = [...manifest.files].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
    if (
        embeddedFiles.length !== signedFiles.length ||
        embeddedFiles.some(
            ({ path, size, sha256 }, i) =>
                path !== `assets/public/${signedFiles[i].path}` || size !== signedFiles[i].size || sha256 !== signedFiles[i].sha256,
        )
    ) {
        throw new Error('Embedded APK web content differs from the signed Android bundle');
    }
    const provenance = JSON.parse((await readBounded(path(names.provenance))).toString('utf8'));
    if (
        provenance.schemaVersion !== 2 ||
        provenance.commitSha !== manifest.commitSha ||
        provenance.arch !== 'arm64' ||
        provenance.version !== manifest.version ||
        provenance.webBundleManifestSha256 !== sha256(bytes) ||
        !isDeepStrictEqual(provenance.apk, manifest.apk) ||
        !isDeepStrictEqual(provenance.apkEntries, apkEntries)
    ) {
        throw new Error('Android build provenance is missing or does not bind the validated artifacts');
    }
    return manifest;
}

/** @param {string} path @param {{sha256: string, gzSize: number, size: number}} file */
export async function readVerifiedAndroidBlob(path, file) {
    const gz = await readBounded(path);
    verifyAndroidBlobBytes(gz, file);
    return gz;
}

/** @param {Buffer} gz @param {{sha256: string, gzSize: number, size: number}} file */
export function verifyAndroidBlobBytes(gz, file) {
    if (gz.length !== file.gzSize) {
        throw new Error(`Android OTA blob compressed size mismatch: ${file.sha256}`);
    }
    const raw = gunzipSync(gz, { maxOutputLength: file.size || 1 });
    if (raw.length !== file.size || sha256(raw) !== file.sha256) {
        throw new Error(`Android OTA blob content mismatch: ${file.sha256}`);
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const [command, tag, artifactDirectory] = process.argv.slice(2);
    if (!tag || !artifactDirectory) {
        throw new Error('Usage: androidReleaseArtifacts.mjs <create|verify> <tag> <artifact-directory>');
    }
    const env = process.env;
    if (command === 'create') {
        await createAndroidReleaseArtifacts({
            tag,
            artifactDirectory,
            bundle: env.EVB_ANDROID_WEB_PUBLIC ?? 'android/app/src/main/assets/public',
            metadataFile: env.EVB_ANDROID_WEB_META ?? 'android/app/src/main/assets/evb-web-manifest.json',
            blobDirectory: env.EVB_ANDROID_WEB_BLOBS ?? '.tmp/android-release-blobs',
            apkSigningCert: env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
            apkVersionCode: Number(env.EVB_ANDROID_VERSION_CODE),
            minShellVersionCode: Number(env.EVB_ANDROID_MIN_SHELL_VERSION_CODE),
            keyId: env.EVB_ANDROID_OTA_KEY_ID ?? '',
            privateKeyFile: env.EVB_ANDROID_OTA_PRIVATE_KEY_FILE ?? '',
            trustedKeys: env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
            commitSha: env.EVB_RELEASE_TARGET_SHA ?? '',
        });
    } else if (command === 'verify') {
        await assertAndroidReleaseAssets({
            artifactDirectory,
            tag,
            trustedKeys: env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
            certificate: env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
            commitSha: env.EVB_RELEASE_TARGET_SHA,
        });
    } else {
        throw new Error('Unknown Android artifact validation mode');
    }
}
