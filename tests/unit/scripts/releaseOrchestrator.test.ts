import { describe, expect, it } from 'vitest';
import path from 'node:path';
import {
    copyExtensionZipToPrimary,
    ensureReleaseWorktree,
    getReleaseWorktreePath,
    parseReleaseArgs,
    resolvePrimaryCheckout,
    runRelease,
} from '@scripts/release/release.mjs';
import { parseNightlyReleaseArgs, runNightlyRelease } from '@scripts/release/release-nightly.mjs';

describe('one-command release orchestrator', () => {
    it('parses CLI arguments with default patch level and rejects invalid combinations', () => {
        expect(parseReleaseArgs([])).toEqual({
            level: 'patch',
            skipWeb: false,
            fromNightly: false,
            dryRun: false,
        });
        expect(parseReleaseArgs(['--', 'minor', '--skip-web', '--dry-run'])).toEqual({
            level: 'minor',
            skipWeb: true,
            fromNightly: false,
            dryRun: true,
        });
        expect(parseReleaseArgs(['--level', 'major'])).toEqual({
            level: 'major',
            skipWeb: false,
            fromNightly: false,
            dryRun: false,
        });
        expect(parseReleaseArgs(['--level=minor'])).toEqual({
            level: 'minor',
            skipWeb: false,
            fromNightly: false,
            dryRun: false,
        });
        expect(parseReleaseArgs(['--from-nightly'])).toEqual({
            level: 'patch',
            skipWeb: false,
            fromNightly: true,
            dryRun: false,
        });

        expect(() => parseReleaseArgs(['--from-nightly', 'minor'])).toThrow('Usage:');
        expect(() => parseReleaseArgs(['patch', '--level', 'minor'])).toThrow('Usage:');
        expect(() => parseReleaseArgs(['--unknown'])).toThrow('Usage:');
        expect(() => parseReleaseArgs(['invalid'])).toThrow('Usage:');
    });

    it('resolves primary checkout from git worktree list --porcelain and builds release worktree path', () => {
        const primary = resolvePrimaryCheckout(() =>
            [
                'worktree /Users/example/WebstormProjects/evb-viewer',
                'HEAD 1234567890abcdef1234567890abcdef12345678',
                'branch refs/heads/main',
                '',
                'worktree /Users/example/.t3/worktrees/evb-viewer/t3-abc',
                'HEAD fedcba0987654321fedcba0987654321fedcba09',
                'branch refs/heads/t3/s4-one-command-release',
            ].join('\n'),
        );
        expect(primary).toBe('/Users/example/WebstormProjects/evb-viewer');
        expect(getReleaseWorktreePath(primary)).toBe(
            path.join('/Users/example/WebstormProjects/evb-viewer', '.devkit', 'release-worktree'),
        );
    });

    it('bootstraps the persistent release worktree with .keep and secret symlinks', () => {
        const primaryCheckout = '/repo/primary';
        const releaseWorktreePath = path.join(primaryCheckout, '.devkit', 'release-worktree');
        const gitCalls: string[][] = [];
        const writtenFiles: Array<{ filePath: string; content: string }> = [];
        const symlinks: Array<{ target: string; linkPath: string }> = [];

        ensureReleaseWorktree(
            {
                primaryCheckout,
                releaseWorktreePath,
                tag: 'v0.1.601',
            },
            {
                runCommand: (_command, args) => {
                    gitCalls.push(args);
                    return '';
                },
                existsFn: (targetPath) =>
                    targetPath === path.join(primaryCheckout, '.env.yandex.local') || targetPath === path.join(primaryCheckout, '.vercel'),
                pathOrSymlinkExistsFn: () => false,
                mkdirFn: () => undefined,
                writeFileFn: (filePath, content) => {
                    writtenFiles.push({ filePath: String(filePath), content: String(content) });
                },
                symlinkFn: (target, linkPath) => {
                    symlinks.push({ target: String(target), linkPath: String(linkPath) });
                },
            },
        );

        expect(gitCalls).toEqual([['worktree', 'add', '--detach', releaseWorktreePath, 'v0.1.601']]);
        expect(writtenFiles).toHaveLength(1);
        expect(writtenFiles[0]?.filePath).toBe(path.join(releaseWorktreePath, '.keep'));
        expect(writtenFiles[0]?.content).toContain('owner: pnpm release');
        expect(symlinks).toEqual([
            {
                target: path.join(primaryCheckout, '.env.yandex.local'),
                linkPath: path.join(releaseWorktreePath, '.env.yandex.local'),
            },
            {
                target: path.join(primaryCheckout, '.vercel'),
                linkPath: path.join(releaseWorktreePath, '.vercel'),
            },
        ]);
    });

    it('copies the Chrome extension zip to the primary checkout when built in the release worktree', () => {
        const primaryCheckout = '/repo/primary';
        const releaseWorktreePath = path.join(primaryCheckout, '.devkit', 'release-worktree');
        const copied: Array<{ src: string; dst: string }> = [];
        const destination = copyExtensionZipToPrimary(
            {
                primaryCheckout,
                releaseWorktreePath,
                version: '0.1.601',
            },
            {
                existsFn: () => true,
                mkdirFn: () => undefined,
                copyFileFn: (src, dst) => {
                    copied.push({ src: String(src), dst: String(dst) });
                },
            },
        );

        expect(destination).toBe(path.join(primaryCheckout, 'dist-chrome-extension', 'evb-viewer-chrome-0.1.601.zip'));
        expect(copied).toEqual([
            {
                src: path.join(releaseWorktreePath, 'dist-chrome-extension', 'evb-viewer-chrome-0.1.601.zip'),
                dst: path.join(primaryCheckout, 'dist-chrome-extension', 'evb-viewer-chrome-0.1.601.zip'),
            },
        ]);
    });

    it('prints structured JSON plan in --dry-run mode without dispatching or mutating', async () => {
        const candidateSha = 'b'.repeat(40);
        const stdoutChunks: string[] = [];
        let dispatched = false;
        let streamed = false;

        const result = await runRelease(['patch', '--dry-run'], {
            runCommand: (_command, args) => {
                if (args[0] === 'fetch') {
                    return '';
                }
                throw new Error(`Unexpected command in dry-run: ${args.join(' ')}`);
            },
            runStreamed: () => {
                streamed = true;
            },
            assertNoReleaseInFlightFn: () => {},
            resolvePrimaryCheckoutFn: () => '/repo/primary',
            selectOverlappableCandidateFn: () => ({
                sha: candidateSha,
                run: {
                    id: 12345,
                    html_url: 'https://github.com/evb0110/evb-viewer/actions/runs/12345',
                },
                lastTag: 'v0.1.600',
                ciStatus: 'in_progress',
            }),
            assertNightlyAncestryFn: () => {},
            assertReleaseCandidateFn: () => ({
                candidateSha,
                existingTag: false,
                tag: 'v0.1.601',
                version: '0.1.601',
            }),
            dispatchReleaseWorkflowFn: async () => {
                dispatched = true;
                return { workflowRunId: 1, runUrl: '' };
            },
            stdout: { write: (chunk) => stdoutChunks.push(chunk) },
        });

        expect(dispatched).toBe(false);
        expect(streamed).toBe(false);
        expect(result.dryRun).toBe(true);
        expect(JSON.parse(stdoutChunks.join(''))).toEqual({
            candidateSha,
            candidateCiRunId: 12345,
            candidateCiStatus: 'in_progress',
            currentVersion: '0.1.600',
            nextVersion: '0.1.601',
            tag: 'v0.1.601',
            releaseWorktreePath: path.join('/repo/primary', '.devkit', 'release-worktree'),
        });
    });

    it('orchestrates dispatch, ci-wait by run ID, release-status, and release-worktree web/extension publish', async () => {
        const candidateSha = 'c'.repeat(40);
        const capturedCalls: Array<{ command: string; args: string[]; cwd: string | undefined }> = [];
        const streamedCalls: Array<{ command: string; args: string[]; cwd: string | undefined }> = [];
        const stdoutChunks: string[] = [];
        const releaseWorktreePath = path.join('/repo/primary', '.devkit', 'release-worktree');
        let ensuredWorktree = false;

        const result = await runRelease(['patch'], {
            nodeExecPath: '/usr/local/bin/node',
            runCommand: (command, args, options) => {
                capturedCalls.push({ command, args, cwd: options?.cwd ? String(options.cwd) : undefined });
                if (command === 'gh' && args[0] === 'repo') {
                    return 'evb0110/evb-viewer';
                }
                if (command === '/usr/local/bin/node' && args[0] === 'scripts/release/release-status.mjs') {
                    return 'Release status: v0.1.601\nstate: complete';
                }
                return '';
            },
            runStreamed: (command, args, options) => {
                streamedCalls.push({ command, args, cwd: options?.cwd ? String(options.cwd) : undefined });
            },
            assertNoReleaseInFlightFn: () => {},
            resolvePrimaryCheckoutFn: () => '/repo/primary',
            selectOverlappableCandidateFn: () => ({
                sha: candidateSha,
                run: {
                    id: 22222,
                    html_url: 'https://github.com/evb0110/evb-viewer/actions/runs/22222',
                },
                lastTag: 'v0.1.600',
                ciStatus: 'success',
            }),
            assertNightlyAncestryFn: () => {},
            assertReleaseCandidateFn: () => ({
                candidateSha,
                existingTag: false,
                tag: 'v0.1.601',
                version: '0.1.601',
            }),
            dispatchReleaseWorkflowFn: async () => ({
                workflowRunId: 777888,
                runUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/777888',
            }),
            ensureReleaseWorktreeFn: () => {
                ensuredWorktree = true;
            },
            copyExtensionZipToPrimaryFn: () => path.join('/repo/primary', 'dist-chrome-extension', 'evb-viewer-chrome-0.1.601.zip'),
            stdout: { write: (chunk) => stdoutChunks.push(chunk) },
        });

        expect(result.dryRun).toBe(false);
        expect(ensuredWorktree).toBe(true);
        expect(streamedCalls).toEqual([
            {
                command: 'ci-wait',
                args: ['-r', '777888', '-T', '7200'],
                cwd: undefined,
            },
            {
                command: 'pnpm',
                args: ['install', '--frozen-lockfile', '--prefer-offline'],
                cwd: releaseWorktreePath,
            },
            {
                command: '/usr/local/bin/node',
                args: ['scripts/release/publish-web-and-extension.mjs'],
                cwd: releaseWorktreePath,
            },
        ]);
        expect(capturedCalls).toContainEqual({
            command: '/usr/local/bin/node',
            args: ['scripts/release/release-status.mjs', 'v0.1.601'],
            cwd: undefined,
        });
        expect(capturedCalls).toContainEqual({
            command: 'git',
            args: ['checkout', '--detach', 'v0.1.601'],
            cwd: releaseWorktreePath,
        });
        const output = stdoutChunks.join('');
        expect(output).toContain('Release summary: v0.1.601');
        expect(output).toContain('https://github.com/evb0110/evb-viewer/releases/tag/v0.1.601');
        expect(output).toContain('https://github.com/evb0110/evb-viewer/actions/runs/777888');
    });

    it('skips release worktree and web/extension publishing when --skip-web is passed', async () => {
        const candidateSha = 'd'.repeat(40);
        const streamedCalls: Array<{ command: string; args: string[] }> = [];
        let ensuredWorktree = false;

        const result = await runRelease(['--skip-web'], {
            nodeExecPath: '/usr/local/bin/node',
            runCommand: (command, args) => {
                if (command === 'gh' && args[0] === 'repo') {
                    return 'evb0110/evb-viewer';
                }
                return 'state: complete';
            },
            runStreamed: (command, args) => {
                streamedCalls.push({ command, args });
            },
            assertNoReleaseInFlightFn: () => {},
            resolvePrimaryCheckoutFn: () => '/repo/primary',
            selectOverlappableCandidateFn: () => ({
                sha: candidateSha,
                run: { id: 33333, html_url: '' },
                lastTag: 'v0.1.600',
                ciStatus: 'success',
            }),
            assertNightlyAncestryFn: () => {},
            assertReleaseCandidateFn: () => ({
                candidateSha,
                existingTag: false,
                tag: 'v0.1.601',
                version: '0.1.601',
            }),
            dispatchReleaseWorkflowFn: async () => ({
                workflowRunId: 999000,
                runUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/999000',
            }),
            ensureReleaseWorktreeFn: () => {
                ensuredWorktree = true;
            },
            stdout: { write: () => {} },
        });

        expect(ensuredWorktree).toBe(false);
        expect(streamedCalls).toEqual([{ command: 'ci-wait', args: ['-r', '999000', '-T', '7200'] }]);
        expect(result.dryRun).toBe(false);
    });
});

