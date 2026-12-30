import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';
import { cast } from '@tests/helpers/cast';
import { assertNoReleaseInFlight } from '@scripts/release/cut-release.mjs';
import { assertNightlyAncestry } from '@scripts/release/nightly-releases.mjs';
import { ensureGithubReleaseAssets } from '@scripts/release/ensure-github-release-assets.mjs';

const sha = 'a'.repeat(40);
const nightlyTag = 'v0.1.605-nightly.20261215.1';
const stableTag = 'v0.1.604';
describe('releases against published Nightlies', () => {
    it('isolates Nightly and Stable locks while blocking Nightly cuts during a live Stable', () => {
        const nightly = { displayTitle: 'Native Nightly ' + nightlyTag, status: 'in_progress', url: 'https://ci/nightly' };
        const stable = { displayTitle: 'Release ' + stableTag, status: 'in_progress', url: 'https://ci/stable' };
        const drill = { displayTitle: 'Release drill ' + stableTag, status: 'in_progress', url: 'https://ci/drill' };
        expect(() => assertNoReleaseInFlight({ runCommand: () => JSON.stringify([nightly]), channel: 'stable' })).not.toThrow();
        expect(() => assertNoReleaseInFlight({ runCommand: () => JSON.stringify([stable]), channel: 'stable' })).toThrow('active run');
        expect(() => assertNoReleaseInFlight({ runCommand: () => JSON.stringify([drill]), channel: 'stable' })).toThrow('active run');
        expect(() => assertNoReleaseInFlight({ runCommand: () => JSON.stringify([drill]), channel: 'nightly' })).not.toThrow();
        expect(() => assertNoReleaseInFlight({ runCommand: () => JSON.stringify([nightly]), channel: 'nightly' })).toThrow('active run');
        expect(() => assertNoReleaseInFlight({ runCommand: () => JSON.stringify([stable]), channel: 'nightly' })).toThrow('active run');
    });
    it('refuses a Stable candidate that does not include the published Nightly of its version', () => {
        const runCommand = (cmd: string, args: string[]) => {
            if (args[0] === 'merge-base') {
                throw new Error('not an ancestor');
            }
            return cmd === 'gh' ? JSON.stringify({ tag: nightlyTag, id: 42, draft: false, prerelease: true }) : nightlyTag;
        };
        expect(() => assertNightlyAncestry('0.1.605', sha, runCommand)).toThrow('does not include');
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
                    INPUT_CANDIDATE_SHA: '1'.repeat(40),
                    INPUT_VERSION: nightlyTag.slice(1),
                    NIGHTLY_READY: 'true',
                    NATIVE_NIGHTLY: 'true',
                    PLATFORMS: 'mac',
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
                env: { TAG: stableTag },
            });
            expect(result.status, result.stderr).toBe(0);
            expect(result.stdout).not.toContain('--prerelease');
        }
        expect(workflow.on.push.tags).toEqual(['v*', '!v*-*']);
        expect(workflow.concurrency).toEqual({
            group: "release-${{ github.repository }}${{ inputs.channel == 'nightly' && '-nightly' || '' }}",
            'cancel-in-progress': false,
        });
        expect(workflow.jobs.deploy_web_nightly).toBeUndefined();
        expect(workflow.jobs.finalize?.steps.some((item) => item.run?.includes('retention-apply'))).toBe(false);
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
    it('fails closed for missing S3 keys', () => {
        for (const [job, name] of [
            ['gate', 'Validate mirror credentials'],
            ['finalize', 'mirror_stage_start'],
            ['finalize', 'mirror_stage'],
            ['finalize', 'Verify public release and updater mirror'],
        ] as const) {
            expect(step(job, name).env?.MIRROR_S3_SECRET_KEY).toBe('${{ secrets.MIRROR_S3_SECRET_KEY }}');
        }
    });
});
