import {describe, expect, it} from 'vitest';
import {selectReleaseForRollout} from '@releaseSelection';

const releases = [{tag_name: 'v3.0.0'}, {tag_name: 'v2.0.0'}, {tag_name: 'v1.0.0'}];

describe('release rollout policy', () => {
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
