import { createHash, randomUUID } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, readFile, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const CHECKSUM_FILENAME = 'SHA256SUMS';
const CHECKSUM_LINE_PATTERN = /^([a-f0-9]{64}) {2}(.+)$/u;
export const CHECKSUM_HASH_CONCURRENCY = 6;

/** @typedef {{name: string, sha256: string}} IChecksumEntry */

/**
 * Hashes a list of artifact basenames in parallel with bounded concurrency,
 * returning hashes in the exact input order.
 *
 * @param {string} artifactDirectory
 * @param {string[]} assetNames
 * @param {number} [concurrency]
 * @returns {Promise<Map<string, string>>}
 */
async function hashAssetsInParallel(artifactDirectory, assetNames, concurrency = CHECKSUM_HASH_CONCURRENCY) {
    /** @type {string[]} */
    const results = new Array(assetNames.length);
    let nextIndex = 0;
    let failed = false;
    const width = Math.max(1, Math.min(concurrency, assetNames.length));
    const worker = async () => {
        while (!failed && nextIndex < assetNames.length) {
            const index = nextIndex;
            nextIndex += 1;
            const name = assetNames[index];
            if (name === undefined) {
                continue;
            }
            results[index] = await hashFile(join(artifactDirectory, name));
        }
    };
    const outcomes = await Promise.allSettled(
        Array.from({ length: width }, () =>
            worker().catch((error) => {
                failed = true;
                throw error;
            }),
        ),
    );
    const firstFailure = outcomes.find((outcome) => outcome.status === 'rejected');
    if (firstFailure) {
        throw firstFailure.reason;
    }
    /** @type {Map<string, string>} */
    const hashes = new Map();
    for (let index = 0; index < assetNames.length; index += 1) {
        const name = assetNames[index];
        const sha256 = results[index];
        if (name !== undefined && sha256 !== undefined) {
            hashes.set(name, sha256);
        }
    }
    return hashes;
}

/** @param {string} artifactDirectory @returns {Promise<{assetNames: string[], checksumPath: string, contents: string, hashes: Map<string, string>}>} */
export async function generateReleaseChecksums(artifactDirectory) {
    const assetNames = await releaseAssetNames(artifactDirectory);
    const hashes = await hashAssetsInParallel(artifactDirectory, assetNames);
    const lines = assetNames.map((name) => `${hashes.get(name)}  ${name}`);
    const contents = `${lines.join('\n')}\n`;
    const checksumPath = join(artifactDirectory, CHECKSUM_FILENAME);
    const temporaryPath = join(artifactDirectory, `.${CHECKSUM_FILENAME}.${randomUUID()}.tmp`);
    try {
        await writeFile(temporaryPath, contents, {
            encoding: 'utf8',
            flag: 'wx',
        });
        await rename(temporaryPath, checksumPath);
    } finally {
        await rm(temporaryPath, { force: true });
    }
    return {
        assetNames,
        checksumPath,
        contents,
        hashes,
    };
}

/** @param {string} artifactDirectory @param {string[]} assetNames @param {ReadonlyMap<string, string>} hashes @returns {Promise<Map<string, {sha256: string, size: number, mtimeMs: number}>>} */
async function attachFileMetadata(artifactDirectory, assetNames, hashes) {
    /** @type {Map<string, {sha256: string, size: number, mtimeMs: number}>} */
    const metadataByName = new Map();
    await Promise.all(
        assetNames.map(async (name) => {
            const info = await lstat(join(artifactDirectory, name));
            const sha256 = hashes.get(name);
            if (sha256) {
                metadataByName.set(name, {
                    sha256,
                    size: info.size,
                    mtimeMs: info.mtimeMs,
                });
            }
        }),
    );
    return metadataByName;
}

/** @param {string} artifactDirectory @param {{knownHashes?: ReadonlyMap<string, {sha256: string, size: number, mtimeMs: number}> | undefined}} [options] @returns {Promise<{assetNames: string[]}>} */
export async function verifyReleaseChecksums(artifactDirectory, { knownHashes } = {}) {
    const assetNames = await releaseAssetNames(artifactDirectory);
    const checksumPath = join(artifactDirectory, CHECKSUM_FILENAME);
    const checksumStat = await lstat(checksumPath);
    if (!checksumStat.isFile()) {
        throw new Error(`${CHECKSUM_FILENAME} must be a regular file`);
    }
    const listedAssets = parseChecksumManifest(await readFile(checksumPath, 'utf8'));
    const actualSet = new Set(assetNames);
    const listedSet = new Set(listedAssets.map((asset) => asset.name));
    const missing = assetNames.filter((name) => !listedSet.has(name));
    const unexpected = listedAssets.map((asset) => asset.name).filter((name) => !actualSet.has(name));
    if (missing.length > 0 || unexpected.length > 0) {
        throw new Error(
            `Release asset set does not match ${CHECKSUM_FILENAME}; missing: ${formatNames(missing)}; ` +
                `unexpected: ${formatNames(unexpected)}`,
        );
    }
    /** @type {Map<string, string>} */
    const verifiedKnownHashes = new Map();
    if (knownHashes && knownHashes.size > 0) {
        await Promise.all(
            listedAssets.map(async (asset) => {
                const known = knownHashes.get(asset.name);
                if (!known) {
                    return;
                }
                const current = await lstat(join(artifactDirectory, asset.name));
                if (current.isFile() && current.size === known.size && current.mtimeMs === known.mtimeMs) {
                    verifiedKnownHashes.set(asset.name, known.sha256);
                }
            }),
        );
    }
    const assetsToHash = listedAssets.filter((asset) => !verifiedKnownHashes.has(asset.name)).map((asset) => asset.name);
    const computedHashes = assetsToHash.length > 0 ? await hashAssetsInParallel(artifactDirectory, assetsToHash) : new Map();
    for (const asset of listedAssets) {
        const actualSha256 = verifiedKnownHashes.get(asset.name) ?? computedHashes.get(asset.name);
        if (actualSha256 !== asset.sha256) {
            throw new Error(`Checksum mismatch for release asset: ${asset.name}`);
        }
    }
    return { assetNames };
}

