import { createHash } from 'node:crypto';
import { readdir, readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL } from '../../packages/contracts/updateMirrorDefaults.mjs';
import { readDesktopFeed, shippedUpdaterLimits } from './desktopReleaseFiles.mjs';
import { MIRROR_EXCLUDED_ASSETS } from './publish-release-mirror.mjs';
import { isReleaseTagForChannel } from './releaseTag.mjs';

// Reads a Stable release over the addresses that installed apps compiled in,
// and downloads what they would install. Runs without a package install.
//
//   before: from the mirror, while the GitHub release is still a draft
//   after:  from GitHub, and what the website offers

const SOURCES = {
    github: 'https://github.com/evb0110/evb-viewer/releases/download',
    mirror: DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL,
    website: 'https://evb-viewer.com/api/releases/latest',
};
const ATTEMPTS = 4;
/** Electron 0.1.637 refuses a longer answer (`fetchLatestReleaseMetadataVersion.ts`); 0.2.0 reads up to 64 KiB. */
const WEBSITE_ANSWER_LIMIT = Math.min(16 * 1024, shippedUpdaterLimits.landingBytes);
// 404 too: GitHub needs a moment before it serves the files of a new release.
const TRANSIENT = new Set([404, 429, 500, 502, 503, 504]);

class WrongAnswer extends Error {}

/**
 * @template T
 * @param {string} url @param {RequestInit} init @param {number} retryDelayMs
 * @param {(response: Response) => Promise<T>} read @returns {Promise<T>}
 */
async function get(url, init, retryDelayMs, read) {
    for (let attempt = 1; ; attempt += 1) {
        try {
            const response = await fetch(url, { ...init, signal: AbortSignal.timeout(10 * 60_000) });
            if (!response.ok) {
                await response.body?.cancel();
                const message = `${url} answered HTTP ${response.status}`;
                throw TRANSIENT.has(response.status) ? new Error(message) : new WrongAnswer(message);
            }
            return await read(response);
        } catch (error) {
            if (error instanceof WrongAnswer || attempt === ATTEMPTS) {
                throw new Error(error instanceof WrongAnswer ? error.message : `${url}: ${getCliErrorMessage(error)}`, { cause: error });
            }
            console.log(`${url}: ${getCliErrorMessage(error)}; trying again (${attempt + 1}/${ATTEMPTS})`);
            await delay(retryDelayMs * attempt);
        }
    }
}

/** @param {string} base @param {string} directory @param {string[]} names @param {string} version @param {number} retryDelayMs */
async function checkFiles(base, directory, names, version, retryDelayMs) {
    // The mirror gateway answers HEAD itself, without a length, so one byte is
    // read from the storage behind it.
    for (const name of names) {
        const { size } = await stat(path.join(directory, name));
        await get(`${base}/${name}`, { headers: { Range: 'bytes=0-0' } }, retryDelayMs, async (response) => {
            await response.body?.cancel();
            const served = Number(response.headers.get('content-range')?.split('/')[1]);
            if (response.status !== 206 || served !== size) {
                throw new WrongAnswer(`${base}/${name} has another size: ${served || 'unknown'}, expected ${size}`);
            }
        });
    }
    for (const feed of names.filter((name) => name.endsWith('.yml'))) {
        // Installed Electron versions choose the source with a HEAD request for this file.
        await get(`${base}/${feed}`, { method: 'HEAD' }, retryDelayMs, async () => {});
        const text = await get(`${base}/${feed}`, {}, retryDelayMs, (response) => response.text());
        if (text !== (await readFile(path.join(directory, feed), 'utf8'))) {
            throw new Error(`${base}/${feed} differs from the file of this release`);
        }
        const update = readDesktopFeed(feed, text, version);
        await get(`${base}/${update.url}`, {}, retryDelayMs, async (response) => {
            const hash = createHash('sha512');
            let size = 0;
            for await (const chunk of response.body ?? []) {
                hash.update(chunk);
                size += chunk.byteLength;
            }
            if (size !== update.size || hash.digest('base64') !== update.sha512) {
                throw new Error(`it does not have the size and sha512 that ${feed} promises`);
            }
        });
        console.log(`${base}/${update.url} is what ${feed} promises (${update.size} bytes).`);
    }
}