describe('resuming the web part of a public release', () => {
    const resume = async (argv: string[], failing = '') => {
        const calls: string[] = [];
        const step = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            calls.push(line);
            if (failing && line.includes(failing)) {
                throw new Error(`${failing} failed`);
            }
            return command === 'gh' ? 'evb0110/evb-viewer' : '';
        };
        const run = runRelease(argv, {
            nodeExecPath: 'node',
            runCommand: step,
            runStreamed: (command, args, options) => {
                step(command, args);
                if (args[0]?.includes('publish-web')) {
                    expect(options?.env?.EVB_RELEASE_TAG).toBe('v0.2.0');
                }
            },
            assertNoReleaseInFlightFn: () => {},
            assertNightlyAncestryFn: () => {},
            assertReleaseCandidateFn: () => ({ candidateSha: 'c'.repeat(40), existingTag: false, tag: 'v0.2.0', version: '0.2.0' }),
            selectOverlappableCandidateFn: () => ({
                sha: 'c'.repeat(40),
                run: { id: 1, html_url: '' },
                lastTag: 'v0.1.637',
                ciStatus: 'success',
            }),
            dispatchReleaseWorkflowFn: async () => {
                calls.push('dispatch');
                return { workflowRunId: 2, runUrl: '' };
            },
            resolvePrimaryCheckoutFn: () => '/repo/primary',
            ensureReleaseWorktreeFn: () => {},
            copyExtensionZipToPrimaryFn: () => null,
            stdout: { write: () => {} },
        });
        return { calls, message: await run.then(() => '', String) };
    };

    it('publishes only the wanted targets of that tag and starts no release', async () => {
        const { calls, message } = await resume(['--', '--resume-web', 'v0.2.0', '--skip-vercel', '--skip-extension']);
        expect(message).toBe('');
        expect(calls).toContain('git checkout --detach v0.2.0');
        expect(calls.at(-1)).toBe('node scripts/release/publish-web-and-extension.mjs --skip-vercel --skip-extension');
        expect(calls).not.toContain('dispatch');
    });

    it.each(['release-status', 'pnpm install', 'publish-web'])(
        'names the resume command when %s fails after a release',
        async (failing) => {
            const { calls, message } = await resume(['minor'], failing);
            expect(calls).toContain('dispatch');
            expect(message).toContain('do not start another release');
            expect(message).toContain('pnpm release -- --resume-web v0.2.0');
        },
    );

    it('refuses a missing or wrong tag, other flags, and a resume of nothing', () => {
        for (const argv of [
            ['--resume-web'],
            ['--resume-web', '0.2.0'],
            ['--resume-web', 'v0.2.0', 'minor'],
            ['--resume-web', 'v0.2.0', '--skip-vercel', '--skip-yandex', '--skip-extension'],
        ]) {
            expect(() => parseReleaseArgs(argv)).toThrow('Usage:');
        }
    });
});

