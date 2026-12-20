import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { parse as parseYaml } from 'yaml';
import { cast } from '@tests/helpers/cast';
import { assertNightlyCandidate, main, nextSequence, planNightly } from '@scripts/release/cut-nightly.mjs';
import { assertNoReleaseInFlight, parseCutReleaseArgs, planFromNightly } from '@scripts/release/cut-release.mjs';
import { assertNightlyAncestry } from '@scripts/release/nightly-releases.mjs';
import { ensureGithubReleaseAssets } from '@scripts/release/ensure-github-release-assets.mjs';

const date = new Date('2026-12-15T23:59:58.000Z');
const sha = 'a'.repeat(40);
const stableSha = 'b'.repeat(40);
const nightlyTag = 'v0.1.605-nightly.20261215.1';
const stableTag = 'v0.1.604';
const release = (tag: string, id = 42, draft = false) => ({
    tag,
    id,
    draft,
    prerelease: true,
    immutable: false,
    author: 'github-actions[bot]',
    created: '2026-12-10T00:00:00Z',
});

function repository({
    stable = stableTag,
    nightly = nightlyTag,
    publishedSha = sha,
    stableCommit = stableSha,
    green = true,
    drafts = [] as string[],
    additionalPublished = [] as string[],
    attempts = [] as string[],
    mainSha = sha,
    onMain = [] as string[],
    latestStable = '',
    refs = [] as string[],
    diverged = false,
    active = '',
    publishedRunSha = '',
    publishedMirror = true,
    completedRunTitle = '',
    completedRunEvent = 'workflow_dispatch',
    completedRunBranch = 'main',
} = {}) {
    const commands: string[][] = [];
    const runCommand = (cmd: string, args: string[]) => {
        commands.push([cmd, ...args]);
        const spec = args.join(' ');
        if (cmd === 'git') {
            if (args[0] === 'fetch') {
                return '';
            }
            if (args[0] === 'ls-remote') {
                return [nightly, ...additionalPublished, ...refs]
                    .filter(Boolean)
                    .map((tag) => publishedSha + '\trefs/tags/' + tag)
                    .join('\n');
            }
            if (args[0] === 'tag') {
                return [stable, nightly].filter(Boolean).join('\n');
            }
            if (args[0] === 'rev-parse') {
                if (args[1] === 'origin/main') {
                    return mainSha;
                }
                if (args[1]?.includes(stable)) {
                    return stableCommit;
                }
                if ([nightly, ...additionalPublished].some((tag) => tag && args[1]?.includes(tag))) {
                    return publishedSha;
                }
            }
            if (args[0] === 'merge-base') {
                if (args[3] === 'origin/main' && args[2] !== mainSha && !onMain.includes(args[2] ?? '')) {
                    throw new Error('not an ancestor');
                }
                if (diverged && args[2] === publishedSha) {
                    throw new Error('not an ancestor');
                }
                return '';
            }
        }
        if (cmd === 'gh') {
            if (args[0] === 'run') {
                return JSON.stringify(
                    active
                        ? [{ displayTitle: active, status: 'in_progress', url: 'https://ci/job' }]
                        : [
                              {
                                  displayTitle: completedRunTitle || 'Nightly ' + nightly,
                                  event: completedRunEvent,
                                  headBranch: completedRunBranch,
                                  databaseId: 101,
                                  headSha: publishedRunSha || publishedSha,
                                  conclusion: 'success',
                                  status: 'completed',
                                  url: 'https://ci/previous',
                              },
                          ],
                );
            }
            if (spec.includes('release.yml/runs?')) {
                return attempts.map((tag, index) => String(120 + index) + '\t' + tag).join('\n');
            }
            if (spec.includes('releases/latest')) {
                return latestStable || stable;
            }
            if (spec.includes('releases?') && args.includes('--paginate')) {
                return [
                    ...(nightly ? [release(nightly)] : []),
                    ...additionalPublished.map((tag, index) => release(tag, 200 + index)),
                    ...drafts.map((tag, index) => release(tag, 100 + index, true)),
                ]
                    .map((item) => JSON.stringify(item))
                    .join('\n');
            }
            if (spec.includes('releases?')) {
                return stable;
            }
            if (spec.includes('ci.yml/runs')) {
                return JSON.stringify({
                    workflow_runs: [
                        { id: 123, head_branch: 'main', head_sha: sha, event: 'push', conclusion: 'success', html_url: 'https://ci/exact' },
                    ],
                });
            }
            if (spec.includes('/101/jobs?')) {
                return publishedMirror ? 'success' : 'failure';
            }
            if (spec.includes('/jobs?')) {
                return green ? 'success' : 'failure';
            }
            if (args[0] === 'workflow') {
                return 'https://ci/dispatch';
            }
        }
        throw new Error('Unexpected command ' + cmd + ' ' + spec);
    };
    return { runCommand, commands };
}

