import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, writeFileSync, mkdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { stringify } from 'yaml';
import {
    assertNoLiveReleaseInFlight,
    findOpenGithubAutoMergePrs,
    nextVersion,
    planNext,
    waitAndDispatchNext,
} from '@scripts/release/cut-next.mjs';
import { nativeInstallerNames, nativeMatrix, stageNativeLeg } from '@scripts/release/nativeArtifacts';
import { verifyNativeFeed } from '@scripts/release/nativeFeed';
import { publishNext } from '@scripts/release/publish-next.mjs';

const sha = 'a'.repeat(40);
const date = new Date('2026-12-21T00:01:00Z');
const version = '0.1.636-nightly.20261220.2';
const tag = 'next-v' + version;

function repository(gates = 'success', options: { nextTags?: string[]; tagShas?: Record<string, string>; releases?: string[] } = {}) {
    const nextTags = options.nextTags ?? [];
    const tagShas = options.tagShas ?? {};
    const releases = options.releases ?? ['next-v0.1.636-nightly.20261220.1'];
    return (command: string, args: string[]) => {
        const line = [command, ...args].join(' ');
        if (line.startsWith('git tag --list next-')) {
            return nextTags.join('\n');
        }
        if (line.startsWith('git tag --list v')) {
            return 'v0.1.635\nv' + version;
        }
        if (line.startsWith('git rev-parse --verify ')) {
            const ref = args[2] ?? '';
            const tagName = ref.replace(/\^\{commit\}$/u, '');
            if (tagName in tagShas) {
                return tagShas[tagName]!;
            }
            return sha;
        }
        if (line.startsWith('git rev-parse')) {
            return sha;
        }
        if (line.startsWith('git fetch') || line.startsWith('git merge-base')) {
            return '';
        }
        if (line.includes('/releases?per_page')) {
            return releases.join('\n');
        }
        if (line.includes('workflows/release.yml/runs')) {
            return '90\tv' + version + '\n91\tv' + version;
        }
        if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
            return JSON.stringify({
                workflow_runs: [{ id: 85, head_branch: 'main', head_sha: sha, event: 'push', conclusion: 'success' }],
            });
        }
        if (line.includes('/85/jobs?')) {
            return gates;
        }
        throw new Error(line);
    };
}

async function stage(root: string) {
    const source = join(root, 'input');
    mkdirSync(source);
    mkdirSync(join(root, 'legs'));
    for (const [name, target] of Object.entries(nativeMatrix)) {
        const { primary, other } = nativeInstallerNames(target, version);
        const url = target.platform === 'darwin' ? other[0] : primary;
        if (!url) {
            throw new Error('Missing update payload');
        }
        const data = Buffer.from(url);
        const sha512 = createHash('sha512').update(data).digest('base64');
        const feed = stringify({
            version,
            path: url,
            sha512,
            files: [{ url, sha512, size: data.length }],
            releaseDate: date.toISOString(),
        });
        for (const file of [primary, ...other]) {
            writeFileSync(join(source, file), file.endsWith('.yml') ? feed : file);
        }
        const leg = join(root, 'legs', 'next-' + name + (name === 'win-x64' ? '-2' : '-1'));
        await stageNativeLeg(target, { version, identity: 'nightly', commit: sha }, source, leg);
        await verifyNativeFeed(target, version, leg);
    }
}

