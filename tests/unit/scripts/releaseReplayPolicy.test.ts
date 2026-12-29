import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { parse as parseYaml } from 'yaml';
import { describe, expect, it } from 'vitest';
import { cast } from '@tests/helpers/cast';

interface IStep {
    id?: string;
    name: string;
    if?: string;
    run?: string;
}
const { jobs } = cast<{ jobs: Record<string, { steps: IStep[] }> }>(parseYaml(readFileSync('.github/workflows/release.yml', 'utf8')));
function step(jobName: string, stepName: string) {
    const found = jobs[jobName]?.steps.find(({ name }) => name === stepName);
    if (!found) {
        throw new Error('Missing workflow step: ' + stepName);
    }
    return found;
}
const channel = 'v0.1.606-nightly.20261215.2';
const newer = 'v0.1.606-nightly.20261215.10';
const env = { PATH: process.env.PATH ?? '' };

describe.skipIf(process.platform === 'win32')('release continuation', () => {
    it('binds Nightly dispatch and drill to the exact same current main and workflow head', () => {
        const gate = step('gate', 'Resolve and validate tag');
        const d = mkdtempSync(join(tmpdir(), 'evb-release-main-'));
        try {
            const output = join(d, 'output');
            const sha = 'ab'.repeat(20);
            const other = 'cd'.repeat(20);
            const checked = (overrides: Record<string, string> = {}) =>
                spawnSync(
                    'bash',
                    [
                        '-c',
                        'git() { case "$1" in fetch|cat-file|merge-base) return 0;; rev-parse) printf "%s\\n" "$MAIN_SHA";; *) return 2;; esac; }; node() { return 0; }; ' +
                            gate.run,
                    ],
                    {
                        encoding: 'utf8',
                        env: {
                            ...env,
                            DRY_RUN: 'false',
                            EVB_RELEASE_CHANNEL: 'nightly',
                            GITHUB_EVENT_NAME: 'workflow_dispatch',
                            GITHUB_REF: 'refs/heads/main',
                            GITHUB_REF_PROTECTED: 'true',
                            GITHUB_SHA: sha,
                            GITHUB_OUTPUT: output,
                            INPUT_CANDIDATE_SHA: sha,
                            INPUT_TAG: '',
                            INPUT_VERSION: channel.slice(1),
                            MAIN_SHA: sha,
                            NATIVE_NIGHTLY: 'true',
                            NIGHTLY_READY: 'true',
                            PLATFORMS: 'mac',
                            REF: 'refs/heads/main',
                            RUN_ID: '111',
                            ...overrides,
                        },
                    },
                );
            expect(checked().status).toBe(0);
            expect(
                checked({ DRY_RUN: 'true', NATIVE_DRILL: 'true', NATIVE_NIGHTLY: 'false', INPUT_VERSION: '', NIGHTLY_READY: '' }).status,
            ).toBe(0);
            expect(checked({ NIGHTLY_READY: '' }).status).toBe(1);
            expect(checked({ INPUT_CANDIDATE_SHA: other }).stdout).toContain('exact current protected-main workflow commit');
            expect(checked({ MAIN_SHA: other }).stdout).toContain('exact current protected-main workflow commit');
            expect(
                checked({ DRY_RUN: 'true', NATIVE_DRILL: 'true', NATIVE_NIGHTLY: 'false', INPUT_VERSION: '', GITHUB_SHA: other }).stdout,
            ).toContain('exact current protected-main workflow commit');
            expect(
                checked({
                    EVB_RELEASE_CHANNEL: 'stable',
                    NATIVE_NIGHTLY: 'false',
                    PLATFORMS: '',
                    STABLE_DESKTOP: 'native',
                    INPUT_CANDIDATE_SHA: other,
                    INPUT_VERSION: '0.1.606',
                }).status,
            ).toBe(0);
        } finally {
            rmSync(d, { recursive: true, force: true });
        }
    });

    it('does not take stable recovery away or let a newly evaluated Nightly gate skip the web build', () => {
        const gate = step('gate', 'Detect an already published release');
        const d = mkdtempSync(join(tmpdir(), 'evb-release-gate-'));
        try {
            const output = join(d, 'output');
            const checked = (releaseChannel: string, draft: boolean) =>
                spawnSync('bash', ['-c', 'gh() { printf "%s\\n" "$FIXTURE"; }; ' + gate.run], {
                    encoding: 'utf8',
                    env: {
                        ...env,
                        GITHUB_OUTPUT: output,
                        EVB_RELEASE_CHANNEL: releaseChannel,
                        TAG: releaseChannel === 'stable' ? 'v0.1.605' : channel,
                        FIXTURE: JSON.stringify({ isDraft: draft, isPrerelease: releaseChannel === 'nightly' }),
                    },
                });
            expect(checked('stable', false).status).toBe(0);
            expect(checked('nightly', true).status).toBe(0);
            const nightlyFullRerun = checked('nightly', false);
            expect(nightlyFullRerun.status).toBe(1);
            expect(nightlyFullRerun.stdout).toContain('Retry only failed jobs in its original release run');
            expect(readFileSync(output, 'utf8')).toBe('public=true\npublic=false\n');
        } finally {
            rmSync(d, { recursive: true, force: true });
        }
    });

    it('fails finalization if a new candidate has no complete producer and desktop matrix', () => {
        const gate = step('finalize', 'Require verified shared build and complete desktop matrix');
        expect(gate.if).toContain("needs.gate.outputs.public_release != 'true'");
        expect(gate.if).toContain("(needs.desktop_packages.result != 'success' || needs.prepare_shared.result != 'success')");
        const result = spawnSync('bash', ['-c', gate.run ?? ''], { encoding: 'utf8', env });
        expect(result.status).toBe(1);
        expect(result.stdout).toContain('before publication');
    });

    it('detects a published Nightly only on the immutable recovery path and requires its original archive', () => {
        const recheck = step('finalize', 'Recheck for a Nightly already published by an earlier attempt');
        const producerCheck = step('finalize', 'Verify shared producer matches the published Nightly');
        expect(recheck.if).toContain("github.run_attempt != '1'");
        expect(recheck.if).toContain("needs.gate.outputs.drill != 'true'");
        expect(producerCheck.if).toContain("steps.resume_nightly.outputs.public == 'true'");
        for (const withheld of [
            'Create release tag for the verified candidate',
            'Generate and verify checksums',
            'Create or reuse draft release',
            'Upload immutable assets to draft release',
            'Attest final release assets',
            'Promote real release draft',
        ]) {
            expect(step('finalize', withheld).if).toContain("steps.resume_nightly.outputs.public != 'true'");
        }
        for (const required of [
            'Download published release assets',
            'Verify published checksums',
            'Verify public release and updater mirror',
        ]) {
            expect(step('finalize', required).if).toContain("steps.resume_nightly.outputs.public == 'true'");
        }
        const d = mkdtempSync(join(tmpdir(), 'evb-release-resume-'));
        try {
            const output = join(d, 'output');
            const detect = (fixture: string, error = '') =>
                spawnSync(
                    'bash',
                    [
                        '-c',
                        'gh() { if [[ -n "$ERROR" ]]; then printf "%s\\n" "$ERROR" >&2; return 2; fi; printf "%s\\n" "$FIXTURE"; }; ' +
                            recheck.run,
                    ],
                    {
                        encoding: 'utf8',
                        env: {
                            ...env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_OUTPUT: output,
                            RUNNER_TEMP: d,
                            TAG: channel,
                            FIXTURE: fixture,
                            ERROR: error,
                        },
                    },
                );
            expect(detect('{}', 'HTTP 404: release not found').status).toBe(0);
            expect(detect('{}', 'HTTP 503: upstream unavailable').status).toBe(1);
            expect(detect(JSON.stringify({ tag_name: channel, draft: true, prerelease: true })).status).toBe(0);
            expect(detect(JSON.stringify({ tag_name: channel, draft: false, prerelease: false })).status).toBe(1);
            expect(detect(JSON.stringify({ tag_name: newer, draft: false, prerelease: true })).status).toBe(1);
            expect(detect(JSON.stringify({ tag_name: channel, draft: false, prerelease: true })).status).toBe(0);
            expect(readFileSync(output, 'utf8')).toBe('public=true\n');

            mkdirSync(join(d, 'artifacts'));
            const immutable = 'original verified archive bytes';
            writeFileSync(join(d, 'artifacts', 'release-shared-build.tar'), immutable);
            const check = (digest: string) =>
                spawnSync('bash', ['-c', producerCheck.run ?? ''], {
                    cwd: d,
                    encoding: 'utf8',
                    env: { ...env, EVB_WASM_ARCHIVE_SHA256: digest },
                }).status;
            expect(check(createHash('sha256').update(immutable).digest('hex'))).toBe(0);
            expect(check('')).toBe(1);
            expect(check('c'.repeat(64))).toBe(1);
        } finally {
            rmSync(d, { recursive: true, force: true });
        }
    });
});