afterEach(() => {
    vi.unstubAllEnvs();
    vi.restoreAllMocks();
});

describe('nightly release planning', () => {
    it('reserves all attempts across dates for the upcoming Stable patch and never recycles a slot', () => {
        vi.stubEnv('NUXT_RELEASE_WITHDRAWN_TAGS', 'v0.1.605-nightly.20261214.5, v0.1.604-nightly.20261214.9');
        const { runCommand } = repository({
            drafts: ['v0.1.605-nightly.20261214.4'],
            refs: ['v0.1.605-nightly.20261213.3'],
            attempts: ['v0.1.605-nightly.20261215.6'],
        });
        expect(planNightly({ date, runCommand })).toMatchObject({
            candidateSha: sha,
            tag: 'v0.1.605-nightly.20261215.7',
            candidateCiRunId: 123,
        });
        expect(nextSequence('0.1.605', ['v0.1.604-nightly.20261215.9', 'v0.1.605-nightly.20261213.3'])).toBe(4);
        expect(() => nextSequence('0.1.605', ['v0.1.605-nightly.20261214.9'])).toThrow('exhausted');
        expect(() => assertNightlyCandidate(sha, '0.1.605-nightly.20261216.6', runCommand)).toThrow('sequence');
    });
    it('counts the original failed release but not its own immutable retry', () => {
        const next = '0.1.605-nightly.20261216.2';
        const { runCommand } = repository({ attempts: ['v' + next] });
        expect(() => assertNightlyCandidate(sha, next, runCommand)).toThrow('reserved');
        vi.stubEnv('GITHUB_RUN_ID', '120');
        expect(assertNightlyCandidate(sha, next, runCommand)).toBe(nightlyTag);
        expect(() => assertNightlyCandidate('e'.repeat(40), next, runCommand)).toThrow('origin/main');
    });
    it('keeps a slot for the earliest of two dispatches naming the same tag', () => {
        const next = '0.1.605-nightly.20261216.2';
        const { runCommand } = repository({ attempts: ['v' + next] });
        vi.stubEnv('GITHUB_RUN_ID', '119');
        expect(assertNightlyCandidate(sha, next, runCommand)).toBe(nightlyTag);
        vi.stubEnv('GITHUB_RUN_ID', '121');
        expect(() => assertNightlyCandidate(sha, next, runCommand)).toThrow('reserved');
    });
    it('requires a public Stable frontier, not merely a current branch or an unpromoted tag', () => {
        expect(() => planNightly({ date, ...repository({ latestStable: 'v0.1.603' }) })).toThrow('pending');
        expect(() => planNightly({ date, ...repository({ mainSha: 'e'.repeat(40) }) })).toThrow('gates_ok');
        expect(() => assertNightlyCandidate(sha, '0.1.605-nightly.20261216.2', repository({ mainSha: 'e'.repeat(40) }).runCommand)).toThrow(
            'origin/main',
        );
        // A merge during the build moves main past the candidate without invalidating it.
        expect(
            assertNightlyCandidate(sha, '0.1.605-nightly.20261216.2', repository({ mainSha: 'e'.repeat(40), onMain: [sha] }).runCommand),
        ).toBe(nightlyTag);
    });
    it('skips only a verified same-commit Nightly and resets slots once Stable overtakes it', () => {
        expect(planNightly({ date, ifChanged: true, ...repository() })).toMatchObject({ skip: true });
        expect(planNightly({ date, ifChanged: true, ...repository({ publishedMirror: false }) })).toMatchObject({ skip: false });
        expect(planNightly({ date, ifChanged: true, ...repository({ stable: 'v0.1.605', stableCommit: sha }) })).toMatchObject({
            skip: false,
            tag: 'v0.1.606-nightly.20261215.1',
        });
    });
    it('replaces a withdrawn newest pointer rather than skipping an older publication at the same SHA', () => {
        const withdrawn = 'v0.1.605-nightly.20261215.2';
        vi.stubEnv('NUXT_RELEASE_WITHDRAWN_TAGS', withdrawn);
        const repo = repository({ additionalPublished: [withdrawn] });
        expect(planNightly({ date, ifChanged: true, ...repo })).toMatchObject({
            skip: false,
            candidateSha: sha,
            tag: 'v0.1.605-nightly.20261215.3',
        });
        expect(() => planFromNightly(repo.runCommand)).toThrow('withdrawn');
        expect(() => assertNightlyCandidate(sha, withdrawn.slice(1), repo.runCommand)).toThrow('withdrawn');
    });
    it('serializes both channels for their shared installer identity', () => {
        const nightly = repository({ active: 'Nightly ' + nightlyTag });
        expect(() => assertNoReleaseInFlight(nightly)).toThrow('active run');
        expect(() => planNightly(nightly)).toThrow('active run');
        expect(() => planNightly(repository({ active: 'Release ' + stableTag }))).toThrow('active run');
    });
    it('rechecks exact-SHA CI, calendar, stale bases, reservations and ancestry under the publish lock', () => {
        const { runCommand } = repository();
        expect(assertNightlyCandidate(sha, '0.1.605-nightly.20261215.2', runCommand)).toBe(nightlyTag);
        expect(assertNightlyCandidate(sha, '0.1.605-nightly.20261216.2', runCommand)).toBe(nightlyTag);
        expect(() => assertNightlyCandidate(sha, '0.1.605-nightly.20261216.1', runCommand)).toThrow('sequence');
        expect(() => assertNightlyCandidate(sha, '0.1.605-nightly.20260230.2', runCommand)).toThrow('Invalid nightly');
        expect(() => assertNightlyCandidate(sha, '0.1.605-nightly.20261215.3', runCommand)).toThrow('sequence');
        expect(() => assertNightlyCandidate(sha, nightlyTag.slice(1), repository({ stable: 'v0.1.605' }).runCommand)).toThrow('stale');
        expect(() => assertNightlyCandidate(sha, nightlyTag.slice(1), repository({ green: false }).runCommand)).toThrow('gates_ok');
        expect(() => assertNightlyCandidate(sha, nightlyTag.slice(1), repository({ publishedSha: 'c'.repeat(40) }).runCommand)).toThrow(
            'reserved',
        );
        expect(() =>
            assertNightlyAncestry('0.1.605', sha, repository({ diverged: true, publishedSha: 'c'.repeat(40) }).runCommand),
        ).toThrow('does not include');
        const ahead = repository({ refs: ['v0.1.605-nightly.20261218.2'] });
        expect(() => planNightly({ date, ...ahead })).toThrow('chronological order');
        const duplicate = repository({ refs: ['v0.1.605-nightly.20261214.1'] });
        expect(() => planNightly({ date, ...duplicate })).toThrow('reuse');
        expect(() => planNightly({ date, ...repository({ attempts: ['v0.1.605-nightly.20261215.9'] }) })).toThrow('exhausted');
    });
    it('promotes precisely the latest green, non-withdrawn nightly and accepts no arbitrary promotion ref', () => {
        expect(parseCutReleaseArgs(['--from-nightly'])).toMatchObject({ level: 'patch', fromNightly: true });
        expect(() => parseCutReleaseArgs(['--from-nightly', nightlyTag])).toThrow('Usage');
        expect(planFromNightly(repository().runCommand)).toMatchObject({
            candidateSha: sha,
            tag: 'v0.1.605',
            nightlySourceTag: nightlyTag,
            nightlyReleaseRunId: 101,
            nightlyReleaseRunUrl: 'https://ci/previous',
        });
        for (const partial of [
            { publishedRunSha: 'e'.repeat(40) },
            { publishedMirror: false },
            { completedRunTitle: 'Nightly drill ' + nightlyTag },
            { completedRunEvent: 'push' },
            { completedRunBranch: 'other' },
        ]) {
            expect(() => planFromNightly(repository(partial).runCommand)).toThrow('no completed mirror release');
        }
        expect(() => planFromNightly(repository({ green: false }).runCommand)).toThrow('gates_ok');
        vi.stubEnv('NUXT_RELEASE_WITHDRAWN_TAGS', nightlyTag);
        expect(() => planFromNightly(repository().runCommand)).toThrow('withdrawn');
    });
    it('preflights without dispatch and binds the drill to the selected main SHA', () => {
        const { commands, runCommand } = repository({ nightly: '' });
        vi.spyOn(process.stdout, 'write').mockReturnValue(true);
        main(['--', '--preflight'], runCommand);
        expect(commands.some((cmd) => cmd.includes('workflow'))).toBe(false);
        main(['--dry-run'], runCommand);
        expect(commands.at(-1)).toEqual([
            'gh',
            'workflow',
            'run',
            'release.yml',
            '--ref',
            'main',
            '-f',
            'channel=nightly',
            '-f',
            'candidate_sha=' + sha,
            '-f',
            expect.stringMatching(/^version=0\.1\.605-nightly\.[0-9]{8}\.1$/u),
            '-f',
            'dry_run=true',
            '-f',
            'android=true',
        ]);
    });
    it('accepts immutable uploads only under the explicit channel and drill grammar', async () => {
        const options = { repo: 'owner/repo', assetPaths: ['missing-test-asset'] };
        await expect(ensureGithubReleaseAssets({ ...options, channel: 'stable', tag: nightlyTag })).rejects.toThrow('Usage');
        await expect(ensureGithubReleaseAssets({ ...options, channel: 'nightly', tag: nightlyTag })).rejects.toThrow('missing locally');
        await expect(
            ensureGithubReleaseAssets({ ...options, channel: 'nightly', tag: 'v0.0.0-nightly.drill.7', drill: true }),
        ).rejects.toThrow('missing locally');
    });
});