function github(fault = '', options: { initialTagSha?: string | null } = {}) {
    const files: Array<{ name: string; size: number; digest: string; state: string }> = [];
    let tagSha: string | null = options.initialTagSha ?? null;
    let tagCreates = 0;
    let created = false;
    let draft = true;
    let reads = 0;
    const execute = (command: string, args: string[]) => {
        expect(command).toBe('gh');
        if (args.includes('repos/{owner}/{repo}/git/refs')) {
            expect(args).toContain('ref=refs/tags/' + tag);
            expect(args).toContain('sha=' + sha);
            tagCreates++;
            tagSha = sha;
            return '';
        }
        if (args.includes('repos/{owner}/{repo}/releases')) {
            expect(args).toEqual(
                expect.arrayContaining([
                    'POST',
                    'draft=true',
                    'prerelease=true',
                    'make_latest=false',
                    'tag_name=' + tag,
                    'target_commitish=' + sha,
                ]),
            );
            created = true;
            return '101';
        }
        if (args[0] === 'release') {
            expect(created && draft).toBe(true);
            expect(args.slice(1, 3)).toEqual(['upload', tag]);
            const paths = args.slice(3);
            expect(paths).toHaveLength(9);
            for (const file of paths) {
                const name = basename(file);
                expect(name).toMatch(/^(?:EVB-Viewer-Next-|next-)/u);
                const bytes = readFileSync(file);
                const digest = 'sha256:' + createHash('sha256').update(bytes).digest('hex');
                files.push({ name, size: bytes.length, digest, state: 'uploaded' });
            }
            return '';
        }
        if (args.includes('PATCH')) {
            expect(reads).toBe(1);
            expect(args).toEqual(
                expect.arrayContaining(['draft=false', 'prerelease=true', 'make_latest=false', 'repos/{owner}/{repo}/releases/101']),
            );
            draft = false;
            return '';
        }
        if (args.includes('repos/{owner}/{repo}/git/ref/tags/' + tag)) {
            if (created && fault === 'ref') {
                return '0'.repeat(40);
            }
            if (tagSha === null) {
                const err = new Error('gh: Not Found (HTTP 404)');
                throw err;
            }
            return tagSha;
        }
        expect(args).toContain('repos/{owner}/{repo}/releases/101');
        reads++;
        const assets = files.map((file) => (fault === 'digest' ? { ...file, digest: null } : file));
        if (fault === 'missing') {
            assets.pop();
        }
        return JSON.stringify({ draft, prerelease: fault !== 'visibility', tag_name: tag, assets });
    };
    return { execute, state: () => ({ created, draft, reads, tagCreates }) };
}