/** @param {string} url @param {number} retryDelayMs */
async function readWebsiteTag(url, retryDelayMs) {
    const text = await get(url, { headers: { accept: 'application/json' } }, retryDelayMs, (response) => response.text());
    if (Buffer.byteLength(text) > WEBSITE_ANSWER_LIMIT) {
        throw new Error(`${url} answers with more than the ${WEBSITE_ANSWER_LIMIT} bytes that installed apps read`);
    }
    const offered = JSON.parse(text)?.release?.tag;
    if (!isReleaseTagForChannel(offered, 'stable')) {
        throw new Error(`${url} offers no Stable release`);
    }
    return offered;
}

/** @param {string} base @param {string} os @param {string} arch */
function websiteFor(base, os, arch) {
    const target = new URL(base);
    target.searchParams.set('os', os);
    target.searchParams.set('arch', arch);
    return target.toString();
}

/** @param {string} url @param {string} tag @param {number} retryDelayMs @param {string} [common] */
async function checkWebsite(url, tag, retryDelayMs, common) {
    if (!common) {
        const offered = await readWebsiteTag(url, retryDelayMs);
        console.log(
            offered === tag
                ? `The website offers ${tag}.`
                : `::notice::The website offers ${offered}, not ${tag}. That is right only if it is pinned or the share of users is limited; otherwise look again in five minutes.`,
        );
        return;
    }
    for (const target of [url, websiteFor(url, 'windows', 'x64'), websiteFor(url, 'linux', 'x64')]) {
        const offered = await readWebsiteTag(target, retryDelayMs);
        if (offered !== common) {
            throw new Error(`${target} offers ${offered}, expected common fallback ${common}`);
        }
    }
    const macUrl = websiteFor(url, 'macos', 'arm64');
    const macOffered = await readWebsiteTag(macUrl, retryDelayMs);
    console.log(
        macOffered === tag
            ? `The website offers ${tag} on macOS and keeps ${common} for other systems.`
            : `::notice::The website keeps ${common} for all other systems and offers ${macOffered} on macOS (not ${tag} yet). That is right before the Mac pin is deployed or while the rollout share is limited.`,
    );
}

/**
 * @param {{stage: 'before' | 'after', tag: string, directory: string, common?: string, sources?: typeof SOURCES, retryDelayMs?: number}} options
 */
export async function verifyUpdateDelivery({ stage, tag, directory, common, sources = SOURCES, retryDelayMs = 5_000 }) {
    if (common !== undefined && !isReleaseTagForChannel(common, 'stable')) {
        throw new Error(`Expected a canonical stable common fallback tag, received ${common}`);
    }
    const version = tag.slice(1);
    const names = (await readdir(directory)).sort();
    try {
        if (stage === 'before') {
            const mirrored = names.filter((name) => !MIRROR_EXCLUDED_ASSETS.has(name));
            await checkFiles(`${sources.mirror}/${tag}`, directory, mirrored, version, retryDelayMs);
        } else {
            await checkFiles(`${sources.github}/${tag}`, directory, names, version, retryDelayMs);
            await checkWebsite(sources.website, tag, retryDelayMs, common);
        }
    } catch (error) {
        const next =
            stage === 'before'
                ? `${tag} is still a draft, so no user has it. Run the failed job again; if it fails the same way, fix the cause and release a higher version.`
                : `${tag} is already public. If the files are right and only a source did not answer, dispatch release.yml with tag=${tag}, which repeats ` +
                  'the mirror and this check. If a file is wrong, withdraw it now: docs/release-channels.md, "Withdraw a release".';
        throw new Error(`${getCliErrorMessage(error)}\n${next}`, { cause: error });
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const [stage, tag, directory, commonFlag, commonTag, ...extra] = process.argv.slice(2);
    const common = commonFlag === undefined ? undefined : commonFlag === '--common' ? commonTag : '';
    try {
        if (
            (stage !== 'before' && stage !== 'after') ||
            !isReleaseTagForChannel(tag, 'stable') ||
            !tag ||
            !directory ||
            extra.length > 0 ||
            (commonFlag !== undefined && !isReleaseTagForChannel(common ?? '', 'stable'))
        ) {
            throw new Error('Usage: verify-update-delivery.mjs <before|after> <stable tag> <release files> [--common <stable tag>]');
        }
        await verifyUpdateDelivery({ stage, tag, directory, ...(common ? { common } : {}) });
    } catch (error) {
        console.error(`::error::${getCliErrorMessage(error).replaceAll('\n', '%0A')}`);
        process.exitCode = 1;
    }
}
