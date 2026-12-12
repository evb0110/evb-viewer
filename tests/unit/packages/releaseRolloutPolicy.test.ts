import { describe, expect, it } from 'vitest';
import { normalizeCanaryPercent, selectReleaseForRollout } from '@releaseSelection';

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