describe('EVB Viewer Next delivery', () => {
    it('reserves attempts and drafts independently of Electron and supports a midnight rollover', () => {
        expect(nextVersion('0.1.636', '20261220', ['v' + version, 'v0.1.636-nightly.20261220.9'])).toBe('0.1.636-nightly.20261220.1');
        expect(nextVersion('0.1.636', '20261221', [tag])).toBe('0.1.636-nightly.20261221.1');
        expect(() => nextVersion('0.1.636', '20261219', [tag])).toThrow(/newer/u);
        expect(() => nextVersion('0.1.636', '20261220', ['next-v0.1.636-nightly.20261220.99'])).toThrow(/exhausted/u);
        const candidate = { sha, version, runId: '90' };
        expect(planNext({ date, candidate, execute: repository() })).toEqual({ tag, version, sha, ci: 85 });
        expect(() => planNext({ date, candidate: { ...candidate, runId: '91' }, execute: repository() })).toThrow(/reserved/u);
        expect(() => planNext({ date, candidate, execute: repository('failure') })).toThrow(/gates_ok/u);
        expect(() => planNext({ date, candidate: { ...candidate, version: '0.1.636-nightly.20261222.1' }, execute: repository() })).toThrow(
            /date/u,
        );
        // A tag left behind by a failed packaging run reserves its slot for planning and gate validation.
        expect(nextVersion('0.1.636', '20261220', ['next-v0.1.636-nightly.20261220.1', 'next-v0.1.636-nightly.20261220.2'])).toBe(
            '0.1.636-nightly.20261220.3',
        );
        expect(() => planNext({ date, candidate, execute: repository('success', { nextTags: [tag], tagShas: { [tag]: sha } }) })).toThrow(
            /reserved/u,
        );
        // publish-next.mjs allows its own reserved tag only when it points at exact candidate.sha with no existing release.
        expect(
            planNext({
                date,
                candidate,
                allowReservedTag: true,
                execute: repository('success', { nextTags: [tag], tagShas: { [tag]: sha } }),
            }),
        ).toEqual({ tag, version, sha, ci: 85 });
        expect(() =>
            planNext({
                date,
                candidate,
                allowReservedTag: true,
                execute: repository('success', { nextTags: [tag], tagShas: { [tag]: 'b'.repeat(40) } }),
            }),
        ).toThrow(/points to/u);
        expect(() =>
            planNext({
                date,
                candidate,
                allowReservedTag: true,
                execute: repository('success', {
                    nextTags: [tag],
                    tagShas: { [tag]: sha },
                    releases: ['next-v0.1.636-nightly.20261220.1', tag],
                }),
            }),
        ).toThrow(/reserved/u);
    });

    it('refuses cross-architecture feeds, wrong bytes and unbound inputs before contacting GitHub', async ({ onTestFinished }) => {
        const root = mkdtempSync(join(tmpdir(), 'next-matrix-'));
        onTestFinished(() => rmSync(root, { force: true, recursive: true }));
        await stage(root);
        const x64 = join(root, 'legs/next-win-x64-2');
        const other = readFileSync(join(root, 'input/next-win-arm64.yml'));
        writeFileSync(join(x64, 'next-win-x64.yml'), other);
        await expect(verifyNativeFeed(nativeMatrix['win-x64'], version, x64)).rejects.toThrow();
        const mac = join(root, 'legs/next-mac-arm64-1');
        writeFileSync(join(mac, 'EVB-Viewer-Next-' + version + '-arm64.zip'), 'different');
        await expect(verifyNativeFeed(nativeMatrix['mac-arm64'], version, mac)).rejects.toThrow();
        const service = github();
        await expect(publishNext({ tag, sha, version }, root, service.execute)).rejects.toThrow(/Mismatched/u);
        expect(service.state().created).toBe(false);
    });

    it.for(['digest', 'missing', 'ref', 'visibility', ''])(
        'verifies the draft and public digests and tag, fault "%s"',
        async (fault, { onTestFinished }) => {
            const root = mkdtempSync(join(tmpdir(), 'next-draft-'));
            onTestFinished(() => rmSync(root, { force: true, recursive: true }));
            await stage(root);
            const service = github(fault);
            const publication = publishNext({ tag, sha, version }, root, service.execute);
            if (fault) {
                await expect(publication).rejects.toThrow(/Next (?:release|tag)/u);
                expect(service.state()).toEqual({ created: true, draft: true, reads: 1, tagCreates: 1 });
            } else {
                const result = await publication;
                expect(result.files).toHaveLength(9);
                expect(service.state()).toEqual({ created: true, draft: false, reads: 2, tagCreates: 1 });
            }
        },
    );

    it('handles absent, same-SHA reserved, and mismatched-SHA existing tags in publishNext', async ({ onTestFinished }) => {
        const rootAbsent = mkdtempSync(join(tmpdir(), 'next-tag-absent-'));
        const rootSame = mkdtempSync(join(tmpdir(), 'next-tag-same-'));
        const rootWrong = mkdtempSync(join(tmpdir(), 'next-tag-wrong-'));
        onTestFinished(() => {
            rmSync(rootAbsent, { force: true, recursive: true });
            rmSync(rootSame, { force: true, recursive: true });
            rmSync(rootWrong, { force: true, recursive: true });
        });
        await Promise.all([stage(rootAbsent), stage(rootSame), stage(rootWrong)]);

        // 1. Tag absent -> creates tag via POST git/refs and publishes.
        const absentService = github('', { initialTagSha: null });
        const absentResult = await publishNext({ tag, sha, version }, rootAbsent, absentService.execute);
        expect(absentResult.files).toHaveLength(9);
        expect(absentService.state()).toEqual({ created: true, draft: false, reads: 2, tagCreates: 1 });

        // 2. Tag already reserved at exact same SHA -> skips POST git/refs and publishes.
        const sameService = github('', { initialTagSha: sha });
        const sameResult = await publishNext({ tag, sha, version }, rootSame, sameService.execute);
        expect(sameResult.files).toHaveLength(9);
        expect(sameService.state()).toEqual({ created: true, draft: false, reads: 2, tagCreates: 0 });

        // 3. Tag already present at a different SHA -> fails before POST git/refs and before creating any release.
        const wrongService = github('', { initialTagSha: 'f'.repeat(40) });
        await expect(publishNext({ tag, sha, version }, rootWrong, wrongService.execute)).rejects.toThrow(/different commit/u);
        expect(wrongService.state()).toEqual({ created: false, draft: true, reads: 0, tagCreates: 0 });
    });

    it('enforces a two-phase freeze: prints APP MERGES OK after tag reservation, waits for finalize_next, and prints FREEZE OVER only on publish', async () => {
        const expectedVersion = '0.1.636-nightly.20261221.1';
        let ciPolls = 0;
        let breakpointPolls = 0;
        let breakpointDispatched = false;
        let gatePolls = 0;
        let dispatchedArgs: string[] | null = null;
        const execute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.startsWith('git show ' + sha + ':scripts/ci/lanes.ts')) {
                return "export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';\n";
            }
            if (line.startsWith('git tag --list next-')) {
                return '';
            }
            if (line.startsWith('git tag --list v')) {
                return 'v0.1.635\nv' + version;
            }
            if (line.startsWith('git rev-parse --verify')) {
                return 'b'.repeat(40);
            }
            if (line.startsWith('git rev-parse')) {
                return sha;
            }
            if (line.startsWith('git diff --numstat')) {
                return '1\t0\tdesktop/src/main.rs';
            }
            if (line.startsWith('git fetch') || line.startsWith('git merge-base')) {
                return '';
            }
            if (line.startsWith('gh run list --workflow release.yml')) {
                return '[]';
            }
            if (line.startsWith('gh pr list --state open --base main')) {
                return JSON.stringify([
                    {
                        number: 2810,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2810',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2812,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2812',
                        autoMergeRequest: null,
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2813,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2813',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: 'desktop/src/main.rs' }],
                    },
                ]);
            }
            if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=' + sha)) {
                breakpointPolls++;
                return JSON.stringify({
                    workflow_runs: breakpointDispatched
                        ? [
                              {
                                  id: 505,
                                  head_branch: 'main',
                                  head_sha: sha,
                                  status: breakpointPolls >= 3 ? 'completed' : 'in_progress',
                                  conclusion: breakpointPolls >= 3 ? 'success' : null,
                                  html_url: 'https://example/bp-505',
                              },
                          ]
                        : [],
                });
            }
            if (line.startsWith('gh workflow run platform-breakpoint.yml --ref main')) {
                breakpointDispatched = true;
                return '';
            }
            if (line.includes('/505/jobs?')) {
                return JSON.stringify({
                    jobs: [{ name: 'breakpoint_ok', status: 'completed', conclusion: 'success' }],
                });
            }
            if (line.includes('workflows/release.yml/runs?event=workflow_dispatch')) {
                return JSON.stringify({
                    workflow_runs: dispatchedArgs
                        ? [{ id: 777, head_sha: sha, display_title: 'Next v' + expectedVersion, html_url: 'https://example/777' }]
                        : [],
                });
            }
            if (line.includes('workflows/release.yml/runs?per_page=100')) {
                return '90\tv' + version;
            }
            if (line.includes('workflows/release.yml/runs?per_page=20')) {
                return JSON.stringify({ workflow_runs: [] });
            }
            if (line.includes('/releases?per_page')) {
                return 'next-v0.1.636-nightly.20261220.1';
            }
            if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
                ciPolls++;
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 85,
                            head_branch: 'main',
                            head_sha: sha,
                            event: 'push',
                            status: ciPolls >= 2 ? 'completed' : 'in_progress',
                            conclusion: ciPolls >= 2 ? 'success' : null,
                            html_url: 'https://example/85',
                        },
                    ],
                });
            }
            if (line.includes('/85/jobs?')) {
                return 'success';
            }
            if (line.startsWith('gh workflow run release.yml')) {
                dispatchedArgs = args;
                return '';
            }
            if (line.includes('/777/jobs?')) {
                gatePolls++;
                return JSON.stringify({
                    jobs: [
                        {
                            name: 'Validate release target and credentials',
                            status: gatePolls >= 2 ? 'completed' : 'in_progress',
                            conclusion: gatePolls >= 2 ? 'success' : null,
                        },
                        ...(gatePolls >= 2
                            ? [
                                  {
                                      name: 'Reserve EVB Viewer Next tag',
                                      status: gatePolls >= 3 ? 'completed' : 'in_progress',
                                      conclusion: gatePolls >= 3 ? 'success' : null,
                                  },
                                  {
                                      name: 'EVB Viewer Next package (ubuntu-22.04, x64)',
                                      status: gatePolls >= 4 ? 'completed' : 'in_progress',
                                      conclusion: gatePolls >= 4 ? 'success' : null,
                                  },
                              ]
                            : []),
                        ...(gatePolls >= 4
                            ? [
                                  {
                                      name: 'Verify and publish EVB Viewer Next',
                                      status: gatePolls >= 5 ? 'completed' : 'in_progress',
                                      conclusion: gatePolls >= 5 ? 'success' : null,
                                  },
                              ]
                            : []),
                    ],
                });
            }
            throw new Error('Unexpected command: ' + line);
        };
        const stderrLines: string[] = [];
        let now = 0;
        const result = await waitAndDispatchNext({
            execute,
            date,
            pollIntervalMs: 5_000,
            nowFn: () => now,
            sleepFn: async (ms) => {
                now += ms;
            },
            stderr: { write: (chunk) => stderrLines.push(chunk) },
        });
        expect(breakpointDispatched).toBe(true);
        expect(dispatchedArgs).toEqual([
            'workflow',
            'run',
            'release.yml',
            '--ref',
            'main',
            '-f',
            'channel=nightly',
            '-f',
            'publish_next=true',
            '-f',
            'candidate_sha=' + sha,
            '-f',
            'version=' + expectedVersion,
        ]);
        expect(gatePolls).toBe(5);
        expect(result).toEqual({
            sha,
            version: expectedVersion,
            tag: 'next-v' + expectedVersion,
            ci: 85,
            breakpointRunId: 505,
            breakpointUrl: 'https://example/bp-505',
            reusedBreakpoint: false,
            dispatched: true,
            appMergesOk: true,
            freezeOver: true,
            releaseRunId: 777,
            releaseUrl: 'https://example/777',
            gateConclusion: 'success',
            tagReserved: true,
            publishConclusion: 'success',
            published: true,
        });
        const joinedStderr = stderrLines.join('');
        const appMergesIdx = joinedStderr.indexOf(
            'APP MERGES OK: next-v' +
                expectedVersion +
                ' validated and reserved on ' +
                sha +
                ' (release run 777); .github/ changes stay frozen until publish.',
        );
        const freezeOverIdx = joinedStderr.indexOf(
            'FREEZE OVER: next-v' + expectedVersion + ' published on ' + sha + ' (release run 777).',
        );
        expect(appMergesIdx).toBeGreaterThanOrEqual(0);
        expect(freezeOverIdx).toBeGreaterThan(appMergesIdx);
        expect(joinedStderr).toContain(
            'WARNING: Open PR(s) touching .github/ have auto-merge enabled (pause auto-merge so they cannot merge before publish): #2810 (https://github.com/evb0110/evb-viewer/pull/2810)',
        );
        expect(joinedStderr).not.toContain('#2812');
        expect(joinedStderr).not.toContain('#2813');

        // Verify findOpenGithubAutoMergePrs filters strictly to open .github/ PRs with auto-merge enabled.
        expect(
            findOpenGithubAutoMergePrs({
                runCommand: () =>
                    JSON.stringify([
                        {
                            number: 1,
                            url: 'https://example/1',
                            autoMergeRequest: { enabledAt: 'x' },
                            files: [{ path: '.github/actions/a' }],
                        },
                        { number: 2, url: 'https://example/2', autoMergeRequest: null, files: [{ path: '.github/workflows/ci.yml' }] },
                        { number: 3, url: 'https://example/3', autoMergeRequest: { enabledAt: 'x' }, files: [{ path: 'docs/x.md' }] },
                    ]),
            }),
        ).toEqual([{ number: 1, url: 'https://example/1' }]);

        // Also verify waitAndDispatchNext throws and never prints APP MERGES OK or FREEZE OVER if Reserve EVB Viewer Next tag fails.
        const failedReserveStderr: string[] = [];
        let failedReservePolls = 0;
        const failedReserveExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('/777/jobs?')) {
                failedReservePolls++;
                return JSON.stringify({
                    jobs: [
                        { name: 'Validate release target and credentials', status: 'completed', conclusion: 'success' },
                        {
                            name: 'Reserve EVB Viewer Next tag',
                            status: failedReservePolls >= 2 ? 'completed' : 'in_progress',
                            conclusion: failedReservePolls >= 2 ? 'failure' : null,
                        },
                    ],
                });
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        breakpointDispatched = false;
        ciPolls = 0;
        breakpointPolls = 0;
        await expect(
            waitAndDispatchNext({
                execute: failedReserveExecute,
                date,
                pollIntervalMs: 5_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                stderr: { write: (chunk) => failedReserveStderr.push(chunk) },
            }),
        ).rejects.toThrow(/tag reservation job concluded 'failure'/u);
        expect(failedReserveStderr.join('')).not.toContain('APP MERGES OK');
        expect(failedReserveStderr.join('')).not.toContain('FREEZE OVER');

        // Verify Phase 2 failure: if finalize_next fails (e.g. 403), APP MERGES OK printed after tag reserve, throws non-zero, NEVER prints FREEZE OVER.
        const failedPublishStderr: string[] = [];
        let failedPublishPolls = 0;
        const failedPublishExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('/777/jobs?')) {
                failedPublishPolls++;
                return JSON.stringify({
                    jobs: [
                        { name: 'Validate release target and credentials', status: 'completed', conclusion: 'success' },
                        { name: 'Reserve EVB Viewer Next tag', status: 'completed', conclusion: 'success' },
                        ...(failedPublishPolls >= 2
                            ? [{ name: 'Verify and publish EVB Viewer Next', status: 'completed', conclusion: 'failure' }]
                            : [{ name: 'Verify and publish EVB Viewer Next', status: 'in_progress', conclusion: null }]),
                    ],
                });
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        breakpointDispatched = false;
        ciPolls = 0;
        breakpointPolls = 0;
        await expect(
            waitAndDispatchNext({
                execute: failedPublishExecute,
                date,
                pollIntervalMs: 5_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                stderr: { write: (chunk) => failedPublishStderr.push(chunk) },
            }),
        ).rejects.toThrow(/publish job \(Verify and publish EVB Viewer Next\) concluded 'failure'/u);
        expect(failedPublishStderr.join('')).toContain('APP MERGES OK:');
        expect(failedPublishStderr.join('')).not.toContain('FREEZE OVER');

        // Verify early packaging-leg failure fails fast without printing FREEZE OVER.
        const failedPkgStderr: string[] = [];
        let failedPkgPolls = 0;
        const failedPkgExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('/777/jobs?')) {
                failedPkgPolls++;
                return JSON.stringify({
                    jobs: [
                        { name: 'Validate release target and credentials', status: 'completed', conclusion: 'success' },
                        { name: 'Reserve EVB Viewer Next tag', status: 'completed', conclusion: 'success' },
                        ...(failedPkgPolls >= 2
                            ? [{ name: 'EVB Viewer Next package (windows-2022, x64)', status: 'completed', conclusion: 'failure' }]
                            : [{ name: 'EVB Viewer Next package (windows-2022, x64)', status: 'in_progress', conclusion: null }]),
                    ],
                });
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        breakpointDispatched = false;
        ciPolls = 0;
        breakpointPolls = 0;
        await expect(
            waitAndDispatchNext({
                execute: failedPkgExecute,
                date,
                pollIntervalMs: 5_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                stderr: { write: (chunk) => failedPkgStderr.push(chunk) },
            }),
        ).rejects.toThrow(/EVB Viewer Next package \(windows-2022, x64\).*concluded 'failure'/u);
        expect(failedPkgStderr.join('')).toContain('APP MERGES OK:');
        expect(failedPkgStderr.join('')).not.toContain('FREEZE OVER');
    });

    it('blocks .github/ PR merges while any live Stable, Nightly, or Next release.yml run is active and ignores drills', () => {
        // Passes when no release is active, when only completed runs exist, or when only drill runs are active.
        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 10,
                        displayTitle: 'Next v0.1.637-nightly.20261221.5',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'completed',
                        conclusion: 'success',
                        url: 'https://example/10',
                    },
                    {
                        databaseId: 11,
                        displayTitle: 'Next drill 0.1.637',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'in_progress',
                        conclusion: null,
                        url: 'https://example/11',
                    },
                    {
                        databaseId: 12,
                        displayTitle: 'Nightly drill v0.1.637-nightly.20261221.1',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'queued',
                        conclusion: null,
                        url: 'https://example/12',
                    },
                ],
            }),
        ).not.toThrow();

        // Fails with actionable message when a live Next release run on main is active.
        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 13,
                        displayTitle: 'Next v0.1.637-nightly.20261221.6',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'in_progress',
                        conclusion: null,
                        url: 'https://example/13',
                    },
                ],
            }),
        ).toThrow(/Active live release in flight.*Next v0\.1\.637-nightly\.20261221\.6.*\.github\/ changes stay frozen/u);

        // Fails when a live Stable tag push or Electron Nightly release run is active.
        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 14,
                        displayTitle: 'Release v0.1.637',
                        event: 'push',
                        headBranch: 'v0.1.637',
                        status: 'in_progress',
                        conclusion: null,
                        url: 'https://example/14',
                    },
                ],
            }),
        ).toThrow(/Active live release in flight.*Release v0\.1\.637/u);

        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 15,
                        displayTitle: 'Nightly v0.1.637-nightly.20261221.1',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'queued',
                        conclusion: null,
                        url: 'https://example/15',
                    },
                ],
            }),
        ).toThrow(/Active live release in flight.*Nightly v0\.1\.637-nightly\.20261221\.1/u);
    });

    it('reuses a green exact-SHA platform-breakpoint run and aborts release dispatch if breakpoint fails', async () => {
        let releaseDispatched = false;
        const failExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.startsWith('git show ' + sha + ':scripts/ci/lanes.ts')) {
                return "export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';\n";
            }
            if (line.startsWith('git rev-parse --verify')) {
                return 'b'.repeat(40);
            }
            if (line.startsWith('git rev-parse')) {
                return sha;
            }
            if (line.startsWith('git diff --numstat')) {
                return '1\t0\tdesktop/src/main.rs';
            }
            if (line.startsWith('git fetch') || line.startsWith('git merge-base')) {
                return '';
            }
            if (line.startsWith('gh run list --workflow release.yml')) {
                return '[]';
            }
            if (line.startsWith('gh pr list --state open --base main')) {
                return JSON.stringify([
                    {
                        number: 2810,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2810',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2812,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2812',
                        autoMergeRequest: null,
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2813,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2813',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: 'desktop/src/main.rs' }],
                    },
                ]);
            }
            if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
                return JSON.stringify({
                    workflow_runs: [
                        { id: 85, head_branch: 'main', head_sha: sha, event: 'push', status: 'completed', conclusion: 'success' },
                    ],
                });
            }
            if (line.includes('/85/jobs?')) {
                return 'success';
            }
            if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=' + sha)) {
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 606,
                            head_branch: 'main',
                            head_sha: sha,
                            status: 'completed',
                            conclusion: 'failure',
                            html_url: 'https://example/bp-606',
                        },
                    ],
                });
            }
            if (line.startsWith('gh workflow run platform-breakpoint.yml')) {
                return '';
            }
            if (line.startsWith('gh workflow run release.yml')) {
                releaseDispatched = true;
                return '';
            }
            throw new Error('Unexpected command: ' + line);
        };
        let polls = 0;
        const failingDispatchExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=' + sha)) {
                polls++;
                return JSON.stringify({
                    workflow_runs:
                        polls === 1
                            ? []
                            : [
                                  {
                                      id: 607,
                                      head_branch: 'main',
                                      head_sha: sha,
                                      status: 'completed',
                                      conclusion: 'failure',
                                      html_url: 'https://example/bp-607',
                                  },
                              ],
                });
            }
            return failExecute(command, args);
        };
        await expect(
            waitAndDispatchNext({
                execute: failingDispatchExecute,
                date,
                pollIntervalMs: 1000,
                sleepFn: async () => undefined,
                stderr: { write: () => true },
            }),
        ).rejects.toThrow(/Platform breakpoint run 607.*concluded 'failure'/u);
        expect(releaseDispatched).toBe(false);
    });

    it('refuses to dispatch if origin/main moves while waiting for CI', async () => {
        let revParseCalls = 0;
        let dispatched = false;
        const movedSha = 'c'.repeat(40);
        const execute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.startsWith('git rev-parse --verify')) {
                return 'b'.repeat(40);
            }
            if (line.startsWith('git rev-parse origin/main')) {
                revParseCalls++;
                return revParseCalls === 1 ? sha : movedSha;
            }
            if (line.startsWith('git diff --numstat')) {
                return '1\t0\tdesktop/src/main.rs';
            }
            if (line.startsWith('git fetch')) {
                return '';
            }
            if (line.startsWith('gh run list --workflow release.yml')) {
                return '[]';
            }
            if (line.startsWith('gh pr list --state open --base main')) {
                return JSON.stringify([
                    {
                        number: 2810,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2810',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2812,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2812',
                        autoMergeRequest: null,
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2813,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2813',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: 'desktop/src/main.rs' }],
                    },
                ]);
            }
            if (line.includes('workflows/release.yml/runs?per_page=20')) {
                return JSON.stringify({ workflow_runs: [] });
            }
            if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
                return JSON.stringify({
                    workflow_runs: [
                        { id: 85, head_branch: 'main', head_sha: sha, event: 'push', status: 'completed', conclusion: 'success' },
                    ],
                });
            }
            if (line.includes('/85/jobs?')) {
                return 'success';
            }
            if (line.startsWith('gh workflow run')) {
                dispatched = true;
                return '';
            }
            throw new Error('Unexpected command: ' + line);
        };
        await expect(
            waitAndDispatchNext({
                execute,
                date,
                sleepFn: async () => {},
                stderr: { write: () => {} },
            }),
        ).rejects.toThrow(/origin\/main moved/u);
        expect(dispatched).toBe(false);
    });
});
