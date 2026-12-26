#!/usr/bin/env node

import { execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { mkdir, open, readFile, rename, rm, stat } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const repositoryRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const MAX_RUNTIME_BINARY_ARCHIVE_BYTES = 512 * 1024 * 1024;
const MAX_DOWNLOAD_REDIRECTS = 3;
const DOWNLOAD_TIMEOUT_MS = 5 * 60_000;
const GITHUB_RELEASE_ORIGIN = 'https://github.com';
const GITHUB_RELEASE_ASSET_ORIGIN = 'https://release-assets.githubusercontent.com';
const SHA256_PATTERN = /^[0-9a-f]{64}$/u;
const WINDOWS_MEMBER_PATH = /^[a-z]:/iu;

/**
 * @typedef {{
 *   archiveKind: string,
 *   archiveBytes: number,
 *   archiveSha256: string,
 *   archiveUrl: string,
 *   resourceRoot: string,
 * }} ITessdataEntry
 */

/**
 * @typedef {{
 *   entries: readonly unknown[],
 *   dataEntries?: readonly ITessdataEntry[],
 *   manifestSha256: string,
 * }} IRuntimeBinaryManifest
 */

/** @param {string} left @param {string} right */
function compareCodeUnits(left, right) {
    return left < right ? -1 : left > right ? 1 : 0;
}

/** @param {readonly ITessdataEntry[]} dataEntries */
function computeDataOnlyManifestSha256(dataEntries) {
    const canonical = JSON.stringify({
        dataEntries: [...dataEntries].sort((left, right) => compareCodeUnits(left.resourceRoot, right.resourceRoot)),
        entries: [],
    });
    return createHash('sha256').update(canonical, 'utf8').digest('hex');
}

/**
 * Fallback parser for Node runtimes without native TypeScript stripping
 * (for example older Ubuntu arm64 runner images). Validates the reconstructed
 * data entry against the manifest's own `manifestSha256`.
 * @param {string} source
 * @returns {IRuntimeBinaryManifest}
 */
export function parseTessdataManifestSource(source) {
    const baseUrlMatch = /const\s+RUNTIME_ASSET_BASE_URL\s*=\s*'([^']+)'/u.exec(source);
    const releaseNameMatch = /function\s+archiveUrl\([^)]*=\s*'([^']+)'\s*\)/u.exec(source);
    const assetNameMatch = /assetName:\s*'([^']+)'/u.exec(source);
    const archiveBytesMatch = /archiveBytes:\s*(\d+)/u.exec(source);
    const archiveSha256Match = /archiveSha256:\s*'([0-9a-f]{64})'/u.exec(source);
    const resourceRootMatch = /resourceRoot:\s*'([^']+)'/u.exec(source);
    const manifestSha256Match = /manifestSha256:\s*'([0-9a-f]{64})'/u.exec(source);

    if (
        !baseUrlMatch?.[1] ||
        !releaseNameMatch?.[1] ||
        !assetNameMatch?.[1] ||
        !archiveBytesMatch?.[1] ||
        !archiveSha256Match?.[1] ||
        !resourceRootMatch?.[1] ||
        !manifestSha256Match?.[1]
    ) {
        throw new Error('Could not parse tesseract-tessdata entry from scripts/runtimeBinaryManifest.ts.');
    }

    /** @type {ITessdataEntry} */
    const dataEntry = {
        archiveKind: 'tar.gz',
        archiveBytes: Number(archiveBytesMatch[1]),
        archiveSha256: archiveSha256Match[1],
        archiveUrl: `${baseUrlMatch[1]}/${releaseNameMatch[1]}/${assetNameMatch[1]}.tar.gz`,
        resourceRoot: resourceRootMatch[1],
    };

    const computedSha256 = computeDataOnlyManifestSha256([dataEntry]);
    if (computedSha256 !== manifestSha256Match[1]) {
        throw new Error(`Parsed runtime manifest SHA-256 ${computedSha256} does not match ${manifestSha256Match[1]}.`);
    }

    return {
        entries: [],
        dataEntries: [dataEntry],
        manifestSha256: manifestSha256Match[1],
    };
}

