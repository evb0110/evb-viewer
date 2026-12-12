import { describe, expect, it } from 'vitest';

import { classifyWorktree } from '@scripts/worktrees-prune.mjs';

describe('worktrees prune', () => {
    it('removes only clean worktrees that are merged into a base ref', () => {
        const base = {
            isPrimary: false,
            containsCwd: false,
            dirtyEntries: 0,
            mergedInto: ['origin/main'],
            selectedTarget: true,
            completedTask: true,
            ownerStatus: 'absent',
        };
        expect(classifyWorktree(base)).toEqual({
            action: 'remove',
            reason: 'completed target merged into origin/main',
        });
        expect(
            classifyWorktree({
                ...base,
                isPrimary: true,
            }).action,
        ).toBe('keep');
        expect(
            classifyWorktree({
                ...base,
                containsCwd: true,
            }).action,
        ).toBe('keep');
        expect(
            classifyWorktree({
                ...base,
                dirtyEntries: 2,
            }),
        ).toEqual({
            action: 'keep',
            reason: '2 uncommitted change(s)',
        });
        expect(
            classifyWorktree({
                ...base,
                mergedInto: [],
            }),
        ).toEqual({
            action: 'keep',
            reason: 'HEAD not merged into any base ref',
        });
        expect(
            classifyWorktree({
                ...base,
                selectedTarget: false,
                completedTask: true,
                ownerStatus: 'absent',
            }),
        ).toEqual({
            action: 'keep',
            reason: 'not the selected cleanup target',
        });
        expect(
            classifyWorktree({
                ...base,
                selectedTarget: true,
                completedTask: false,
                ownerStatus: 'absent',
            }),
        ).toEqual({
            action: 'keep',
            reason: 'completed-task evidence required',
        });
        expect(
            classifyWorktree({
                ...base,
                selectedTarget: true,
                completedTask: true,
                ownerStatus: 'active',
                ownerReason: 'live',
            }),
        ).toEqual({
            action: 'keep',
            reason: 'live',
        });
        expect(
            classifyWorktree({
                ...base,
                selectedTarget: true,
                completedTask: true,
                ownerStatus: 'absent',
            }),
        ).toEqual({
            action: 'remove',
            reason: 'completed target merged into origin/main',
        });
        expect(
            classifyWorktree({
                ...base,
                missing: true,
                mergedInto: [],
            }),
        ).toEqual({
            action: 'keep',
            reason: 'stale registration cleanup requires a safe metadata-only operation',
        });
    });
});