describe('one-command nightly release orchestrator', () => {
    it('parses nightly orchestrator flags and rejects unknown arguments', () => {
        expect(parseNightlyReleaseArgs([])).toEqual({
            ifChanged: false,
            skipWeb: false,
            tempPreview: false,
            dryRun: false,
        });
        expect(parseNightlyReleaseArgs(['--', '--if-changed', '--temp-preview', '--dry-run'])).toEqual({
            ifChanged: true,
            skipWeb: false,
            tempPreview: true,
            dryRun: true,
        });
        expect(() => parseNightlyReleaseArgs(['--unknown'])).toThrow('Usage:');
    });

    it('dispatches nightly release, waits, verifies status, and deploys viewer-nightly only', async () => {
        const candidateSha = 'e'.repeat(40);
        const primaryCheckout = '/repo/primary';
        const releaseWorktreePath = path.join(primaryCheckout, '.devkit', 'release-worktree');
        const streamedCalls: Array<{
            command: string;
            args: string[];
            cwd?: string | undefined;
            env?: NodeJS.ProcessEnv | undefined;
        }> = [];
        const stdoutChunks: string[] = [];

        const result = await runNightlyRelease([], {
            nodeExecPath: '/usr/local/bin/node',
            env: { PATH: '/usr/bin' },
            planNightlyFn: () => ({
                skip: false,
                candidateSha,
                candidateCiRunId: 44444,
                nextVersion: '0.1.618-nightly.20261217.1',
                tag: 'v0.1.618-nightly.20261217.1',
            }),
            resolvePrimaryCheckoutFn: () => primaryCheckout,
            dispatchReleaseWorkflowFn: async (params) => {
                expect(params).toEqual({
                    repo: 'evb0110/evb-viewer',
                    candidateSha,
                    version: '0.1.618-nightly.20261217.1',
                    channel: 'nightly',
                });
                return {
                    workflowRunId: 888999,
                    runUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/888999',
                };
            },
            ensureReleaseWorktreeFn: () => {},
            runCommand: (command, args) => {
                if (command === 'gh' && args[0] === 'repo') {
                    return 'evb0110/evb-viewer';
                }
                return 'state: complete';
            },
            runStreamed: (command, args, options) => {
                streamedCalls.push({ command, args, cwd: options?.cwd ? String(options.cwd) : undefined, env: options?.env });
            },
            stdout: {
                write: (chunk) => {
                    stdoutChunks.push(chunk);
                    return true;
                },
            },
        });

        expect(result.dryRun).toBe(false);
        expect(result.skipped).toBe(false);
        expect(streamedCalls).toEqual([
            {
                command: 'ci-wait',
                args: ['-r', '888999', '-T', '7200'],
                cwd: undefined,
                env: undefined,
            },
            {
                command: 'pnpm',
                args: ['install', '--frozen-lockfile', '--prefer-offline'],
                cwd: releaseWorktreePath,
                env: undefined,
            },
            {
                command: '/usr/local/bin/node',
                args: ['scripts/deployVercelPrivate.mjs', '--target=viewer-nightly', '--prod', '--logs'],
                cwd: releaseWorktreePath,
                env: {
                    PATH: '/usr/bin',
                    EVB_APP_VERSION: '0.1.618-nightly.20261217.1',
                    EVB_NOINDEX: '1',
                    EVB_SENTRY_ENVIRONMENT: 'nightly',
                },
            },
        ]);
        expect(stdoutChunks.join('')).toContain('Nightly release summary: v0.1.618-nightly.20261217.1');
    });
});