/** @param {string} [projectRoot] @returns {Promise<IRuntimeBinaryManifest>} */
export async function loadTessdataManifest(projectRoot = repositoryRoot) {
    const manifestPath = path.join(projectRoot, 'scripts', 'runtimeBinaryManifest.ts');
    if (process.features?.typescript && path.resolve(projectRoot) === path.resolve(repositoryRoot)) {
        const mod = await import('../runtimeBinaryManifest.ts');
        return mod.RUNTIME_BINARY_MANIFEST;
    }
    const source = await readFile(manifestPath, 'utf8');
    return parseTessdataManifestSource(source);
}

/** @param {string} value @param {string} label */
function assertSha256(value, label) {
    if (!SHA256_PATTERN.test(value)) {
        throw new Error(`${label} must be a lowercase SHA-256 digest.`);
    }
}

/** @param {string} resourceRoot */
function assertSafeResourceRoot(resourceRoot) {
    const normalized = resourceRoot.replaceAll('\\', '/');
    if (
        normalized.length === 0 ||
        normalized.startsWith('/') ||
        normalized.includes('\0') ||
        WINDOWS_MEMBER_PATH.test(normalized) ||
        normalized.split('/').some((segment) => segment === '..' || segment.length === 0)
    ) {
        throw new Error(`Runtime resource root is not a safe relative path: ${resourceRoot}`);
    }
}

/** @param {ITessdataEntry} entry */
function validateDataEntry(entry) {
    if (entry.archiveKind !== 'tar.gz') {
        throw new Error(`Unsupported tessdata archive kind: ${entry.archiveKind}`);
    }
    if (!Number.isSafeInteger(entry.archiveBytes) || entry.archiveBytes <= 0 || entry.archiveBytes > MAX_RUNTIME_BINARY_ARCHIVE_BYTES) {
        throw new Error(`Runtime archive ${entry.resourceRoot} has an invalid byte length.`);
    }
    assertSha256(entry.archiveSha256, `Runtime archive ${entry.resourceRoot}`);
    assertSafeResourceRoot(entry.resourceRoot);
    const parsedUrl = new URL(entry.archiveUrl);
    if (parsedUrl.protocol !== 'https:' || parsedUrl.username !== '' || parsedUrl.password !== '') {
        throw new Error(`Runtime archive URL is not a credential-free HTTPS URL: ${entry.archiveUrl}`);
    }
}

/**
 * Matches scripts/runtimeBinaryArchive.ts so caches are shared between JS and
 * pure-Rust CI jobs.
 * @param {string} cacheDirectory
 * @param {string} manifestSha256
 * @param {ITessdataEntry} entry
 */
export function resolveTessdataArchiveCachePath(cacheDirectory, manifestSha256, entry) {
    const cacheKey = `data-${entry.resourceRoot.replaceAll('/', '-')}`;
    return path.join(cacheDirectory, `${cacheKey}-${manifestSha256}-${entry.archiveSha256}.${entry.archiveKind.replace('.', '-')}`);
}

/** @param {string} filePath */
async function sha256File(filePath) {
    const digest = createHash('sha256');
    for await (const chunk of createReadStream(filePath)) {
        digest.update(chunk);
    }
    return digest.digest('hex');
}

/** @param {string} fromUrl @param {string} toUrl */
function assertAllowedRedirect(fromUrl, toUrl) {
    const from = new URL(fromUrl);
    const to = new URL(toUrl, from);
    const allowed =
        to.protocol === 'https:' &&
        to.username === '' &&
        to.password === '' &&
        ((from.origin === GITHUB_RELEASE_ORIGIN && to.origin === GITHUB_RELEASE_ASSET_ORIGIN) ||
            (from.origin === GITHUB_RELEASE_ASSET_ORIGIN && to.origin === GITHUB_RELEASE_ASSET_ORIGIN));
    if (!allowed) {
        throw new Error(`Runtime archive redirect to untrusted origin ${to.origin} was rejected.`);
    }
    return to.href;
}

