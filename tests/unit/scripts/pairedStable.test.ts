import { createHash } from 'node:crypto';
import { execFileSync, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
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
    const systems = [
        ['mac-arm64', 'arm64.dmg'],
        ['win-x64', 'x64-setup.exe'],
        ['win-arm64', 'arm64-setup.exe'],
        ['linux-x64', 'amd64.deb'],
        ['linux-arm64', 'arm64.deb'],
    ] as const;
    const names = [...systems.map(([, suffix]) => suffix), 'arm64.zip'].map((suffix) => 'EVB-Viewer-0.2.3-' + suffix);
    for (const name of names) {
        writeFileSync(join(root, name), 'signed package');
    }
    execFileSync('zip', ['-q', 'archive.zip', 'file', ...names], { cwd: root });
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
        size_in_bytes: readFileSync(join(root, 'archive.zip')).length,
    }));
    const legDigest = (index: number, prefix: string) => 'sha256:' + createHash('sha256').update(`${prefix}:${index}`).digest('hex');
    for (const [index, prefix] of ['low_', ''].entries()) {
        for (const [i, leg] of ['mac-arm64', 'win-x64', 'win-arm64', 'linux-x64', 'linux-arm64'].entries()) {
            packages.push({
                name: 'stable-' + leg + '-' + prefix + '1',
                id: 20 + 10 * index + i,
                expired: false,
                digest: legDigest(i, prefix),
                size_in_bytes: 1,
            });
        }
    }
    packages.push({
        name: 'EVB-Viewer-0.2.3-android-arm64-unsigned-1.apk',
        id: 12,
        expired: false,
        digest: 'sha256:' + 'c'.repeat(64),
        size_in_bytes: 1,
    });
    const packageHash = createHash('sha256').update('signed package').digest('hex');
    const publicAssets = names.map((name) => ({
        name: name.replace('0.2.3', '0.2.2'),
        state: 'uploaded',
        size: 14,
        digest: 'sha256:' + packageHash,
    }));
    writeFileSync(join(root, 'public.json'), JSON.stringify({ tag_name: 'v0.2.2', draft: false, prerelease: false, assets: publicAssets }));
    function receiptArtifact(index: number, patch: Record<string, unknown> = {}) {
        const target = systems[index];
        if (!target) {
            throw new Error('Missing test system');
        }
        const [system, suffix] = target;
        const proof = (version: string) => ({
            name: 'EVB-Viewer-' + version + '-' + suffix,
            sha256: packageHash,
            ...(system === 'mac-arm64' ? { zip: { name: 'EVB-Viewer-' + version + '-arm64.zip', sha256: packageHash } } : {}),
        });
        const body = {
            schemaVersion: 1,
            commit: sha,
            system,
            result: 'passed',
            routes: ['outgoing-to-public', 'public-to-incoming-replacement'],
            outgoing: proof('0.1.999'),
            incoming: proof('0.2.3'),
            public: proof('0.2.2'),
            paired: {
                run: '123',
                attempt: '1',
                outgoing: { id: String(20 + index), digest: legDigest(index, 'low_'), version: '0.1.999' },
                incoming: { id: String(30 + index), digest: legDigest(index, ''), version: '0.2.3' },
                publicVersion: '0.2.2',
            },
            ...(system.startsWith('win-') ? { installScope: 'current user', notCovered: ['all users, with elevation'] } : {}),
            ...patch,
        };
        const id = 40 + index;
        writeFileSync(join(root, system + '.json'), JSON.stringify(body));
        rmSync(join(root, 'receipt-' + id + '.zip'), { force: true });
        execFileSync('zip', ['-q', 'receipt-' + id + '.zip', system + '.json'], { cwd: root });
        const bytes = readFileSync(join(root, 'receipt-' + id + '.zip'));
        return {
            name: 'installed-update-' + system + '-1',
            id,
            expired: false,
            digest: 'sha256:' + createHash('sha256').update(bytes).digest('hex'),
            size_in_bytes: bytes.length,
        };
    }
    const receipts = systems.map((_, i) => receiptArtifact(i));
    writeFileSync(
        join(root, 'gh'),
        `#!/bin/bash
set -eu
case "$*" in
  'api repos/evb0110/evb-viewer/actions/runs/123') cat run.json ;;
  'api repos/evb0110/evb-viewer/actions/runs/123/artifacts?per_page=100') cat artifacts.json ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/11/zip') cat archive.zip ;;
  'api repos/evb0110/evb-viewer/releases/latest') cat public.json ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/40/zip') cat receipt-40.zip ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/41/zip') cat receipt-41.zip ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/42/zip') cat receipt-42.zip ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/43/zip') cat receipt-43.zip ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/44/zip') cat receipt-44.zip ;;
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
        options: {
            source?: Partial<typeof run>;
            packages?: typeof packages;
            receipts?: typeof receipts;
            attempt?: number;
            env?: Record<string, string>;
        } = {},
    ) {
        writeFileSync(join(root, 'run.json'), JSON.stringify({ ...run, ...options.source }));
        const artifacts = [...(options.packages ?? packages), ...(mode === 'promote' ? (options.receipts ?? receipts) : [])];
        rmSync(join(root, 'promoted'), { recursive: true, force: true });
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
                GITHUB_OUTPUT: join(root, 'output'),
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
                EVB_ANDROID_SIGNING_CERT_SHA256: 'd'.repeat(64),
                EVB_ANDROID_TRUSTED_OTA_KEYS: 'key:pin',
                ANDROID_ID: '12',
                ANDROID_SHA256: 'c'.repeat(64),
                OUTGOING_LEGS: '20,21,22,23,24',
                INCOMING_LEGS: '30,31,32,33,34',
                ...options.env,
            },
        });
    }
    expect(check('seal', { env: { INCOMING_ID: '10' } }).status).toBe(1);
    expect(check('seal', { env: { OUTGOING_DIGEST: 'wrong' } }).status).toBe(1);
    expect(check('seal', { env: { ANDROID_ID: '11' } }).status).toBe(1);
    expect(check('seal', { env: { ANDROID_SHA256: 'b'.repeat(64) } }).status).toBe(1);
    // Both aggregates and their digests are current, but a selected leg survived from attempt one.
    const retry = packages.map((asset) => ({ ...asset, name: asset.name.replace(/1(\.apk)?$/u, '2$1'), id: asset.id + 100 }));
    const second = {
        GITHUB_RUN_ATTEMPT: '2',
        OUTGOING_ID: '110',
        INCOMING_ID: '111',
        ANDROID_ID: '112',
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
    for (const id of [11, 12]) {
        for (const patch of [{ expired: true }, { id: 13 }, { digest: 'sha256:' + 'b'.repeat(64) }]) {
            const changed = packages.map((asset) => (asset.id === id ? { ...asset, ...patch } : asset));
            expect(check('promote', { packages: changed }).status, JSON.stringify([id, patch])).not.toBe(0);
        }
    }
    const withoutApk = check('promote', { packages: packages.filter(({ id }) => id !== 12) });
    expect(withoutApk.status).not.toBe(0);
    expect(withoutApk.stderr).toContain('missing or duplicate package: EVB-Viewer-0.2.3-android-arm64-unsigned-1.apk');
    expect(withoutApk.stderr).toContain('start a new one');
    for (const name of ['EVB_ANDROID_SIGNING_CERT_SHA256', 'EVB_ANDROID_TRUSTED_OTA_KEYS']) {
        expect(check('promote', { env: { [name]: 'changed' } }).status, name).not.toBe(0);
    }
    expect(check('promote', { env: { EVB_MACOS_DEVELOPER_TEAM_ID: 'TEAM987654' } }).status).not.toBe(0);
    expect(check('promote', { env: { EVB_WINDOWS_UPDATER_PUBLISHER: '' } }).status).not.toBe(0);
    expect(check('promote', { attempt: 2 }).status).not.toBe(0);
    expect(check('promote', { packages: packages.slice(1) }).status).not.toBe(0);
    // A successful run alone cannot admit an old, missing, stale or failed installed leg.
    expect(check('promote', { receipts: [] }).status).not.toBe(0);
    expect(check('promote', { receipts: receipts.slice(0, 4) }).status).not.toBe(0);
    expect(check('promote', { receipts: [...receipts, ...receipts.slice(0, 1)] }).status).not.toBe(0);
    expect(check('promote', { receipts: receipts.map((entry, i) => (i === 2 ? { ...entry, expired: true } : entry)) }).status).not.toBe(0);
    expect(check('promote', { receipts: receipts.map((entry, i) => (i === 2 ? { ...entry, size_in_bytes: 1 } : entry)) }).status).not.toBe(
        0,
    );
    for (const patch of [
        { result: 'failed' },
        { commit: 'b'.repeat(40) },
        { routes: ['outgoing-to-public'] },
        { paired: { run: 'other' } },
        {
            paired: {
                run: '123',
                attempt: '1',
                outgoing: { id: '21', digest: legDigest(1, 'low_'), version: '0.1.999' },
                incoming: { id: '32', digest: legDigest(2, ''), version: '0.2.3' },
                publicVersion: '0.2.2',
            },
        },
        { incoming: { name: 'EVB-Viewer-0.2.3-arm64-setup.exe', sha256: 'b'.repeat(64) } },
    ]) {
        const bad = receiptArtifact(2, patch);
        expect(check('promote', { receipts: receipts.map((entry, i) => (i === 2 ? bad : entry)) }).status).not.toBe(0);
    }
    receipts[2] = receiptArtifact(2);
    expect(existsSync(join(root, 'output'))).toBe(false);
    const result = check('promote');
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(join(root, 'output'), 'utf8')).toBe(`android_id=12\nandroid_sha256=${'c'.repeat(64)}\n`);
    expect(readFileSync(join(root, 'promoted/file'), 'utf8')).toBe('signed package');
    rmSync(join(root, 'promoted'), { recursive: true });
    writeFileSync(join(root, 'file'), 'different package');
    execFileSync('zip', ['-q', 'archive.zip', 'file'], { cwd: root });
    const changed = check('promote');
    expect(changed.status).not.toBe(0);
    expect(changed.stdout).toContain('differs from the attested rehearsal');
});

it.skipIf(process.platform === 'win32')(
    'installedInputs.py downloads and verifies only the system own paired leg artifacts',
    ({ onTestFinished }) => {
        const root = mkdtempSync(join(tmpdir(), 'installed-inputs-'));
        onTestFinished(() => rmSync(root, { recursive: true, force: true }));
        const repo = 'evb0110/evb-viewer';
        const sha = 'a'.repeat(40);
        const installerBytes = Buffer.from('signed linux deb payload');
        const installerSha = createHash('sha256').update(installerBytes).digest('hex');

        function makeLegZip(zipName: string, version: string, overrideReceipt: Record<string, unknown> = {}) {
            const debName = `EVB-Viewer-${version}-amd64.deb`;
            const bindingName = 'native-build-binding-linux-x64.json';
            writeFileSync(join(root, debName), installerBytes);
            writeFileSync(
                join(root, bindingName),
                JSON.stringify({
                    schemaVersion: 1,
                    leg: 'linux-x64',
                    commit: sha,
                    version,
                    identity: 'stable',
                    assets: [{ name: debName, sha256: installerSha, size: installerBytes.length }],
                    ...overrideReceipt,
                }),
            );
            rmSync(join(root, zipName), { force: true });
            execFileSync('zip', ['-q', zipName, debName, bindingName], { cwd: root });
            const zipBytes = readFileSync(join(root, zipName));
            return {
                digest: 'sha256:' + createHash('sha256').update(zipBytes).digest('hex'),
                size_in_bytes: zipBytes.length,
            };
        }

        const outgoing = makeLegZip('outgoing.zip', '0.1.999');
        const incoming = makeLegZip('incoming.zip', '0.2.8');
        const badCommit = makeLegZip('bad-commit.zip', '0.2.8', { commit: 'b'.repeat(40) });
        const publicDeb = 'EVB-Viewer-0.2.7-amd64.deb';
        writeFileSync(join(root, publicDeb), installerBytes);
        writeFileSync(
            join(root, 'public.json'),
            JSON.stringify({
                tag_name: 'v0.2.7',
                draft: false,
                prerelease: false,
                assets: [{ name: publicDeb, state: 'uploaded', size: installerBytes.length, digest: 'sha256:' + installerSha }],
            }),
        );
        writeFileSync(
            join(root, 'gh'),
            `#!/bin/bash
set -eu
case "$*" in
  'api repos/evb0110/evb-viewer/actions/runs/55/artifacts?per_page=100') cat "${root}/artifacts.json" ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/201/zip') cat "${root}/outgoing.zip" ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/202/zip') cat "${root}/incoming.zip" ;;
  'api repos/evb0110/evb-viewer/actions/artifacts/203/zip') cat "${root}/bad-commit.zip" ;;
  'api repos/evb0110/evb-viewer/releases/latest') cat "${root}/public.json" ;;
  release\\ download\\ v0.2.7*) cp "${root}/${publicDeb}" "$9/${publicDeb}" ;;
  *) echo "unexpected gh: $*" >&2; exit 2 ;;
