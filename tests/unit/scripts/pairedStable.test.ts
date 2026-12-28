import { createHash } from 'node:crypto';
import { execFileSync, spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it } from 'vitest';

it.skipIf(process.platform === 'win32')('promotes only the attested pair from the exact protected attempt', ({ onTestFinished }) => {
    const root = mkdtempSync(join(tmpdir(), 'paired-stable-'));
    onTestFinished(() => rmSync(root, { recursive: true, force: true }));
    const repo = 'evb0110/evb-viewer';
    const sha = 'a'.repeat(40);
    const run = {
        id: 123,
        run_attempt: 1,
        repository: { full_name: repo },
        head_repository: { full_name: repo },
        event: 'workflow_dispatch',
        path: '.github/workflows/release.yml',
        head_branch: 'main',
        head_sha: sha,
        status: 'completed',
        conclusion: 'success',
    };
    writeFileSync(join(root, 'file'), 'signed package');
    execFileSync('zip', ['-q', 'archive.zip', 'file'], { cwd: root });
    const digest =
        'sha256:' +
        createHash('sha256')
            .update(readFileSync(join(root, 'archive.zip')))
            .digest('hex');
    const packages = ['0.1.999', '0.2.3'].map((version, i) => ({
        name: 'native-release-' + version + '-1',
        id: 10 + i,
        expired: false,
        digest,
    }));
    for (const [index, prefix] of ['low_', ''].entries()) {
        for (const [i, leg] of ['mac-arm64', 'win-x64', 'win-arm64', 'linux-x64', 'linux-arm64'].entries()) {
            packages.push({ name: 'stable-' + leg + '-' + prefix + '1', id: 20 + 10 * index + i, expired: false, digest });
        }
    }
    writeFileSync(
        join(root, 'gh'),
        `#!/bin/bash
set -eu
case "$*" in
  'api repos/evb0110/evb-viewer/actions/runs/123') cat run.json ;;
  'api repos/evb0110/evb-viewer/actions/runs/123/artifacts?per_page=100') cat artifacts.json ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/11/zip') cat archive.zip ;;
  'attestation verify paired-stable.json --repo evb0110/evb-viewer --signer-workflow evb0110/evb-viewer/.github/workflows/release.yml --source-ref refs/heads/main --source-digest ${sha} --deny-self-hosted-runners --format json')
    cmp paired-stable.json sealed.json
    cat verification.json ;;
  *) exit 2 ;;
esac
`,
        { mode: 0o755 },
    );
    function check(
        mode: string,
        options: { source?: Partial<typeof run>; packages?: typeof packages; attempt?: number; env?: Record<string, string> } = {},
    ) {
        writeFileSync(join(root, 'run.json'), JSON.stringify({ ...run, ...options.source }));
        const artifacts = options.packages ?? packages;
        writeFileSync(join(root, 'artifacts.json'), JSON.stringify({ total_count: artifacts.length, artifacts }));
        const runInvocationURI = 'https://github.com/' + repo + '/actions/runs/123/attempts/' + (options.attempt ?? 1);
        writeFileSync(
            join(root, 'verification.json'),
            JSON.stringify([{ verificationResult: { signature: { certificate: { runInvocationURI } } } }]),
        );
        return spawnSync('bash', ['scripts/release/paired-stable.sh', mode], {
            encoding: 'utf8',
            env: {
                PATH: root + ':' + process.env.PATH,
                RUNNER_TEMP: root,
                GITHUB_REPOSITORY: repo,
                GITHUB_REF: 'refs/heads/main',
                GITHUB_REF_PROTECTED: 'true',
                GITHUB_SHA: sha,
                GITHUB_RUN_ID: '123',
                GITHUB_RUN_ATTEMPT: '1',
                EVB_RELEASE_TARGET_SHA: sha,
                EVB_RELEASE_VERSION: '0.2.3',
                OUTGOING_DIGEST: digest,
                INCOMING_DIGEST: digest.slice(7),
                OUTGOING_ID: '10',
                INCOMING_ID: '11',
                PAIRED_RUN: '123',
                EVB_MACOS_DEVELOPER_TEAM_ID: 'TEAM012345',
                EVB_WINDOWS_UPDATER_PUBLISHER: 'Publisher A',
                OUTGOING_LEGS: '20,21,22,23,24',
                INCOMING_LEGS: '30,31,32,33,34',
                ...options.env,
            },
        });
    }
    expect(check('seal', { env: { INCOMING_ID: '10' } }).status).toBe(1);
    expect(check('seal', { env: { OUTGOING_DIGEST: 'wrong' } }).status).toBe(1);
    // Both aggregates and their digests are current, but a selected leg survived from attempt one.
    const retry = packages.map((asset) => ({ ...asset, name: asset.name.replace(/1$/u, '2'), id: asset.id + 100 }));
    const second = {
        GITHUB_RUN_ATTEMPT: '2',
        OUTGOING_ID: '110',
        INCOMING_ID: '111',
        OUTGOING_LEGS: '120,121,122,123,124',
        INCOMING_LEGS: '130,131,132,133,134',
    };
    expect(check('seal', { packages: [...packages, ...retry], env: second }).status).toBe(0);
    for (const stale of [{ OUTGOING_LEGS: '120,121,22,123,124' }, { INCOMING_LEGS: '30,131,132,133,134' }]) {
        const refused = check('seal', { packages: [...packages, ...retry], env: { ...second, ...stale } });
        expect(refused.status).not.toBe(0);
        expect(refused.stderr).toContain('Re-run all jobs');
    }
    const sealed = check('seal');
    expect(sealed.status, sealed.stderr).toBe(0);
    copyFileSync(join(root, 'paired-stable.json'), join(root, 'sealed.json'));
    for (const source of [
        { conclusion: 'failure' },
        { head_sha: 'b'.repeat(40) },
        { head_branch: 'topic' },
        { event: 'pull_request' },
        { path: 'other.yml' },
        { run_attempt: 2 },
        { head_repository: { full_name: 'other/repo' } },
    ]) {
        expect(check('promote', { source }).status, JSON.stringify(source)).not.toBe(0);
    }
    for (const patch of [{ expired: true }, { id: 12 }, { digest: 'sha256:' + 'b'.repeat(64) }]) {
        expect(check('promote', { packages: packages.map((asset) => (asset.id === 11 ? { ...asset, ...patch } : asset)) }).status).not.toBe(
            0,
        );
    }
    expect(check('promote', { env: { EVB_MACOS_DEVELOPER_TEAM_ID: 'TEAM987654' } }).status).not.toBe(0);
    expect(check('promote', { env: { EVB_WINDOWS_UPDATER_PUBLISHER: '' } }).status).not.toBe(0);
    expect(check('promote', { attempt: 2 }).status).not.toBe(0);
    expect(check('promote', { packages: packages.slice(1) }).status).not.toBe(0);
    const result = check('promote');
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(join(root, 'promoted/file'), 'utf8')).toBe('signed package');
    rmSync(join(root, 'promoted'), { recursive: true });
    writeFileSync(join(root, 'file'), 'different package');
    execFileSync('zip', ['-q', 'archive.zip', 'file'], { cwd: root });
    const changed = check('promote');
    expect(changed.status).not.toBe(0);
    expect(changed.stdout).toContain('differs from the attested rehearsal');
});