/** @param {Response | null} response */
async function cancelResponseBody(response) {
    if (response?.body === null || response?.body === undefined) {
        return;
    }
    await response.body.cancel().catch(() => undefined);
}

/** @param {string} url @param {NodeJS.ProcessEnv} env */
function resolveTransportUrl(url, env) {
    const baseUrl = env.EVB_RUNTIME_BINARY_ARCHIVE_BASE_URL;
    if (!baseUrl) {
        return url;
    }
    const base = new URL(baseUrl);
    if (base.protocol !== 'file:' && base.protocol !== 'http:' && base.protocol !== 'https:') {
        throw new Error('EVB_RUNTIME_BINARY_ARCHIVE_BASE_URL must use file, HTTP, or HTTPS.');
    }
    const fileName = new URL(url).pathname.split('/').at(-1);
    if (!fileName) {
        throw new Error(`Runtime archive URL has no file name: ${url}`);
    }
    return new URL(fileName, base.href.endsWith('/') ? base.href : `${base.href}/`).href;
}

/** @param {string} url @returns {AsyncGenerator<Uint8Array>} */
async function* downloadArchiveChunks(url) {
    const abortController = new AbortController();
    const timeout = setTimeout(() => abortController.abort(), DOWNLOAD_TIMEOUT_MS);
    /** @type {ReadableStreamDefaultReader<Uint8Array> | undefined} */
    let reader;
    let readerCompleted = false;
    try {
        let currentUrl = url;
        /** @type {Response | null} */
        let response = null;
        for (let redirectCount = 0; redirectCount <= MAX_DOWNLOAD_REDIRECTS; redirectCount += 1) {
            response = await fetch(currentUrl, {
                redirect: 'manual',
                signal: abortController.signal,
            });
            if (response.status < 300 || response.status >= 400) {
                break;
            }
            const location = response.headers.get('location');
            if (!location || redirectCount === MAX_DOWNLOAD_REDIRECTS) {
                await cancelResponseBody(response);
                throw new Error('Runtime archive download exceeded the trusted redirect limit.');
            }
            await cancelResponseBody(response);
            currentUrl = assertAllowedRedirect(currentUrl, location);
        }

        if (!response?.ok || response.body === null) {
            await cancelResponseBody(response);
            throw new Error(`Runtime archive download failed with HTTP status ${response?.status ?? 'unknown'}.`);
        }
        reader = response.body.getReader();
        for (;;) {
            const { done, value } = await reader.read();
            if (done) {
                readerCompleted = true;
                return;
            }
            yield value;
        }
    } finally {
        if (reader && !readerCompleted) {
            await reader.cancel().catch(() => undefined);
        }
        reader?.releaseLock();
        clearTimeout(timeout);
    }
}

/** @param {string} url @param {NodeJS.ProcessEnv} env */
async function openArchiveStream(url, env) {
    const mappedUrl = resolveTransportUrl(url, env);
    if (mappedUrl.startsWith('file:')) {
        const handle = await open(fileURLToPath(mappedUrl));
        return handle.createReadStream();
    }
    return downloadArchiveChunks(mappedUrl);
}

/**
 * Ensures the verified archive is present in `cacheDirectory`, reusing an
 * existing cache entry without downloading when its size and SHA-256 match.
 * @param {{ cacheDirectory: string, manifestSha256: string, entry: ITessdataEntry, env: NodeJS.ProcessEnv }} options
 */