esac
`,
            { mode: 0o755 },
        );

        const script = join(process.cwd(), 'scripts/release/rehearsal/installedInputs.py');
        function runInputs(incomingId: string, incomingDigest: string, artifacts: unknown[]) {
            const work = mkdtempSync(join(root, 'run-'));
            const output = join(work, 'gh-out');
            writeFileSync(join(root, 'artifacts.json'), JSON.stringify({ total_count: artifacts.length, artifacts }));
            const result = spawnSync('python3', ['-I', script], {
                cwd: work,
                encoding: 'utf8',
                env: {
                    PATH: root + ':' + process.env.PATH,
                    GITHUB_REPOSITORY: repo,
                    RUNNER_ENVIRONMENT: 'github-hosted',
                    GITHUB_REF: 'refs/heads/main',
                    GITHUB_REF_PROTECTED: 'true',
                    GITHUB_SHA: sha,
                    GITHUB_RUN_ID: '55',
                    GITHUB_RUN_ATTEMPT: '1',
                    GITHUB_OUTPUT: output,
                    EVB_RELEASE_TARGET_SHA: sha,
                    EVB_RELEASE_VERSION: '0.2.8',
                    SYSTEM: 'linux-x64',
                    SUFFIX: 'amd64.deb',
                    OUTGOING_ID: '201',
                    OUTGOING_DIGEST: outgoing.digest,
                    INCOMING_ID: incomingId,
                    INCOMING_DIGEST: incomingDigest,
                },
            });
            return { result, work, output };
        }

        const baseArtifacts = [
            { id: 201, name: 'stable-linux-x64-low_1', expired: false, workflow_run: { id: 55 }, ...outgoing },
            { id: 202, name: 'stable-linux-x64-1', expired: false, workflow_run: { id: 55 }, ...incoming },
        ];
        const ok = runInputs('202', incoming.digest, baseArtifacts);
        expect(ok.result.status, ok.result.stderr).toBe(0);
        expect(readFileSync(ok.output, 'utf8')).toBe('outgoing=0.1.999\npublic=0.2.7\n');
        expect(JSON.parse(readFileSync(join(ok.work, 'installed-packages/binding.json'), 'utf8'))).toEqual({
            run: '55',
            attempt: '1',
            outgoing: { id: '201', digest: outgoing.digest, version: '0.1.999' },
            incoming: { id: '202', digest: incoming.digest, version: '0.2.8' },
            publicVersion: '0.2.7',
        });

        const wrongDigest = runInputs('202', 'sha256:' + '0'.repeat(64), baseArtifacts);
        expect(wrongDigest.result.status).not.toBe(0);
        const wrongCommit = runInputs('203', badCommit.digest, [
            baseArtifacts[0],
            { id: 203, name: 'stable-linux-x64-1', expired: false, workflow_run: { id: 55 }, ...badCommit },
        ]);
        expect(wrongCommit.result.status).not.toBe(0);
    },
);
