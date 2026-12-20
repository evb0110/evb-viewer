import * as v from 'valibot';
import { compareSemverTags, parseNightlyTag } from '@contracts/releaseChannels.mjs';
import { isIsoTimestamp } from '@contracts/timestamps';
import type { IReleaseSummary, TReleaseArch, TReleasePlatform } from '@releaseSelection';

// EVB Viewer Next is a separate product with its own `next-v<V>` prereleases,
// V = MAJOR.MINOR.PATCH-nightly.YYYYMMDD.N. Its assets never mix with Electron's.
export const NEXT_RELEASE_TAG_PREFIX = 'next-v';
export const NEXT_ASSET_NAME_PREFIX = 'EVB-Viewer-Next-';

export type TNextAssetKind = 'installer' | 'updater';

interface INextAssetSpec {
    readonly file: string;
    readonly versioned: boolean;
    readonly kind: TNextAssetKind;
    readonly platform: TReleasePlatform;
    readonly arch: TReleaseArch;
    readonly extension: string;
}

/** The nine assets that make a Next prerelease complete, in display order. */
export const NEXT_ASSET_SPECS = [
    { file: '-arm64.dmg', versioned: true, kind: 'installer', platform: 'macos', arch: 'arm64', extension: 'dmg' },
    { file: '-x64-setup.exe', versioned: true, kind: 'installer', platform: 'windows', arch: 'x64', extension: 'exe' },
    { file: '-arm64-setup.exe', versioned: true, kind: 'installer', platform: 'windows', arch: 'arm64', extension: 'exe' },
    { file: '-amd64.deb', versioned: true, kind: 'installer', platform: 'linux', arch: 'x64', extension: 'deb' },
    { file: '-arm64.deb', versioned: true, kind: 'installer', platform: 'linux', arch: 'arm64', extension: 'deb' },
    { file: '-arm64.zip', versioned: true, kind: 'updater', platform: 'macos', arch: 'arm64', extension: 'zip' },
    { file: 'next-mac.yml', versioned: false, kind: 'updater', platform: 'macos', arch: 'arm64', extension: 'yml' },
    { file: 'next-win-x64.yml', versioned: false, kind: 'updater', platform: 'windows', arch: 'x64', extension: 'yml' },
    { file: 'next-win-arm64.yml', versioned: false, kind: 'updater', platform: 'windows', arch: 'arm64', extension: 'yml' },
] as const satisfies readonly INextAssetSpec[];

export interface INextReleaseAsset {
    name: string;
    size: number;
    browser_download_url: string;
    kind: TNextAssetKind;
    platform: TReleasePlatform;
    arch: TReleaseArch;
    extension: string;
}

export interface INextReleaseResponse {
    release: IReleaseSummary;
    assets: INextReleaseAsset[];
}

const githubAssetSchema = v.object({
    name: v.string(),
    size: v.pipe(v.number(), v.integer(), v.minValue(0)),
    browser_download_url: v.string(),
    // GitHub lists an asset whose upload is still running as `open`.
    state: v.optional(v.string()),
});

const githubReleaseSchema = v.object({
    tag_name: v.string(),
    name: v.nullish(v.string()),
    draft: v.boolean(),
    prerelease: v.boolean(),
    published_at: v.nullable(v.string()),
    html_url: v.string(),
    assets: v.array(githubAssetSchema),
});

type TGithubRelease = v.InferOutput<typeof githubReleaseSchema>;

/** Returns V for a `next-v<V>` tag, or null for every other tag (Electron's included). */
export function parseNextReleaseVersion(tag: string): string | null {
    if (!tag.startsWith(NEXT_RELEASE_TAG_PREFIX)) {
        return null;
    }
    const electronShapedTag = tag.slice('next-'.length);
    return parseNightlyTag(electronShapedTag) ? electronShapedTag.slice(1) : null;
}

export function isNextReleaseAssetName(assetName: string) {
    return assetName.startsWith(NEXT_ASSET_NAME_PREFIX) || NEXT_ASSET_SPECS.some((spec) => !spec.versioned && spec.file === assetName);
}

function parseHttpsUrl(value: string): string | null {
    try {
        return new URL(value).protocol === 'https:' ? value : null;
    } catch {
        return null;
    }
}

function toCompleteNextRelease(release: TGithubRelease, withdrawnTags: ReadonlySet<string>): INextReleaseResponse | null {
    const version = parseNextReleaseVersion(release.tag_name);
    const htmlUrl = parseHttpsUrl(release.html_url);
    if (
        !version ||
        release.draft ||
        !release.prerelease ||
        withdrawnTags.has(release.tag_name) ||
        !htmlUrl ||
        !isIsoTimestamp(release.published_at)
    ) {
        return null;
    }
    const byName = new Map(release.assets.map((asset) => [asset.name, asset]));
    const assets: INextReleaseAsset[] = [];
    for (const spec of NEXT_ASSET_SPECS) {
        const name = spec.versioned ? `${NEXT_ASSET_NAME_PREFIX}${version}${spec.file}` : spec.file;
        const asset = byName.get(name);
        if (!asset || asset.size === 0 || (asset.state ?? 'uploaded') !== 'uploaded' || !parseHttpsUrl(asset.browser_download_url)) {
            return null;
        }
        assets.push({
            name,
            size: asset.size,
            browser_download_url: asset.browser_download_url,
            kind: spec.kind,
            platform: spec.platform,
            arch: spec.arch,
            extension: spec.extension,
        });
    }
    return {
        release: {
            tag: release.tag_name,
            name: release.name || release.tag_name,
            publishedAt: release.published_at,
            htmlUrl,
        },
        assets,
    };
}

/** Selects the newest complete, public, non-withdrawn Next prerelease from a GitHub release list. */
export function selectNextRelease(catalog: readonly unknown[], withdrawnTags: ReadonlySet<string>): INextReleaseResponse | null {
    const complete = catalog.flatMap((entry) => {
        const parsed = v.safeParse(githubReleaseSchema, entry);
        const release = parsed.success ? toCompleteNextRelease(parsed.output, withdrawnTags) : null;
        return release ? [release] : [];
    });
    complete.sort((left, right) => compareSemverTags(right.release.tag.slice('next-'.length), left.release.tag.slice('next-'.length)));
    return complete[0] ?? null;
}