async function ensureVerifiedArchive({ cacheDirectory, manifestSha256, entry, env }) {
    await mkdir(cacheDirectory, { recursive: true });
    const archivePath = resolveTessdataArchiveCachePath(cacheDirectory, manifestSha256, entry);
    try {
        const existing = await stat(archivePath);
        if (existing.size === entry.archiveBytes && (await sha256File(archivePath)) === entry.archiveSha256) {
            return { archivePath, downloaded: false };
        }
        await rm(archivePath, { force: true });
    } catch {
        await rm(archivePath, { force: true }).catch(() => undefined);
    }

    const partialPath = `${archivePath}.part-${randomUUID()}`;
    const digest = createHash('sha256');
    let receivedBytes = 0;
    /** @type {Awaited<ReturnType<typeof open>> | null} */
    let handle = null;
    try {
        const chunks = await openArchiveStream(entry.archiveUrl, env);
        handle = await open(partialPath, 'wx', 0o600);
        for await (const chunk of chunks) {
            receivedBytes += chunk.byteLength;
            if (receivedBytes > MAX_RUNTIME_BINARY_ARCHIVE_BYTES) {
                throw new Error('Runtime archive exceeded the maximum allowed size.');
            }
            if (receivedBytes > entry.archiveBytes) {
                throw new Error(`Runtime archive ${entry.resourceRoot} exceeded its expected ${entry.archiveBytes}-byte length.`);
            }
            digest.update(chunk);
            const writeResult = await handle.write(chunk);
            if (writeResult.bytesWritten !== chunk.byteLength) {
                throw new Error('Runtime archive partial write was detected before verification.');
            }
        }
        await handle.sync();
        if (receivedBytes !== entry.archiveBytes) {
            throw new Error(`Runtime archive ${entry.resourceRoot} has ${receivedBytes} bytes, expected ${entry.archiveBytes}.`);
        }
        const actualSha256 = digest.digest('hex');
        if (actualSha256 !== entry.archiveSha256) {
            throw new Error(`Runtime archive ${entry.resourceRoot} SHA-256 ${actualSha256} does not match ${entry.archiveSha256}.`);
        }
        await handle.close();
        handle = null;
        await rename(partialPath, archivePath);
        return { archivePath, downloaded: true };
    } catch (error) {
        await handle?.close().catch(() => undefined);
        await rm(partialPath, { force: true }).catch(() => undefined);
        throw error;
    }
}

/** @param {readonly string[]} members */
function validateArchiveMemberPaths(members) {
    const normalizedMembers = members.map((member) => {
        const normalized = member.replaceAll('\\', '/');
        const segments = normalized.split('/');
        const pathSegments = segments.at(-1) === '' ? segments.slice(0, -1) : segments;
        if (
            normalized.length === 0 ||
            normalized.startsWith('/') ||
            normalized.includes('\0') ||
            WINDOWS_MEMBER_PATH.test(normalized) ||
            pathSegments.some((segment) => segment.length === 0 || segment === '..')
        ) {
            throw new Error(`Runtime archive member is not a safe relative path: ${member}`);
        }
        return normalized;
    });
    if (new Set(normalizedMembers).size !== normalizedMembers.length) {
        throw new Error('Runtime archive contains duplicate members.');
    }
    return normalizedMembers;
}

/** @param {string} projectRoot @param {string} archivePath @param {string} resourceRoot */
async function extractVerifiedArchive(projectRoot, archivePath, resourceRoot) {
    const output = execFileSync('tar', ['-tzf', path.basename(archivePath)], {
        cwd: path.dirname(archivePath),
        encoding: 'utf8',
    });
    const members = validateArchiveMemberPaths(output.split(/\r?\n/u).filter(Boolean));
    const expectedPrefix = `${resourceRoot}/`;
    if (!members.some((member) => member === resourceRoot || member.startsWith(expectedPrefix))) {
        throw new Error(`Runtime archive does not contain its expected resource root ${resourceRoot}.`);
    }

    const extractionRoot = path.join(projectRoot, '.devkit', `runtime-extract-${randomUUID()}`);
    const destination = path.join(projectRoot, 'resources', resourceRoot);
    await mkdir(extractionRoot, { recursive: true });
    try {
        execFileSync('tar', ['-xzf', path.relative(extractionRoot, archivePath), '--no-same-owner', '--no-same-permissions'], {
            cwd: extractionRoot,
            stdio: 'inherit',
        });
        await mkdir(path.dirname(destination), { recursive: true });
        await rm(destination, { force: true, recursive: true });
        await rename(path.join(extractionRoot, resourceRoot), destination);
    } finally {
        await rm(extractionRoot, { force: true, recursive: true });
    }
}

