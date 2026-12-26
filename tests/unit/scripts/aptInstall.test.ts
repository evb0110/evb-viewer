import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdtempSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';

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
        env: { ...process.env, ...env },
    });
}

function createFakeAptHarness(root: string) {
    const binDir = join(root, 'bin');
    const stateDir = join(root, 'state');
    const aptEtcDir = join(root, 'etc-apt');
    const logFile = join(stateDir, 'apt.log');
    mkdirSync(binDir, { recursive: true });
    mkdirSync(stateDir, { recursive: true });
    mkdirSync(join(aptEtcDir, 'sources.list.d'), { recursive: true });
    mkdirSync(join(aptEtcDir, 'apt.conf.d'), { recursive: true });
    writeFileSync(
        join(aptEtcDir, 'sources.list.d', 'ubuntu.sources'),
        ['Types: deb', 'URIs: http://archive.ubuntu.com/ubuntu/', 'Suites: resolute', 'Components: main', ''].join('\n'),
    );

    const writeShim = (name: string, body: string) => {
        const target = join(binDir, name);
        writeFileSync(target, `#!/usr/bin/env bash\nset -euo pipefail\n${body}\n`);
        chmodSync(target, 0o755);
    };

    writeShim('id', 'if [ "${1:-}" = "-u" ]; then echo 1000; else /usr/bin/id "$@"; fi');
    writeShim('dpkg', 'if [ "${1:-}" = "--print-architecture" ]; then echo "${FAKE_APT_ARCH:-amd64}"; else exit 1; fi');
    writeShim('sleep', 'exit 0');
    // FAKE_APT_SLOW_MIRROR answers a small file first, but a large file does not
    // finish within the limit. The other mirrors answer later and finish both.
    writeShim(
        'timeout',
        [
            'shift',
            'if [[ "${1:-}" == "/usr/lib/apt/apt-helper" ]]; then',
            '  if [ -z "${FAKE_APT_SLOW_MIRROR:-}" ]; then exit 1; fi',
            '  if [[ "$3" != "$FAKE_APT_SLOW_MIRROR"* ]]; then exec /bin/sleep 0.3; fi',
            '  if [[ "$3" == */InRelease ]]; then exit 0; else exit 124; fi',
            'fi',
            'exec "$@"',
        ].join('\n'),
    );
    writeShim(
        'sudo',
        [
            'case "${1:-}" in',
            '  tee)',
            '    printf "SUDO_TEE=%s\\n" "${2:-}" >> "$FAKE_APT_LOG"',
            '    if [[ "${2:-}" == "$EVB_APT_ETC_DIR"/* ]]; then',
            '      content=$(cat)',
            '      printf "%s\\n" "$content" > "${2}"',
            '      printf "%s\\n" "$content" >> "$FAKE_APT_LOG"',
            '    else',
            '      cat >> "$FAKE_APT_LOG"',
            '    fi',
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
            'no_upgrade=0',
            'unsafe_io=0',
            'skip_pre_install=0',
            'skip_post_invoke=0',
            'args=("$@")',
            'index=0',
            'while [ "$index" -lt "${#args[@]}" ]; do',
            '  arg="${args[$index]}"',
            '  case "$arg" in',
            '    -c)',
            '      index=$((index + 1))',
            '      conf="${args[$index]}"',
            '      if [ -f "$conf" ] && grep -Fq "#clear DPkg::Pre-Install-Pkgs;" "$conf"; then skip_pre_install=1; fi',
            '      if [ -f "$conf" ] && grep -Fq "#clear DPkg::Post-Invoke;" "$conf"; then skip_post_invoke=1; fi',
            '      ;;',
            '    -o)',
            '      index=$((index + 1))',
            '      opt="${args[$index]}"',
            '      case "$opt" in',
            '        Dir::Cache::archives=*) archive_dir="${opt#Dir::Cache::archives=}" ;;',
            '        Dir::Etc::sourcelist=*) sourcelist="${opt#Dir::Etc::sourcelist=}" ;;',
            '        Dir::Etc::sourceparts=*) sourceparts="${opt#Dir::Etc::sourceparts=}" ;;',
            '        Dpkg::Options::=--force-unsafe-io) unsafe_io=1 ;;',
            '        DPkg::Pre-Install-Pkgs::=) skip_pre_install=1 ;;',
            '        DPkg::Post-Invoke::=) skip_post_invoke=1 ;;',
            '      esac',
            '      ;;',
            '    update|autoclean|install)',
            '      action="$arg"',
            '      ;;',
            '    --download-only) download_only=1 ;;',
            '    --no-download) no_download=1 ;;',
            '    --no-upgrade) no_upgrade=1 ;;',
            '  esac',
            '  index=$((index + 1))',
            'done',
            'source_uri=""',
            'if [ -n "$sourceparts" ] && [ -f "$sourceparts/ubuntu.sources" ]; then',
            '  source_uri=$(sed -n "s/^URIs: //p" "$sourceparts/ubuntu.sources" | head -n 1)',
            'fi',
            'printf "%s\\n" "ACTION=${action} DOWNLOAD_ONLY=${download_only} NO_DOWNLOAD=${no_download} NO_UPGRADE=${no_upgrade} UNSAFE_IO=${unsafe_io} SKIP_PRE=${skip_pre_install} SKIP_POST=${skip_post_invoke} NEEDRESTART_SUSPEND=${NEEDRESTART_SUSPEND:-} NEEDRESTART_MODE=${NEEDRESTART_MODE:-} SOURCELIST=${sourcelist} SOURCEPARTS=${sourceparts} SOURCE_URI=${source_uri} ARCHIVE=${archive_dir}" >> "$FAKE_APT_LOG"',
            'case "$action" in',
            '  update)',
            '    first_mirror=$(head -n 1 "$EVB_APT_ETC_DIR/apt-mirrors.txt" 2>/dev/null | cut -f 1 || true)',
            '    printf "UPDATE_FIRST_MIRROR=%s\\n" "$first_mirror" >> "$FAKE_APT_LOG"',
            '    if [ -n "$first_mirror" ] && [ "$first_mirror" = "${FAKE_APT_FAIL_UPDATE_ON:-}" ]; then exit 124; fi',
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
        aptEtcDir,
        env: {
            EVB_APT_ETC_DIR: aptEtcDir,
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
        expect(groups).toContain('pdf-xdotool');
        expect(groups).toContain('chromium-pdf');
        expect(groups).not.toContain('chromium-poppler');
        expect(groups).not.toContain('chromium-pdf-ffmpeg');
        expect(groups).not.toContain('pdf-ffmpeg-xdotool');

        const xdotoolManifest = runAptInstall(['--print-group-manifest', 'pdf-xdotool']);
        expect(xdotoolManifest.status, xdotoolManifest.stderr).toBe(0);
        expect(xdotoolManifest.stdout.trim().split('\n')).toEqual(['poppler-utils', 'qpdf', 'xdotool']);

        expect(groups).not.toContain('scan-cleanup-oracles');
        const aptScript = readFileSync(aptInstallPath, 'utf8');
        expect(aptScript).not.toContain('http://mirrors.mit.edu/ubuntu/');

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

        const setupAction = parseYaml(readFileSync(setupCiEnvPath, 'utf8')) as unknown as {
            runs: { steps: IWorkflowStep[] };
        };
        const keyStep = setupAction.runs.steps.find(({ id }) => id === 'apt_cache_key');
        const cacheStep = setupAction.runs.steps.find(({ id }) => id === 'apt-debs');
        const installStep = setupAction.runs.steps.find(({ name }) => name === 'Install Ubuntu package group');
        const finishStepIndex = setupAction.runs.steps.findIndex(({ name }) => name === 'Finish installing Ubuntu package group');
        const saveAptIndex = setupAction.runs.steps.findIndex(({ name }) => name === 'Save Ubuntu package archives on main');
        const installDepsIndex = setupAction.runs.steps.findIndex(({ name }) => name === 'Install dependencies');
        const installAptIndex = setupAction.runs.steps.findIndex(({ name }) => name === 'Install Ubuntu package group');

        expect(keyStep?.run).toContain('scripts/ci/apt-install.sh --print-group-manifest "$APT_GROUP"');
        expect(installStep?.run).toContain('scripts/ci/apt-install.sh --cache-dir .cache/apt-debs --package-group "$APT_GROUP"');
        expect(installAptIndex).toBeGreaterThan(-1);
        expect(installAptIndex).toBeLessThan(installDepsIndex);
        expect(finishStepIndex).toBeGreaterThan(installDepsIndex);
        expect(finishStepIndex).toBeLessThan(saveAptIndex);
        expect(installStep?.env?.RUN_IN_BACKGROUND).toContain("inputs.install-dependencies == 'true'");
        const installDepsStep = setupAction.runs.steps[installDepsIndex];
        expect(installDepsStep?.run).toContain('--prefer-offline');
        const prepareNuxtStep = setupAction.runs.steps.find(({ name }) => name === 'Prepare Nuxt types and workspace config');
        expect(prepareNuxtStep?.run).toContain('pnpm exec nuxi prepare');
        expect(prepareNuxtStep?.run).toContain('pnpm --dir landing exec nuxt prepare');
        expect(prepareNuxtStep?.run).toContain('wait');

        const cacheKey = cacheStep?.with?.key ?? '';
        expect(cacheKey).not.toContain('.github/actions/setup-ci-env/action.yml');
        expect(cacheKey).toContain('${{ runner.os }}');
        expect(cacheKey).toContain('${{ runner.arch }}');
        expect(cacheKey).toContain('${{ steps.apt_cache_key.outputs.ubuntu_release }}');
        expect(cacheKey).toContain('${{ steps.apt_cache_key.outputs.image_version }}');
        expect(cacheKey).toContain('${{ inputs.ubuntu-package-group }}');
        expect(cacheKey).toContain('${{ steps.apt_cache_key.outputs.group_digest }}');
        expect(cacheKey).toContain("hashFiles('scripts/ci/apt-install.sh')");

        const ciWorkflow = parseYaml(readFileSync(ciWorkflowPath, 'utf8')) as unknown as {
            jobs: Record<string, { steps?: IWorkflowStep[] }>;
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

        const nightlyWorkflow = parseYaml(readFileSync(nightlyWorkflowPath, 'utf8')) as unknown as {
            jobs: Record<
                string,
                {
                    if?: string;
                    needs?: string | string[];
                    strategy?: { matrix?: { group?: string[] | string } };
                    steps?: IWorkflowStep[];
                }
            >;
        };
        const checkCachesJob = nightlyWorkflow.jobs.check_ubuntu_dependency_caches;
        const checkCachesRun = checkCachesJob?.steps?.find(({ id }) => id === 'check')?.run ?? '';
        expect(checkCachesRun).toContain('scripts/ci/apt-install.sh --list-groups');
        expect(checkCachesRun).toContain('if [ "$WARM_CACHES_ONLY" != "true" ] && [ "$group" = "pdf-poppler" ]; then');
        expect(checkCachesRun).toContain('pnpm-store-v2-');
        expect(checkCachesRun).toContain('playwright-chromium-v2-');

        const warmerJob = nightlyWorkflow.jobs.warm_ubuntu_dependency_caches;
        expect(warmerJob?.needs).toBe('check_ubuntu_dependency_caches');
        expect(warmerJob?.strategy?.matrix?.group).toBe('${{ fromJSON(needs.check_ubuntu_dependency_caches.outputs.missing_groups) }}');
        const scanHeavySetupStep = nightlyWorkflow.jobs.nightly_scan_cleanup_heavy?.steps?.find(
            ({ uses }) => uses === './.github/actions/setup-ci-env',
        );
        expect(scanHeavySetupStep?.with?.['ubuntu-package-group']).toBe('pdf-poppler');
        const warmerSetupStep = warmerJob?.steps?.find(({ uses }) => uses === './.github/actions/setup-ci-env');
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

    it.each([
        {
            name: 'does not start on a mirror that answers fast but loads slowly',
            env: { FAKE_APT_SLOW_MIRROR: 'http://mirrors.mit.edu/ubuntu-ports/' },
            failingMirror: 'http://mirrors.mit.edu/ubuntu-ports/',
            updates: [expect.not.stringContaining('mirrors.mit.edu')],
        },
        {
            name: 'starts the second attempt on another mirror than the one that failed',
            env: {},
            failingMirror: 'http://ports.ubuntu.com/ubuntu-ports/',
            updates: ['http://ports.ubuntu.com/ubuntu-ports/', 'http://mirrors.mit.edu/ubuntu-ports/'],
        },
    ])('$name', ({ env, failingMirror, updates }) => {
        const root = mkdtempSync(join(tmpdir(), 'evb-apt-mirrors-'));
        try {
            const harness = createFakeAptHarness(root);
            const result = runAptInstall(['qpdf'], {
                ...harness.env,
                ...env,
                FAKE_APT_ARCH: 'arm64',
                FAKE_APT_FAIL_UPDATE_ON: failingMirror,
            });
            expect(result.status, result.stderr).toBe(0);
            const started = [...readFileSync(harness.logFile, 'utf8').matchAll(/^UPDATE_FIRST_MIRROR=(.*)$/gmu)].map((match) => match[1]);
            expect(started).toEqual(updates);
        } finally {
            removeTemporaryDirectorySync(root);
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
            expect(retryLog).toContain(
                'ACTION=install DOWNLOAD_ONLY=0 NO_DOWNLOAD=1 NO_UPGRADE=1 UNSAFE_IO=1 SKIP_PRE=1 SKIP_POST=1 NEEDRESTART_SUSPEND=1 NEEDRESTART_MODE=l',
            );
            expect(readdirSync(cacheDir).sort()).toEqual(['a_1.0_amd64.deb', 'b_1.0_amd64.deb', 'checksums.sha256', 'packages.txt']);
            expect(readFileSync(join(cacheDir, 'packages.txt'), 'utf8').trim().split('\n')).toEqual(['poppler-utils', 'qpdf']);

            // 2. Second invocation hits the verified offline cache without calling apt-get update.
            writeFileSync(harness.logFile, '');
            const hitRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], harness.env);
            expect(hitRun.status, hitRun.stderr).toBe(0);
            const hitLog = readFileSync(harness.logFile, 'utf8');
            expect(hitLog).not.toContain('ACTION=update');
            expect(hitLog).toContain(
                'ACTION=install DOWNLOAD_ONLY=0 NO_DOWNLOAD=0 NO_UPGRADE=1 UNSAFE_IO=1 SKIP_PRE=1 SKIP_POST=1 NEEDRESTART_SUSPEND=1 NEEDRESTART_MODE=l SOURCELIST=',
            );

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

    it('supports signed Ubuntu snapshot URLs and fail-closed pinned closure manifests', () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-apt-snapshot-test-'));
        try {
            const cacheDir = join(root, 'cache');
            const manifestPath = join(root, 'pdf-closure.sha256');
            const harness = createFakeAptHarness(root);

            const shaA = createHash('sha256').update('pkg-a-bytes').digest('hex');
            const shaB = createHash('sha256').update('pkg-b-bytes').digest('hex');
            writeFileSync(
                manifestPath,
                ['# Pinned pdf .deb closure', `${shaA}  a_1.0_amd64.deb`, `${shaB}  b_1.0_amd64.deb`, ''].join('\n'),
            );

            // 1. Rejects non-HTTPS or malformed snapshot URLs.
            const invalidUrlRun = runAptInstall(['--configure-only'], {
                ...harness.env,
                EVB_APT_SNAPSHOT_URL: 'http://snapshot.ubuntu.com/ubuntu/20261201T000000Z',
            });
            expect(invalidUrlRun.status).toBe(2);
            expect(invalidUrlRun.stderr).toContain('Invalid EVB_APT_SNAPSHOT_URL');

            // 2. Valid HTTPS snapshot URL configures Check-Valid-Until=false and skips mirror probing.
            const snapshotUrl = 'https://snapshot.ubuntu.com/ubuntu/20261201T000000Z';
            const coldRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf', '--verify-closure-manifest', manifestPath], {
                ...harness.env,
                EVB_APT_SNAPSHOT_URL: snapshotUrl,
            });
            expect(coldRun.status, coldRun.stderr).toBe(0);
            expect(coldRun.stderr).toContain(`Using signed Ubuntu snapshot repository: ${snapshotUrl}/`);
            const coldLog = readFileSync(harness.logFile, 'utf8');
            expect(coldLog).toContain('Acquire::Check-Valid-Until "false";');
            expect(coldLog).not.toContain('apt-mirrors.txt');
            expect(coldLog).toContain(`SOURCE_URI=${snapshotUrl}/`);

            // 3. Warm cache hit with matching snapshot URL stays offline and passes pinned closure verification.
            writeFileSync(harness.logFile, '');
            const warmRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf', '--verify-closure-manifest', manifestPath], {
                ...harness.env,
                EVB_APT_SNAPSHOT_URL: snapshotUrl,
            });
            expect(warmRun.status, warmRun.stderr).toBe(0);
            expect(readFileSync(harness.logFile, 'utf8')).not.toContain('ACTION=update');

            // 3b. Switching snapshot URL invalidates the warm cache and regenerates APT's source URI from pristine backup.
            const differentSnapshotUrl = 'https://snapshot.ubuntu.com/ubuntu/20261208T000000Z';
            writeFileSync(harness.logFile, '');
            const switchedSnapshotRun = runAptInstall(
                ['--cache-dir', cacheDir, '--package-group', 'pdf', '--verify-closure-manifest', manifestPath],
                {
                    ...harness.env,
                    EVB_APT_SNAPSHOT_URL: differentSnapshotUrl,
                },
            );
            expect(switchedSnapshotRun.status, switchedSnapshotRun.stderr).toBe(0);
            expect(switchedSnapshotRun.stderr).toContain(`Using signed Ubuntu snapshot repository: ${differentSnapshotUrl}/`);
            const switchedLog = readFileSync(harness.logFile, 'utf8');
            expect(switchedLog).toContain('ACTION=update');
            expect(switchedLog).toContain(`SOURCE_URI=${differentSnapshotUrl}/`);

            // 3c. Switching from snapshot back to live mirrors regenerates mirror+file URI from pristine backup.
            writeFileSync(harness.logFile, '');
            const backToMirrorsRun = runAptInstall(['--cache-dir', cacheDir, '--package-group', 'pdf'], harness.env);
            expect(backToMirrorsRun.status, backToMirrorsRun.stderr).toBe(0);
            const backToMirrorsLog = readFileSync(harness.logFile, 'utf8');
            expect(backToMirrorsLog).toContain('ACTION=update');
            expect(backToMirrorsLog).toContain(`SOURCE_URI=mirror+file:${harness.aptEtcDir}/apt-mirrors.txt`);

            // 3d. A pre-existing mirror+file URI without backup and ubuntu*.list files both switch cleanly to snapshot mode.
            removeTemporaryDirectorySync(join(harness.aptEtcDir, 'evb-sources-orig'));
            writeFileSync(
                join(harness.aptEtcDir, 'sources.list.d', 'ubuntu.list'),
                'deb http://archive.ubuntu.com/ubuntu/ resolute main\n',
            );
            writeFileSync(harness.logFile, '');
            const upgradeSnapshotRun = runAptInstall(
                ['--cache-dir', cacheDir, '--package-group', 'pdf', '--verify-closure-manifest', manifestPath],
                {
                    ...harness.env,
                    EVB_APT_SNAPSHOT_URL: differentSnapshotUrl,
                },
            );
            expect(upgradeSnapshotRun.status, upgradeSnapshotRun.stderr).toBe(0);
            expect(readFileSync(harness.logFile, 'utf8')).toContain(`SOURCE_URI=${differentSnapshotUrl}/`);
            expect(readFileSync(join(harness.aptEtcDir, 'sources.list.d', 'ubuntu.list'), 'utf8')).toContain(
                `deb ${differentSnapshotUrl}/ resolute main`,
            );

            // 4. Corrupting a cached .deb with --verify-closure-manifest fails closed without refreshing.
            writeFileSync(join(cacheDir, 'a_1.0_amd64.deb'), 'tampered-bytes');
            writeFileSync(harness.logFile, '');
            const tamperWarmRun = runAptInstall(
                ['--cache-dir', cacheDir, '--package-group', 'pdf', '--verify-closure-manifest', manifestPath],
                {
                    ...harness.env,
                    EVB_APT_SNAPSHOT_URL: differentSnapshotUrl,
                },
            );
            expect(tamperWarmRun.status).toBe(1);
            expect(tamperWarmRun.stderr).toContain('Cached apt archives failed pinned closure verification; failing closed');
            expect(readFileSync(harness.logFile, 'utf8')).not.toContain('ACTION=update');

            // 5. Cold download mismatching the pinned closure manifest fails closed without populating cache.
            const freshCacheDir = join(root, 'fresh-cache');
            const badManifestPath = join(root, 'bad.sha256');
            writeFileSync(badManifestPath, `${'0'.repeat(64)}  a_1.0_amd64.deb\n${shaB}  b_1.0_amd64.deb\n`);
            const badColdRun = runAptInstall(
                ['--cache-dir', freshCacheDir, '--package-group', 'pdf', '--verify-closure-manifest', badManifestPath],
                {
                    ...harness.env,
                    EVB_APT_SNAPSHOT_URL: snapshotUrl,
                },
            );
            expect(badColdRun.status).toBe(1);
            expect(badColdRun.stderr).toContain('Downloaded apt archives failed pinned closure verification; failing closed');
            expect(existsSync(join(freshCacheDir, 'packages.txt'))).toBe(false);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });
});