/**
 * Generates SHA256SUMS and verifies the written manifest on disk without
 * redundantly re-hashing unchanged artifact files a second time.
 *
 * @param {string} artifactDirectory
 * @returns {Promise<{assetNames: string[], checksumPath: string, contents: string, hashes: Map<string, string>}>}
 */
export async function generateAndVerifyReleaseChecksums(artifactDirectory) {
    const generated = await generateReleaseChecksums(artifactDirectory);
    const knownWithMeta = await attachFileMetadata(artifactDirectory, generated.assetNames, generated.hashes);
    await verifyReleaseChecksums(artifactDirectory, { knownHashes: knownWithMeta });
    return generated;
}

/** @param {string} contents @returns {IChecksumEntry[]} */
export function parseChecksumManifest(contents) {
    if (!contents.endsWith('\n') || contents.length === 1) {
        throw new Error(`${CHECKSUM_FILENAME} must be non-empty and end with a newline`);
    }
    const lines = contents.slice(0, -1).split('\n');
    const assets = [];
    const portableNames = new Set();
    for (const line of lines) {
        const match = CHECKSUM_LINE_PATTERN.exec(line);
        if (!match) {
            throw new Error(`Invalid ${CHECKSUM_FILENAME} line: ${JSON.stringify(line)}`);
        }
        const sha256 = match[1];
        const rawName = match[2];
        if (sha256 === undefined || rawName === undefined) {
            throw new Error(`Invalid ${CHECKSUM_FILENAME} line: ${JSON.stringify(line)}`);
        }
        const name = validateAssetBasename(rawName);
        const portableName = portableAssetName(name);
        if (portableNames.has(portableName)) {
            throw new Error(`Duplicate release asset basename in ${CHECKSUM_FILENAME}: ${name}`);
        }
        portableNames.add(portableName);
        assets.push({
            name,
            sha256,
        });
    }
    return assets;
}

/** @param {string} artifactDirectory @returns {Promise<string[]>} */
async function releaseAssetNames(artifactDirectory) {
    const entries = await readdir(artifactDirectory, { withFileTypes: true });
    const names = [];
    for (const entry of entries) {
        if (entry.name === CHECKSUM_FILENAME) {
            continue;
        }
        if (!entry.isFile()) {
            throw new Error(`Release artifact must be a regular file: ${JSON.stringify(entry.name)}`);
        }
        names.push(entry.name);
    }
    return validateReleaseAssetNames(names);
}

/** @param {string[]} assetNames @returns {string[]} */
export function validateReleaseAssetNames(assetNames) {
    const names = [];
    const portableNames = new Set();
    for (const assetName of assetNames) {
        const name = validateAssetBasename(assetName);
        const portableName = portableAssetName(name);
        if (portableNames.has(portableName)) {
            throw new Error(`Release asset basenames are not portable and unique: ${name}`);
        }
        portableNames.add(portableName);
        names.push(name);
    }
    if (names.length === 0) {
        throw new Error('Release asset names must not be empty');
    }
    return names.sort();
}

/** @param {string} name @returns {string} */
function validateAssetBasename(name) {
    if (
        name !== basename(name) ||
        name === '.' ||
        name === '..' ||
        name.normalize('NFC') !== name ||
        name.trim() !== name ||
        name.includes('/') ||
        name.includes('\\') ||
        [...name].some((character) => {
            const codePoint = character.codePointAt(0);
            return codePoint !== undefined && (codePoint <= 0x1f || codePoint === 0x7f);
        }) ||
        portableAssetName(name) === portableAssetName(CHECKSUM_FILENAME)
    ) {
        throw new Error(`Unsafe release asset basename: ${JSON.stringify(name)}`);
    }
    return name;
}

/** @param {string} name @returns {string} */
function portableAssetName(name) {
    return name.normalize('NFC').toLowerCase();
}

/** @param {string[]} names @returns {string} */
function formatNames(names) {
    return names.length > 0 ? names.join(', ') : '(none)';
}

/** @param {string} filePath @returns {Promise<string>} */
async function hashFile(filePath) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(filePath)) {
        hash.update(chunk);
    }
    return hash.digest('hex');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const [command, artifactDirectory, ...extraArguments] = process.argv.slice(2);
    const verifyAfterGenerate = command === 'generate' && extraArguments.length === 1 && extraArguments[0] === '--verify';
    if (
        !artifactDirectory ||
        (!verifyAfterGenerate && extraArguments.length > 0) ||
        (command !== 'generate' && command !== 'generate-and-verify' && command !== 'verify')
    ) {
        throw new Error('Usage: release-checksums.mjs <generate|generate-and-verify|verify> <artifact-directory> [--verify]');
    }
    if (command === 'generate-and-verify' || verifyAfterGenerate) {
        await generateAndVerifyReleaseChecksums(artifactDirectory);
    } else if (command === 'generate') {
        await generateReleaseChecksums(artifactDirectory);
    } else {
        await verifyReleaseChecksums(artifactDirectory);
    }
}