/**
 * Stages OCR tessdata archives declared in `scripts/runtimeBinaryManifest.ts`
 * without requiring pnpm or node_modules.
 * @param {{ projectRoot?: string, cacheDirectory?: string, env?: NodeJS.ProcessEnv, skipUnpublished?: boolean }} [options]
 */
export async function stageTessdata({
    projectRoot = repositoryRoot,
    cacheDirectory = path.join(projectRoot, '.cache', 'runtime-binaries'),
    env = process.env,
    skipUnpublished = false,
} = {}) {
    const manifest = await loadTessdataManifest(projectRoot);
    assertSha256(manifest.manifestSha256, 'Runtime manifest');
    const dataEntries = manifest.dataEntries ?? [];
    if (dataEntries.length === 0) {
        throw new Error('Runtime manifest has no data entries to stage.');
    }

    /** @type {Array<{ resourceRoot: string, downloaded: boolean, archiveSha256: string }>} */
    const results = [];
    for (const entry of dataEntries) {
        validateDataEntry(entry);
        try {
            const { archivePath, downloaded } = await ensureVerifiedArchive({
                cacheDirectory,
                manifestSha256: manifest.manifestSha256,
                entry,
                env,
            });
            await extractVerifiedArchive(projectRoot, archivePath, entry.resourceRoot);
            console.log(`  ${entry.resourceRoot}: verified ${entry.archiveSha256} (${downloaded ? 'downloaded' : 'cached'})`);
            results.push({ resourceRoot: entry.resourceRoot, downloaded, archiveSha256: entry.archiveSha256 });
        } catch (error) {
            if (skipUnpublished && error instanceof Error && error.message.includes('HTTP status 404')) {
                console.log(`No published runtime data archive for ${entry.resourceRoot}.`);
                return null;
            }
            throw error;
        }
    }
    return results;
}

/** @param {readonly string[]} argv */
function parseArguments(argv) {
    /** @type {string | undefined} */
    let cacheDirectory;
    /** @type {string | undefined} */
    let projectRoot;
    let skipUnpublished = false;
    for (let index = 0; index < argv.length; index += 1) {
        const arg = argv[index];
        if (arg === '--cache' || arg === '--project-root') {
            const value = argv[index + 1];
            if (!value) {
                throw new Error(`Missing value for ${arg}.`);
            }
            if (arg === '--cache') {
                cacheDirectory = value;
            } else {
                projectRoot = value;
            }
            index += 1;
        } else if (arg === '--if-published') {
            skipUnpublished = true;
        } else {
            throw new Error(`Unknown argument: ${arg}`);
        }
    }
    return { cacheDirectory, projectRoot, skipUnpublished };
}

const isDirectCliRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectCliRun) {
    try {
        const options = parseArguments(process.argv.slice(2));
        await stageTessdata({
            ...(options.projectRoot === undefined ? {} : { projectRoot: options.projectRoot }),
            ...(options.cacheDirectory === undefined ? {} : { cacheDirectory: options.cacheDirectory }),
            skipUnpublished: options.skipUnpublished,
        });
    } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        console.error(`Tessdata staging failed: ${message}`);
        process.exitCode = 1;
    }
}
