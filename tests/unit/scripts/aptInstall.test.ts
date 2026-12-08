import {spawnSync} from 'node:child_process';
import {chmodSync, existsSync, mkdtempSync, mkdirSync, readdirSync, readFileSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {removeTemporaryDirectorySync} from '@tests/helpers/removeTemporaryDirectory';
import {describe, expect, it} from 'vitest';
import {getStaticYAMLValue, parseYAML} from 'yaml-eslint-parser';

const repoRoot = process.cwd();
const aptInstallPath = resolve(repoRoot, 'scripts/ci/apt-install.sh');
const setupCiEnvPath = resolve(repoRoot, '.github/actions/setup-ci-env/action.yml');
const ciWorkflowPath = resolve(repoRoot, '.github/workflows/ci.yml');
const nightlyWorkflowPath = resolve(repoRoot, '.github/workflows/ci-nightly.yml');

interface IWorkflowStep {
    env?: Record<string, string>;
    id?: string;
    if?: string;
    name?: string;
    run?: string;
    uses?: string;
    with?: Record<string, string>;
}

function runAptInstall(args: string[], env: Record<string, string> = {}) {
    return spawnSync('bash', [aptInstallPath, ...args], {
        cwd: repoRoot,
        encoding: 'utf8',
        env: {...process.env, ...env},
    });
}

function createFakeAptHarness(root: string) {
    const binDir = join(root, 'bin');
    const stateDir = join(root, 'state');
    const logFile = join(stateDir, 'apt.log');
    mkdirSync(binDir, {recursive: true});
    mkdirSync(stateDir, {recursive: true});

    const writeShim = (name: string, body: string) => {
        const target = join(binDir, name);
        writeFileSync(target, `#!/usr/bin/env bash\nset -euo pipefail\n${body}\n`);
        chmodSync(target, 0o755);
    };

    writeShim('id', 'if [ "${1:-}" = "-u" ]; then echo 1000; else /usr/bin/id "$@"; fi');
    writeShim('dpkg', 'if [ "${1:-}" = "--print-architecture" ]; then echo amd64; else exit 1; fi');
    writeShim('sleep', 'exit 0');
    writeShim('timeout', ['shift', 'if [[ "${1:-}" == "/usr/lib/apt/apt-helper" ]]; then exit 1; fi', 'exec "$@"'].join('\n'));
    writeShim(
        'sudo',
        [
            'case "${1:-}" in',
            '  tee)',
            '    cat >/dev/null',
            '    exit 0',
            '    ;;',
            '  sed|cp)',
            '    exit 0',
            '    ;;',
            '  *)',
            '    exec "$@"',
            '    ;;',
            'esac',
        ].join('\n'),
    );
    writeShim(
        'apt-get',
        [
            'archive_dir=""',
            'sourcelist=""',
            'sourceparts=""',
            'action=""',
            'download_only=0',
            'no_download=0',
            'args=("$@")',
            'index=0',
            'while [ "$index" -lt "${#args[@]}" ]; do',
            '  arg="${args[$index]}"',
            '  case "$arg" in',
            '    -o)',
            '      index=$((index + 1))',
            '      opt="${args[$index]}"',
            '      case "$opt" in',
            '        Dir::Cache::archives=*) archive_dir="${opt#Dir::Cache::archives=}" ;;',
            '        Dir::Etc::sourcelist=*) sourcelist="${opt#Dir::Etc::sourcelist=}" ;;',
            '        Dir::Etc::sourceparts=*) sourceparts="${opt#Dir::Etc::sourceparts=}" ;;',
            '      esac',
            '      ;;',
            '    update|autoclean|install)',
            '      action="$arg"',
            '      ;;',
            '    --download-only) download_only=1 ;;',
            '    --no-download) no_download=1 ;;',
            '  esac',
            '  index=$((index + 1))',
            'done',
            'printf "%s\\n" "ACTION=${action} DOWNLOAD_ONLY=${download_only} NO_DOWNLOAD=${no_download} SOURCELIST=${sourcelist} SOURCEPARTS=${sourceparts} ARCHIVE=${archive_dir}" >> "$FAKE_APT_LOG"',
            'case "$action" in',
            '  update)',
            '    exit 0',
            '    ;;',
            '  autoclean)',
            '    if [ -n "$archive_dir" ] && [ -f "$archive_dir/stale-1.0.deb" ]; then',
            '      rm -f -- "$archive_dir/stale-1.0.deb"',
            '      printf "AUTOCLEAN_REMOVED_STALE=1\\n" >> "$FAKE_APT_LOG"',
            '    fi',
            '    exit 0',
            '    ;;',
            '  install)',
            '    if [ "$download_only" -eq 1 ]; then',
            '      attempt_file="$FAKE_APT_STATE/download_attempt"',
            '      attempt=$(cat "$attempt_file" 2>/dev/null || echo 0)',
            '      attempt=$((attempt + 1))',
            '      echo "$attempt" > "$attempt_file"',
            '      mkdir -p "$archive_dir/partial"',
            '      if [ "${FAKE_APT_FAIL_FIRST_DOWNLOAD:-0}" -eq 1 ] && [ "$attempt" -eq 1 ]; then',
            '        printf "pkg-a-bytes" > "$archive_dir/a_1.0_amd64.deb"',
            '        printf "stale-bytes" > "$archive_dir/stale-1.0.deb"',
            '        printf "partial-b-bytes" > "$archive_dir/partial/b_1.0_amd64.deb"',
            '        exit 1',
            '      fi',
            '      if [ -f "$archive_dir/a_1.0_amd64.deb" ]; then',
            '        printf "RETAINED_A=1\\n" >> "$FAKE_APT_LOG"',
            '      else',
            '        printf "RETAINED_A=0\\n" >> "$FAKE_APT_LOG"',
            '        printf "pkg-a-bytes" > "$archive_dir/a_1.0_amd64.deb"',
            '      fi',
            '      if [ -e "$archive_dir/partial/b_1.0_amd64.deb" ]; then',
            '        printf "PARTIAL_PRESENT=1\\n" >> "$FAKE_APT_LOG"',
            '      else',
            '        printf "PARTIAL_PRESENT=0\\n" >> "$FAKE_APT_LOG"',
            '      fi',
            '      printf "pkg-b-bytes" > "$archive_dir/b_1.0_amd64.deb"',
            '      exit 0',
            '    fi',
            '    if [ -n "$sourcelist" ] && [ "${FAKE_APT_FAIL_OFFLINE:-0}" -eq 1 ]; then',
            '      exit 1',
            '    fi',
            '    exit 0',
            '    ;;',
            'esac',
            'exit 1',
        ].join('\n'),
    );

    return {
        env: {
            FAKE_APT_LOG: logFile,
            FAKE_APT_STATE: stateDir,
            PATH: `${binDir}:${process.env.PATH ?? ''}`,
        },
        logFile,
    };
}

describe('Ubuntu APT package group manifest and cache stability', () => {
    it('lists canonical groups, expands package manifests deterministically, and rejects unknown groups', () => {
        const listed = runAptInstall(['--list-groups']);
        expect(listed.status, listed.stderr).toBe(0);
        const groups = listed.stdout.trim().split('\n');
        expect(groups.length).toBeGreaterThan(0);
        expect(new Set(groups).size).toBe(groups.length);

        const oracleManifest = runAptInstall(['--print-group-manifest', 'scan-cleanup-oracles']);
        expect(oracleManifest.status, oracleManifest.stderr).toBe(0);
        expect(oracleManifest.stdout.trim().split('\n')).toEqual([
            'img2pdf',
            'poppler-utils',
            'python3-numpy',
            'python3-opencv',
            'python3-pil',
            'qpdf',
        ]);

        const chromiumManifest = runAptInstall(['--print-group-manifest', 'chromium-djvu-print']);
        expect(chromiumManifest.status, chromiumManifest.stderr).toBe(0);
        const chromiumPackages = chromiumManifest.stdout.trim().split('\n');
        expect(chromiumPackages).toEqual([...new Set(chromiumPackages)].sort());
        expect(chromiumPackages).toEqual(expect.arrayContaining(['djvulibre-bin', 'poppler-utils', 'qpdf', 'xvfb', 'libgbm1']));

        const unknown = runAptInstall(['--print-group-manifest', 'nonexistent-group']);
        expect(unknown.status).toBe(2);
        expect(unknown.stderr).toContain('Unknown Ubuntu package group: nonexistent-group');
    });

    it('keeps setup-ci-env cache keys decoupled from action.yml and aligned across CI consumers and nightly warmer', () => {
        const groups = runAptInstall(['--list-groups']).stdout.trim().split('\n');
        const canonicalGroupSet = new Set(groups);

        const setupAction = getStaticYAMLValue(parseYAML(readFileSync(setupCiEnvPath, 'utf8'))) as unknown as {
            runs: {steps: IWorkflowStep[]};
        };
        const keyStep = setupAction.runs.steps.find(({id}) => id === 'apt_cache_key');
        const cacheStep = setupAction.runs.steps.find(({id}) => id === 'apt-debs');
        const installStep = setupAction.runs.steps.find(({name}) => name === 'Install Ubuntu package group');

        expect(keyStep?.run).toContain('scripts/ci/apt-install.sh --print-group-manifest "$APT_GROUP"');
        expect(installStep?.run).toContain('scripts/ci/apt-install.sh --cache-dir .cache/apt-debs --package-group "$APT_GROUP"');

        const cacheKey = cacheStep?.with?.key ?? '';
        expect(cacheKey).not.toContain('.github/actions/setup-ci-env/action.yml');
        expect(cacheKey).toContain('${{ runner.os }}');
        expect(cacheKey).toContain('${{ runner.arch }}');
        expect(cacheKey).toContain('${{ steps.apt_cache_key.outputs.ubuntu_release }}');
        expect(cacheKey).toContain('${{ steps.apt_cache_key.outputs.image_version }}');
        expect(cacheKey).toContain('${{ inputs.ubuntu-package-group }}');
        expect(cacheKey).toContain('${{ steps.apt_cache_key.outputs.group_digest }}');
        expect(cacheKey).toContain("hashFiles('scripts/ci/apt-install.sh')");

        const ciWorkflow = getStaticYAMLValue(parseYAML(readFileSync(ciWorkflowPath, 'utf8'))) as unknown as {
            jobs: Record<string, {steps?: IWorkflowStep[]}>;
        };
        const ciGroups = new Set<string>();
        for (const job of Object.values(ciWorkflow.jobs)) {
            for (const step of job.steps ?? []) {
                const group = step.with?.['ubuntu-package-group'];
                if (typeof group === 'string' && !group.includes('${{')) {
                    ciGroups.add(group);
                }
                if (step.id === 'apt-group' && typeof step.run === 'string') {
                    for (const match of step.run.matchAll(/group=([a-z0-9-]+)/gu)) {
                        if (match[1]) {
                            ciGroups.add(match[1]);
                        }
                    }
                }
            }
        }
        expect(ciGroups.size).toBeGreaterThan(0);
        for (const group of ciGroups) {
            expect(canonicalGroupSet.has(group), `ci.yml group ${group} missing from canonical manifest`).toBe(true);
        }

        const nightlyWorkflow = getStaticYAMLValue(parseYAML(readFileSync(nightlyWorkflowPath, 'utf8'))) as unknown as {
            jobs: Record<
                string,
                {
                    strategy?: {matrix?: {group?: string[]}};
                    steps?: IWorkflowStep[];
                }
            >;
        };
        const warmerJob = nightlyWorkflow.jobs.warm_ubuntu_dependency_caches;
        expect(warmerJob?.strategy?.matrix?.group).toEqual(groups);
        const warmerSetupStep = warmerJob?.steps?.find(({uses}) => uses === './.github/actions/setup-ci-env');
        expect(warmerSetupStep?.with?.['ubuntu-package-group']).toBe('${{ matrix.group }}');
        expect(warmerSetupStep?.with?.['warm-ubuntu-package-cache']).toBe('true');

        for (const job of Object.values(nightlyWorkflow.jobs)) {
            for (const step of job.steps ?? []) {
                const group = step.with?.['ubuntu-package-group'];
                if (typeof group === 'string' && !group.includes('${{')) {
                    expect(canonicalGroupSet.has(group), `ci-nightly.yml group ${group} missing from canonical manifest`).toBe(true);
                }
            }
        }
    });

    it('retains validated .deb downloads across retries, clears partial/stale files, and supports offline cache hit and bad-cache fallback', () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-apt-install-test-'));
        try {
            const cacheDir = join(root, 'cache');
            const harness = createFakeAptHarness(root);

            // 1. First invocation fails attempt 1 after downloading a_1.0_amd64.deb,
            //    leaving a partial file and a stale .deb. Attempt 2 must retain
            //    a_1.0_amd64.deb, remove partial/b_1.0_amd64.deb, run autoclean to
            //    drop stale-1.0.deb, finish downloading b_1.0_amd64.deb, and populate cacheDir.
            const retryRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], {
                ...harness.env,
                FAKE_APT_FAIL_FIRST_DOWNLOAD: '1',
            });
            expect(retryRun.status, retryRun.stderr).toBe(0);
            const retryLog = readFileSync(harness.logFile, 'utf8');
            expect(retryLog).toContain('AUTOCLEAN_REMOVED_STALE=1');
            expect(retryLog).toContain('RETAINED_A=1');
            expect(retryLog).toContain('PARTIAL_PRESENT=0');
            expect(retryLog).toContain('ACTION=install DOWNLOAD_ONLY=0 NO_DOWNLOAD=1');
            expect(readdirSync(cacheDir).sort()).toEqual(['a_1.0_amd64.deb', 'b_1.0_amd64.deb', 'checksums.sha256', 'packages.txt']);
            expect(readFileSync(join(cacheDir, 'packages.txt'), 'utf8').trim().split('\n')).toEqual(['poppler-utils', 'qpdf']);

            // 2. Second invocation hits the verified offline cache without calling apt-get update.
            writeFileSync(harness.logFile, '');
            const hitRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], harness.env);
            expect(hitRun.status, hitRun.stderr).toBe(0);
            const hitLog = readFileSync(harness.logFile, 'utf8');
            expect(hitLog).not.toContain('ACTION=update');
            expect(hitLog).toContain('ACTION=install DOWNLOAD_ONLY=0 NO_DOWNLOAD=0 SOURCELIST=');

            // 3. Corrupting a cached .deb triggers verification failure and mirror refresh.
            writeFileSync(join(cacheDir, 'a_1.0_amd64.deb'), 'corrupted-bytes');
            writeFileSync(harness.logFile, '');
            const corruptRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], harness.env);
            expect(corruptRun.status, corruptRun.stderr).toBe(0);
            expect(corruptRun.stderr).toContain('Cached apt archives failed verification; refreshing from Ubuntu mirrors');
            expect(readFileSync(join(cacheDir, 'a_1.0_amd64.deb'), 'utf8')).toBe('pkg-a-bytes');

            // 4. An extra unverified .deb in cacheDir triggers member-list verification failure and refresh.
            writeFileSync(join(cacheDir, 'rogue_1.0_amd64.deb'), 'rogue-bytes');
            const rogueRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], harness.env);
            expect(rogueRun.status, rogueRun.stderr).toBe(0);
            expect(rogueRun.stderr).toContain('Cached apt archives failed verification; refreshing from Ubuntu mirrors');
            expect(existsSync(join(cacheDir, 'rogue_1.0_amd64.deb'))).toBe(false);

            // 5. Offline apt-get install failure falls back to mirror refresh.
            writeFileSync(harness.logFile, '');
            const offlineFailRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], {
                ...harness.env,
                FAKE_APT_FAIL_OFFLINE: '1',
            });
            expect(offlineFailRun.status, offlineFailRun.stderr).toBe(0);
            expect(offlineFailRun.stderr).toContain('Cached apt install failed; refreshing package archives from Ubuntu mirrors');
            expect(readFileSync(harness.logFile, 'utf8')).toContain('ACTION=update');
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });
});
