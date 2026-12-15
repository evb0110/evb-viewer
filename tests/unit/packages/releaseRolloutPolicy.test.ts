import { describe, expect, it } from 'vitest';
import { normalizeCanaryPercent, selectNightlyRelease, selectReleaseForRollout } from '@releaseSelection';

const releases = [{ tag_name: 'v3.0.0' }, { tag_name: 'v2.0.0' }, { tag_name: 'v1.0.0' }];

describe('release rollout policy', () => {
    it('clamps configured percentages and keeps cohorts at the cutoff on stable', () => {
        const rollout = (canaryPercent: number, cohort: string) =>
            selectReleaseForRollout(
                releases,
                { canaryPercent, canaryTag: 'v3.0.0', stableTags: ['v2.0.0'], withdrawnTags: new Set() },
                cohort,
            )?.tag_name;

        expect(['-5', '25', '120'].map(normalizeCanaryPercent)).toEqual([0, 25, 100]);
        expect(rollout(normalizeCanaryPercent('25'), 'a')).toBe('v3.0.0');
        expect(rollout(normalizeCanaryPercent('25'), 'b')).toBe('v2.0.0');
        expect(rollout(22.2, 'a')).toBe('v2.0.0');
        expect(rollout(22.21, 'a')).toBe('v3.0.0');
        expect(rollout(0, 'a')).toBe('v2.0.0');
        expect(rollout(0, '232')).toBe('v2.0.0'); // Bucket 0 still serves stable.
    });

    it('uses preference-ordered stable tags for immediate rollback', () => {
        expect(
            selectReleaseForRollout(
                releases,
                {
                    canaryPercent: 0,
                    canaryTag: null,
                    stableTags: ['v2.0.0', 'v1.0.0'],
                    withdrawnTags: new Set(),
                },
                'cohort',
            )?.tag_name,
        ).toBe('v2.0.0');
    });

    it.each([true, false])('rejects a pinned, canary, or unmarked nightly even if prerelease is %s', (prerelease) => {
        const nightly = { tag_name: 'v3.0.1-nightly.20261215.3', prerelease };
        const candidates = [nightly, ...releases];
        const policy = { canaryPercent: 100, canaryTag: nightly.tag_name, stableTags: ['v2.0.0'], withdrawnTags: new Set<string>() };
        expect(selectReleaseForRollout(candidates, policy, 'test')).toBe(releases[1]);
        expect(selectReleaseForRollout(candidates, { ...policy, canaryTag: null, stableTags: [nightly.tag_name] }, 'test')).toBeNull();
        expect(selectReleaseForRollout(candidates, { ...policy, stableTags: [] }, 'test')).toBe(releases[0]);
    });

    it('requires stable release flags even when a tag is configured', () => {
        const candidates = [{ tag_name: 'v3.0.2', draft: true }, { tag_name: 'v3.0.1', prerelease: true }, ...releases];
        const policy = { canaryPercent: 100, canaryTag: 'v3.0.2', stableTags: ['v3.0.1', 'v1.0.0'], withdrawnTags: new Set<string>() };
        expect(selectReleaseForRollout(candidates, policy, 'test')).toBe(releases[2]);
    });

    it('selects only non-withdrawn published nightlies by version, not GitHub response order', () => {
        const nightly = (tag_name: string) => ({ tag_name, prerelease: true });
        const best = nightly('v3.0.3-nightly.20261212.10');
        const withdrawn = nightly('v3.0.4-nightly.20261214.1');
        const rejected = [
            ...releases,
            withdrawn,
            { ...nightly('v3.0.5-nightly.20261215.1'), draft: true },
            { tag_name: 'v3.0.5-nightly.20261215.2' },
            nightly('v3.0.5-nightly.20260229.1'),
            nightly('v3.0.6-rc.1'),
            nightly('v0.0.0-nightly.drill.123'),
        ];
        const denied = new Set([withdrawn.tag_name]);
        expect(selectNightlyRelease(rejected, denied)).toBeNull();
        expect(
            selectNightlyRelease([...rejected, nightly('v3.0.2-nightly.20261215.1'), best, nightly('v3.0.3-nightly.20261212.9')], denied),
        ).toBe(best);
    });

    it('never serves withdrawn releases', () => {
        expect(
            selectReleaseForRollout(
                releases,
                {
                    canaryPercent: 100,
                    canaryTag: 'v3.0.0',
                    stableTags: ['v2.0.0'],
                    withdrawnTags: new Set(['v3.0.0', 'v2.0.0']),
                },
                'cohort',
            ),
        ).toBeNull();
    });
});