interface IStep {
    name?: string;
    id?: string;
    run?: string;
    env?: Record<string, string>;
    with?: Record<string, string>;
}
interface IJob {
    steps: IStep[];
    env?: Record<string, string>;
    environment?: string;
    outputs?: Record<string, string>;
    concurrency?: { group: string };
    if?: string;
}
const workflow = cast<{
    concurrency: { group: string; 'cancel-in-progress': boolean };
    jobs: Record<string, IJob>;
    on: { push: { tags: string[] } };
}>(parseYaml(readFileSync('.github/workflows/release.yml', 'utf8')));
function step(job: string, name: string) {
    const result = workflow.jobs[job]?.steps.find((item) => item.name === name || item.id === name);
    if (!result) {
        throw new Error('Missing step ' + name);
    }
    return result;
}

describe('release workflow channel boundaries', () => {
    it('requires Windows signing when enrolled and allows unsigned Windows when unconfigured', () => {
        const signing = step('gate', 'Validate signing credentials');
        const invoke = (
            channel: 'stable' | 'nightly',
            key: string,
            password: string,
            team = 'ABCDEFGHIJ',
            publisher = key || password ? 'Fixture Windows Publisher' : '',
        ) =>
            spawnSync('bash', ['-c', signing.run ?? ''], {
                encoding: 'utf8',
                env: {
                    EVB_RELEASE_CHANNEL: channel,
                    EVB_WINDOWS_UPDATER_PUBLISHER: publisher,
                    WIN_CSC_LINK: key,
                    WIN_CSC_KEY_PASSWORD: password,
                    MAC_EXPECT_DEVELOPER_TEAM_ID: team,
                    CSC_LINK: 'fixture',
                    CSC_KEY_PASSWORD: 'fixture',
                    APPLE_API_KEY: 'fixture',
                    APPLE_API_KEY_ID: 'fixture',
                    APPLE_API_ISSUER: 'fixture',
                    SENTRY_AUTH_TOKEN: 'fixture',
                    SENTRY_ORG: 'fixture',
                    SENTRY_DESKTOP_PROJECT: 'fixture',
                    SENTRY_DESKTOP_DSN: 'fixture',
                },
            });
        expect(invoke('stable', '', '').status).toBe(0);
        expect(invoke('stable', 'fixture', '').status).toBe(1);
        expect(invoke('nightly', '', '').status).toBe(0);
        expect(invoke('nightly', '', '', 'ABCDEFGHIJ', 'Fixture Windows Publisher').stdout).toContain('requires Authenticode');
        expect(invoke('nightly', '', 'fixture').status).toBe(1);
        expect(invoke('nightly', 'fixture', 'fixture', 'ABCDEFGHIJ', '').stdout).toContain('repository pin');
        expect(invoke('nightly', 'fixture', 'fixture').status).toBe(0);
        expect(invoke('nightly', 'fixture', 'fixture', '').stdout).toContain('TeamIdentifier');
        expect(step('package', 'Configure Windows signing').run).toContain('Refusing an unsigned enrolled Windows installer.');
        expect(step('package', 'Verify Windows signature').run).toContain('$env:EVB_WINDOWS_UPDATER_PUBLISHER');
    });
    it.skipIf(process.platform === 'win32')('binds the same Stable witness before publication and after both Nightly modes', () => {
        const witness = step('finalize', 'stable_witness');
        const cleanup = step('finalize', 'Verify stable channel is untouched and clean up isolated drills');
        const all = workflow.jobs.finalize?.steps ?? [];
        expect(all.indexOf(witness)).toBeLessThan(all.indexOf(step('finalize', 'Create release tag for the verified candidate')));
        expect(witness.env?.AWS_SECRET_ACCESS_KEY).toContain('NIGHTLY_MIRROR_S3_SECRET_KEY');
        const runDir = mkdtempSync(join(tmpdir(), 'evb-channel-witness-'));
        try {
            const invoke = (script: string, pointer: string, latest: string) =>
                spawnSync(
                    'bash',
                    [
                        '-c',
                        [
                            'gh() { printf "%s\\n" "$FIXTURE_LATEST"; }',
                            'aws() { if [ -z "$FIXTURE_POINTER" ]; then echo NoSuchKey >&2; return 1; fi; printf "%s" "$FIXTURE_POINTER" > "${!#}"; }',
                            script.replaceAll(/\$\{\{ steps\.\w+\.outcome \}\}/gu, 'success'),
                        ].join('\n'),
                    ],
                    {
                        encoding: 'utf8',
                        env: {
                            PATH: process.env.PATH ?? '',
                            EVB_RELEASE_CHANNEL: 'nightly',
                            GITHUB_REPOSITORY: 'fixture/repo',
                            RUNNER_TEMP: runDir,
                            MIRROR_S3_ENDPOINT: 'https://example.invalid',
                            MIRROR_S3_BUCKET: 'fixture',
                            FIXTURE_POINTER: pointer,
                            FIXTURE_LATEST: latest,
                            DRILL: 'false',
                        },
                    },
                );
            const pointer = (tag: string) => JSON.stringify({ schemaVersion: 1, release: { tag }, assets: [{ name: 'installer' }] });
            const before = witness.run ?? '';
            const after = cleanup.run ?? '';
            expect(invoke(before, '', stableTag).status).toBe(1);
            expect(invoke(before, pointer(nightlyTag), nightlyTag).status).toBe(1);
            expect(invoke(before, pointer(stableTag), 'v0.1.605').status).toBe(1);
            expect(invoke(before, pointer(stableTag), stableTag).status).toBe(0);
            expect(invoke(after, pointer(stableTag), stableTag).status).toBe(0);
            expect(invoke(after, pointer(stableTag), 'v0.1.605').status).toBe(1);
            expect(invoke(after, pointer(stableTag) + ' ', stableTag).status).toBe(1);
            expect(invoke(after, '', stableTag).status).toBe(1);
        } finally {
            rmSync(runDir, { recursive: true, force: true });
        }
    });
    it('rejects branch, unprotected, tag recovery and not-yet-enabled nightly publication before any credentials are used', () => {
        for (const overrides of [
            { REF: 'refs/heads/feature' },
            { GITHUB_REF_PROTECTED: 'false' },
            { INPUT_TAG: stableTag },
            { NIGHTLY_READY: 'false' },
        ]) {
            const result = spawnSync('bash', ['-c', step('gate', 'resolve').run ?? ''], {
                encoding: 'utf8',
                env: {
                    EVB_RELEASE_CHANNEL: 'nightly',
                    GITHUB_EVENT_NAME: 'workflow_dispatch',
                    REF: 'refs/heads/main',
                    GITHUB_REF_PROTECTED: 'true',
                    INPUT_TAG: '',
                    NIGHTLY_READY: 'true',
                    NIGHTLY_DESKTOP: step('gate', 'resolve').env?.NIGHTLY_DESKTOP,
                    DRY_RUN: 'false',
                    ...overrides,
                },
            });
            expect(result.status).toBe(1);
            expect(result.stdout).toContain('::error::Nightly');
        }
    });
    it('rejects prerelease pushes, noncanonical tags, and branch drills even for stable', () => {
        for (const ref of ['refs/tags/' + nightlyTag, 'refs/tags/v01.0.123', 'refs/heads/other']) {
            const result = spawnSync('bash', ['-c', step('gate', 'resolve').run ?? ''], {
                encoding: 'utf8',
                env: {
                    EVB_RELEASE_CHANNEL: 'stable',
                    GITHUB_EVENT_NAME: ref.startsWith('refs/tags/') ? 'push' : 'workflow_dispatch',
                    REF: ref,
                    GITHUB_REF_PROTECTED: 'true',
                    INPUT_TAG: '',
                    INPUT_CANDIDATE_SHA: '',
                    INPUT_VERSION: '',
                    DRY_RUN: ref.startsWith('refs/tags/') ? 'false' : 'true',
                },
            });
            expect(result.status).toBe(1);
            expect(result.stdout).toContain('::error::Stable');
        }
    });
    it('keeps prereleases invisible to GitHub latest and stable tag pushes', () => {
        const draft = step('finalize', 'Create or reuse draft release');
        const promote = step('finalize', 'promote');
        for (const target of [draft, promote]) {
            const result = spawnSync('bash', ['-c', 'gh() { if [[ "$2" == view ]]; then return 1; fi; echo "$*"; }\n' + target.run], {
                encoding: 'utf8',
                env: { TAG: nightlyTag, EVB_RELEASE_CHANNEL: 'nightly', DRILL: 'false', PREVIOUS_TAG: stableTag },
            });
            expect(result.status, result.stderr).toBe(0);
            expect(result.stdout).toContain('--prerelease');
            expect(result.stdout).toContain('--latest=false');
            if (target === draft) {
                expect(result.stdout).toContain('--notes-start-tag ' + stableTag);
            }
        }
        expect(workflow.on.push.tags).toEqual(['v*', '!v*-*']);
        expect(workflow.concurrency).toEqual({ group: 'release-${{ github.repository }}', 'cancel-in-progress': false });
        expect(workflow.jobs.deploy_web_nightly).toBeUndefined();
        expect(workflow.jobs.finalize?.steps.some((item) => item.run?.includes('retention-apply'))).toBe(false);
    });
    it('isolates the Nightly drill and cleanup below the Nightly-only storage prefix', () => {
        expect(workflow.jobs.finalize?.env?.MIRROR_DRILL_ROOT).toBe(
            "${{ needs.gate.outputs.channel == 'nightly' && format('evb-viewer/nightly/drill/{0}/', github.run_id) || format('evb-viewer/drill/{0}/', github.run_id) }}",
        );
        const cleanup = step('finalize', 'Verify stable channel is untouched and clean up isolated drills');
        expect(cleanup.env?.MIRROR_CLEANUP_PREFIX).toBe('${{ env.MIRROR_DRILL_ROOT }}');
        for (const task of [step('finalize', 'mirror_stage_start'), step('finalize', 'mirror_stage'), cleanup]) {
            expect(task.env?.MIRROR_RELEASE_PREFIX).toContain("format('{0}releases/', env.MIRROR_DRILL_ROOT)");
            expect(task.env?.MIRROR_CHANNEL_KEY).toContain(
                "format('{0}channels/{1}.json', env.MIRROR_DRILL_ROOT, needs.gate.outputs.channel)",
            );
        }
    });
    it('pins every dependent shared archive to the actual upload, including retries', () => {
        expect(workflow.jobs.prepare_shared?.outputs?.artifact_id).toBe('${{ steps.upload_shared.outputs.artifact-id }}');
        for (const [job, name] of [
            ['package_android', 'Download canonical shared build'],
            ['finalize', 'Download shared Store inputs'],
        ] as const) {
            expect(step(job, name).with?.['artifact-ids']).toBe('${{ needs.prepare_shared.outputs.artifact_id }}');
            expect(step(job, name).with?.name).toBeUndefined();
        }
        expect(step('finalize', 'Download package matrix').with?.['artifact-ids']).toContain('needs.package_android.outputs.artifact_id');
        expect(step('finalize', 'Download the verified Android CAS blobs').with?.['artifact-ids']).toContain(
            'needs.package_android.outputs.cas_id',
        );
    });
    it('fails closed for missing dedicated S3 keys', () => {
        for (const [job, name] of [
            ['gate', 'Validate mirror credentials'],
            ['finalize', 'mirror_stage_start'],
            ['finalize', 'mirror_stage'],
            ['finalize', 'Verify public release and updater mirror'],
        ] as const) {
            expect(step(job, name).env?.MIRROR_S3_SECRET_KEY).toBe(
                "${{ secrets[inputs.channel == 'nightly' && 'NIGHTLY_MIRROR_S3_SECRET_KEY' || 'MIRROR_S3_SECRET_KEY'] }}",
            );
        }
    });
});
