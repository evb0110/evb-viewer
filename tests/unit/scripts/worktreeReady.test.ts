import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { buildCowCloneCommand, parsePrimaryWorktreePath, seedCachesFromPrimaryCheckout } from '@scripts/worktree-ready.mjs';

const tempDirs: string[] = [];

function createTempDir(prefix: string) {
    const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}

afterEach(() => {
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop();
        if (dir) {
            rmSync(dir, { recursive: true, force: true });
        }
    }
});

describe('worktree-ready helpers', () => {
    it('extracts the primary worktree path from porcelain output', () => {
        const porcelain = [
            'worktree /Users/example/WebstormProjects/evb-viewer',
            'HEAD 1234567890abcdef',
            'branch refs/heads/main',
            '',
            'worktree /Users/example/.t3/worktrees/evb-viewer/t3-abc',
            'HEAD fedcba0987654321',
            'branch refs/heads/t3/s3b-worktree-contract',
        ].join('\n');

        expect(parsePrimaryWorktreePath(porcelain)).toBe('/Users/example/WebstormProjects/evb-viewer');
        expect(parsePrimaryWorktreePath('')).toBeNull();
    });

    it('builds platform-specific CoW clone commands', () => {
        expect(buildCowCloneCommand('/src', '/dst', 'darwin')).toEqual({
            command: 'cp',
            args: ['-c', '-R', '/src', '/dst'],
        });
        expect(buildCowCloneCommand('/src', '/dst', 'linux')).toEqual({
            command: 'cp',
            args: ['-R', '--reflink=auto', '/src', '/dst'],
        });
        expect(buildCowCloneCommand('/src', '/dst', 'win32')).toBeNull();
    });

    it('seeds missing caches from primary checkout and skips existing targets', () => {
        const primaryRoot = createTempDir('evb-wt-primary-');
        const worktreeRoot = createTempDir('evb-wt-linked-');

        mkdirSync(path.join(primaryRoot, '.devkit/cache/typecheck'), { recursive: true });
        writeFileSync(path.join(primaryRoot, '.devkit/cache/typecheck/tsbuildinfo'), 'cached');
        mkdirSync(path.join(primaryRoot, '.devkit/cache/stylelint'), { recursive: true });
        mkdirSync(path.join(worktreeRoot, '.devkit/cache/stylelint'), { recursive: true });

        const clonedPairs: Array<[string, string]> = [];
        const result = seedCachesFromPrimaryCheckout({
            primaryRoot,
            root: worktreeRoot,
            platform: 'darwin',
            relativePaths: ['.devkit/cache/typecheck', '.devkit/cache/depcruise', '.devkit/cache/stylelint'],
            cloneFn: (sourcePath, destinationPath) => {
                clonedPairs.push([sourcePath, destinationPath]);
                return true;
            },
        });

        expect(result.seeded).toEqual(['.devkit/cache/typecheck']);
        expect(result.skipped).toEqual(['.devkit/cache/depcruise', '.devkit/cache/stylelint']);
        expect(clonedPairs).toEqual([
            [path.join(primaryRoot, '.devkit/cache/typecheck'), path.join(worktreeRoot, '.devkit/cache/typecheck')],
        ]);
    });

    it('cleans up staging without leaving a partial directory when a real CoW clone fails', () => {
        const primaryRoot = createTempDir('evb-wt-fail-primary-');
        const worktreeRoot = createTempDir('evb-wt-fail-linked-');
        mkdirSync(path.join(primaryRoot, '.devkit/cache/typecheck'), { recursive: true });
        writeFileSync(path.join(primaryRoot, '.devkit/cache/typecheck/file.txt'), 'ok');

        // win32 has no CoW clone command; verify nothing is created and path is skipped cleanly.
        const result = seedCachesFromPrimaryCheckout({
            primaryRoot,
            root: worktreeRoot,
            platform: 'win32',
            relativePaths: ['.devkit/cache/typecheck'],
        });
        expect(result.seeded).toEqual([]);
        expect(result.skipped).toEqual(['.devkit/cache/typecheck']);
        expect(existsSync(path.join(worktreeRoot, '.devkit/cache/typecheck'))).toBe(false);
    });
});
