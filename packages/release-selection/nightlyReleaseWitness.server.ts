import { createHash } from 'node:crypto';
import { androidNightlyVersionCode, androidReleaseNames } from '@contracts/androidVersionCode.mjs';
import { DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL } from '@contracts/updateMirrorDefaults.mjs';
import * as v from 'valibot';

const MAX_METADATA_BYTES = 64 * 1_024;
const NIGHTLY_MIRROR_ROOT = new URL('../', DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL).href;
const NIGHTLY_OBJECT_ROOT = 'https://mss-backend.storage.yandexcloud.net/evb-viewer/nightly/';
// The protected release publishes this Store input to GitHub only. It is
// deliberately excluded by scripts/release/publish-release-mirror.mjs.
const GITHUB_ONLY_PRODUCER_ARCHIVE = 'release-shared-build.tar';
const CHECKSUM_ASSET = 'SHA256SUMS';
const pointerSchema = v.object({
    schemaVersion: v.literal(1),
    release: v.object({ tag: v.string() }),
    assets: v.pipe(
        v.array(
            v.object({
                name: v.pipe(v.string(), v.regex(/^[A-Za-z0-9][A-Za-z0-9._-]{0,254}$/u)),
                sha256: v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u)),
                size: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
            }),
        ),
        v.minLength(1),
        v.maxLength(100),
    ),
});

type TPointer = v.InferOutput<typeof pointerSchema>;
export interface INightlyReleaseWitness {
    tag: string;
    checksumUrl: string;
    assets: ReadonlyMap<string, TPointer['assets'][number]>;
}

async function fetchNightlyMetadata(url: string, deadlineMs: number) {
    const options = { cache: 'no-store', signal: AbortSignal.timeout(deadlineMs) } as const;
    const viaMirror = url.startsWith(NIGHTLY_MIRROR_ROOT);
    const response = await fetch(url, { ...options, redirect: viaMirror ? 'manual' : 'error' });
    if (!viaMirror || response.status !== 307) {
        return response;
    }

    // The public mirror signs one GET for this exact object. Keep both hops
    // within the same deadline and never follow a second redirect.
    await response.body?.cancel();
    const location = response.headers.get('location');
    const expected = NIGHTLY_OBJECT_ROOT + url.slice(NIGHTLY_MIRROR_ROOT.length);
    if (!location?.startsWith(expected + '?')) {
        throw new Error('Unexpected Nightly mirror destination');
    }
    return fetch(location, { ...options, redirect: 'error' });
}

async function readBoundedMetadata(response: Response): Promise<string> {
    const reader = response.body?.getReader();
    if (!reader) {
        throw new Error('Missing Nightly release metadata body');
    }
    const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
    let size = 0;
    let text = '';
    try {
        for (;;) {
            const chunk = await reader.read();
            if (chunk.done) {
                break;
            }
            size += chunk.value.length;
            if (size > MAX_METADATA_BYTES) {
                await reader.cancel();
                throw new Error('Oversize Nightly release metadata');
            }
            text += decoder.decode(chunk.value, { stream: true });
        }
        return text + decoder.decode();
    } finally {
        reader.releaseLock();
    }
}

/** The pointer is the activation boundary, not the GitHub prerelease flag. */
export async function readActiveNightlyWitness(
    mirrorBase: string,
    withdrawn: ReadonlySet<string>,
    deadlineMs: number,
): Promise<INightlyReleaseWitness | null> {
    try {
        const source = new URL(mirrorBase);
        if (
            source.protocol !== 'https:' ||
            source.username ||
            source.password ||
            source.search ||
            source.hash ||
            !source.pathname.endsWith('/nightly/releases')
        ) {
            return null;
        }
        const url = new URL('../channels/nightly.json', source.href + '/');
        const response = await fetchNightlyMetadata(url.href, deadlineMs);
        if (response.status !== 200) {
            return null;
        }
        const pointer = v.safeParse(pointerSchema, JSON.parse(await readBoundedMetadata(response)));
        if (!pointer.success) {
            return null;
        }
        const tag = pointer.output.release.tag;
        // The shared desktop grammar accepts up to 99. The installer track
        // must be readable by Android's shared identity, with slots 1–9 only.
        androidNightlyVersionCode(tag);
        if (!tag.startsWith('v') || withdrawn.has(tag)) {
            return null;
        }
        const assets = new Map(pointer.output.assets.map((asset) => [asset.name, asset]));
        const required = [CHECKSUM_ASSET, ...Object.values(androidReleaseNames(tag))];
        if (
            assets.size !== pointer.output.assets.length ||
            assets.has(GITHUB_ONLY_PRODUCER_ARCHIVE) ||
            !required.every((name) => assets.has(name))
        ) {
            return null;
        }
        return { tag, assets, checksumUrl: source.href + '/' + encodeURIComponent(tag) + '/' + CHECKSUM_ASSET };
    } catch {
        return null;
    }
}

export async function githubAssetsMatchNightlyWitness(
    assets: readonly unknown[],
    witness: INightlyReleaseWitness,
    deadlineMs: number,
): Promise<boolean> {
    if (assets.length !== witness.assets.size + 1 || witness.assets.has(GITHUB_ONLY_PRODUCER_ARCHIVE)) {
        return false;
    }
    const schema = v.object({
        name: v.string(),
        size: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
        digest: v.pipe(v.string(), v.regex(/^sha256:[a-f0-9]{64}$/u)),
    });
    const names = new Set<string>();
    let archiveSha = '';
    for (const asset of assets) {
        const parsed = v.safeParse(schema, asset);
        if (!parsed.success || names.has(parsed.output.name)) {
            return false;
        }
        const { name, size, digest } = parsed.output;
        names.add(name);
        if (name === GITHUB_ONLY_PRODUCER_ARCHIVE) {
            archiveSha = digest.slice('sha256:'.length);
            continue;
        }
        const activated = witness.assets.get(name);
        if (!activated || size !== activated.size || digest !== 'sha256:' + activated.sha256) {
            return false;
        }
    }
    const checksum = witness.assets.get(CHECKSUM_ASSET);
    if (!archiveSha || !checksum || checksum.size > MAX_METADATA_BYTES) {
        return false;
    }
    // Bind the GitHub-only archive to the same immutable checksum bytes
    // witnessed by both providers. A syntactically valid unrelated hash is
    // not a release receipt. Do not fetch the large producer archive itself.
    try {
        const response = await fetchNightlyMetadata(witness.checksumUrl, deadlineMs);
        if (response.status !== 200) {
            return false;
        }
        const manifest = await readBoundedMetadata(response);
        if (Buffer.byteLength(manifest) !== checksum.size || createHash('sha256').update(manifest).digest('hex') !== checksum.sha256) {
            return false;
        }
        const expected = new Set(
            [...witness.assets.values()].filter(({ name }) => name !== CHECKSUM_ASSET).map(({ name, sha256 }) => sha256 + '  ' + name),
        );
        expected.add(archiveSha + '  ' + GITHUB_ONLY_PRODUCER_ARCHIVE);
        return (
            manifest.endsWith('\n') &&
            manifest
                .slice(0, -1)
                .split('\n')
                .every((line) => expected.delete(line)) &&
            expected.size === 0
        );
    } catch {
        return false;
    }
}
