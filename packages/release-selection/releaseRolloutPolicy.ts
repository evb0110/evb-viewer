import { compareSemverTags, isReleaseTagForChannel, type TReleaseChannel } from '@contracts/releaseChannels.mjs';

export interface IRolloutRelease {
    draft?: boolean;
    prerelease?: boolean;
    tag_name: string;
}

export interface IReleaseRolloutPolicy {
    canaryPercent: number;
    canaryTag: string | null;
    stableTags: readonly string[];
    withdrawnTags: ReadonlySet<string>;
}

function stableHash(value: string): number {
    let hash = 2_166_136_261;
    for (const character of value) {
        hash ^= character.codePointAt(0) ?? 0;
        hash = Math.imul(hash, 16_777_619);
    }
    return hash >>> 0;
}

export function parseReleaseTagList(value: string): string[] {
    return Array.from(
        new Set(
            value
                .split(',')
                .map((tag) => tag.trim())
                .filter(Boolean),
        ),
    );
}

export function normalizeCanaryPercent(value: string | number): number {
    const parsed = typeof value === 'number' ? value : Number(value);
    return Number.isFinite(parsed) ? Math.min(100, Math.max(0, parsed)) : 0;
}

/** The catalog page probe, explicit pins and automatic choices must agree. */
export function isEligibleChannelRelease(release: IRolloutRelease, channel: TReleaseChannel, withdrawnTags: ReadonlySet<string>) {
    return (
        !release.draft &&
        (channel === 'nightly' ? release.prerelease === true : !release.prerelease) &&
        isReleaseTagForChannel(release.tag_name, channel) &&
        !withdrawnTags.has(release.tag_name)
    );
}

/** Selects public releases independently of GitHub's mutable `latest` flag. */
export function selectReleaseForRollout<TRelease extends IRolloutRelease>(
    releases: readonly TRelease[],
    policy: IReleaseRolloutPolicy,
    cohortKey: string,
): TRelease | null {
    // Pins and canaries can steer the stable channel, never opt a cohort into
    // prereleases. GitHub's mutable flags alone are not a channel boundary.
    const eligible = releases.filter((release) => isEligibleChannelRelease(release, 'stable', policy.withdrawnTags));
    const byTag = new Map(eligible.map((release) => [release.tag_name, release]));
    const canary = policy.canaryTag ? byTag.get(policy.canaryTag) : undefined;
    if (canary && stableHash(cohortKey) % 10_000 < Math.round(policy.canaryPercent * 100)) {
        return canary;
    }
    if (policy.stableTags.length > 0) {
        for (const tag of policy.stableTags) {
            const release = byTag.get(tag);
            if (release) {
                return release;
            }
        }
        return null;
    }
    return eligible[0] ?? null;
}

/** A nightly has no stable fallback: on Android the two packages have different identities. */
export function selectNightlyRelease<TRelease extends IRolloutRelease>(
    releases: readonly TRelease[],
    withdrawnTags: ReadonlySet<string>,
): TRelease | null {
    let newest: TRelease | null = null;
    for (const release of releases) {
        if (!isEligibleChannelRelease(release, 'nightly', withdrawnTags)) {
            continue;
        }
        if (!newest || compareSemverTags(release.tag_name, newest.tag_name) > 0) {
            newest = release;
        }
    }
    return newest;
}
