import {
    CANONICAL_REPOSITORY,
    decideOffloadRoute,
    dispatchOffloadWorkflow,
    GITHUB_PRO_CONCURRENCY_BUDGET,
    parseGhaOffloadArgs,
    parsePaginatedJsonObjects,
    probeRepoActionsConcurrency,
    pullVerifiedArtifact,
    validateLaneRequest,
    verifyGitReadyForOffload,
    type ICommandResult,
    type IFleetPolicySnapshot,
    type IGhaConcurrencySnapshot,
    type ILocalHostCapacity,
    type TCommandRunner,
} from '@scripts/ci/ghaOffload';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import * as v from 'valibot';
import { afterEach, describe, expect, it } from 'vitest';
import { parse } from 'yaml';
import { listEsbuildOnlyBrowserSpecs, listNuxtAppBrowserSpecs } from '@scripts/lib/browser-integration-shards.mjs';
import { resolveOffloadE2EPlan } from '@scripts/ci/resolve-offload-e2e-plan.mjs';

const SAMPLE_SHA = 'a'.repeat(40);
const OTHER_SHA = 'b'.repeat(40);

function makeConcurrency(overrides: Partial<IGhaConcurrencySnapshot> = {}): IGhaConcurrencySnapshot {
    return {
        repository: CANONICAL_REPOSITORY,
        scope: 'repository-heuristic',
        activeRuns: 1,
        activeTotalJobs: 4,
        activeMacosJobs: 0,
        runningTotalJobs: 4,
        queuedTotalJobs: 0,
        accountTotalCap: GITHUB_PRO_CONCURRENCY_BUDGET.accountTotalCap,
        accountMacosCap: GITHUB_PRO_CONCURRENCY_BUDGET.accountMacosCap,
        offloadMaxActiveTotalJobs: GITHUB_PRO_CONCURRENCY_BUDGET.offloadMaxActiveTotalJobs,
        offloadMaxActiveMacosJobs: GITHUB_PRO_CONCURRENCY_BUDGET.offloadMaxActiveMacosJobs,
        ...overrides,
    };
}

function makeLocalHost(overrides: Partial<ILocalHostCapacity> = {}): ILocalHostCapacity {
    return {
        host: 'macos',
        admitHeavy: true,
        lanes: 0,
        laneLimit: 2,
        load: 2.5,
        cpus: 11,
        headroomGib: 18,
        reasons: [],
        ...overrides,
    };
}

function makeFleetPolicy(overrides: Partial<IFleetPolicySnapshot> = {}): IFleetPolicySnapshot {
    return {
        heavyPaused: false,
        hosts: {
            macos: { mode: 'auto', policyMode: 'auto', cap: null, availability: 'online', heavyPaused: false },
            bgk: { mode: 'auto', policyMode: 'auto', cap: null, availability: 'online', heavyPaused: false },
            'bgk-win11': { mode: 'auto', policyMode: 'auto', cap: 1, availability: 'online', heavyPaused: false },
            vps: { mode: 'auto', policyMode: 'auto', cap: null, availability: 'online', heavyPaused: false },
            kubuntu: { mode: 'pause', policyMode: 'pause', cap: null, availability: 'online', heavyPaused: false },
        },
        ...overrides,
    };
}

describe('ghaOffload CLI parsing and validation', () => {
    it('parses status, recommend, dispatch, and pull subcommands', () => {
        expect(parseGhaOffloadArgs(['status', '--json'])).toEqual({ kind: 'status', json: true });

        expect(parseGhaOffloadArgs(['recommend', '--lane', 'desktop-build', '--target=win-arm64', '--benchmark', '--json'])).toEqual({
            kind: 'recommend',
            lane: 'desktop-build',
            target: 'win-arm64',
            suite: 'default',
            filter: '',
            runEmulator: false,
            benchmark: true,
            visibleUi: false,
            privateData: false,
            json: true,
        });

        expect(
            parseGhaOffloadArgs([
                'dispatch',
                '--lane',
                'android-build',
                '--run-emulator',
                '--ref',
                'feat/test-branch',
                '--download',
                '.devkit/out',
            ]),
        ).toEqual({
            kind: 'dispatch',
            lane: 'android-build',
            target: 'default',
            suite: 'default',
            filter: '',
            runEmulator: true,
            ref: 'feat/test-branch',
            wait: true,
            downloadDir: '.devkit/out',
            json: false,
        });

        expect(
            parseGhaOffloadArgs(['pull', '--run', '12345', '--artifact', 'offload-desktop-x86_64-unknown-linux-gnu', '--sha', SAMPLE_SHA]),
        ).toEqual({
            kind: 'pull',
            runId: 12345,
            artifactName: 'offload-desktop-x86_64-unknown-linux-gnu',
            expectedSha: SAMPLE_SHA,
            outDir: null,
            json: false,
        });
    });

    it('rejects invalid lane, target, suite, and filter combinations', () => {
        expect(() =>
            validateLaneRequest({
                lane: 'windows-check',
                target: 'win-arm64',
                suite: 'default',
                filter: '',
                runEmulator: false,
            }),
        ).toThrow(/desktop-build --target win-arm64/u);

        expect(() =>
            validateLaneRequest({
                lane: 'e2e-targeted',
                target: 'default',
                suite: 'default',
                filter: '',
                runEmulator: false,
            }),
        ).toThrow(/not supported by lane "e2e-targeted"/u);

        expect(() =>
            validateLaneRequest({
                lane: 'e2e-targeted',
                target: 'default',
                suite: 'electron-e2e',
                filter: '',
                runEmulator: false,
            }),
        ).toThrow(/requires --filter/u);

        expect(() =>
            validateLaneRequest({
                lane: 'e2e-targeted',
                target: 'default',
                suite: 'electron-e2e',
                filter: 'e2e-visible-window',
                runEmulator: false,
            }),
        ).toThrow(/Visible-window/u);

        expect(() =>
            validateLaneRequest({
                lane: 'rust-native',
                target: 'default',
                suite: 'default',
                filter: '--all-targets',
                runEmulator: false,
            }),
        ).toThrow(/leading flags are forbidden/u);

        expect(() =>
            validateLaneRequest({
                lane: 'windows-check',
                target: 'default',
                suite: 'default',
                filter: 'tests/unit/../secret.test.ts',
                runEmulator: false,
            }),
        ).toThrow(/path traversal/u);

        expect(() =>
            validateLaneRequest({
                lane: 'rust-native',
                target: 'default',
                suite: 'default',
                filter: '',
                runEmulator: true,
            }),
        ).toThrow(/only supported with --lane android-build/u);
    });
});

describe('ghaOffload paginated concurrency probing', () => {
    it('parses concatenated paginated JSON and counts running, queued, and macOS jobs', () => {
        const multiPage = '{"workflow_runs":[{"id":1}]}\n{"workflow_runs":[{"id":2}]}';
        expect(parsePaginatedJsonObjects(multiPage)).toHaveLength(2);

        const runner: TCommandRunner = (_cmd, args): ICommandResult => {
            const endpoint = args[2] ?? '';
            if (endpoint.includes('status=in_progress')) {
                return {
                    status: 0,
                    stdout: JSON.stringify({
                        workflow_runs: [
                            { id: 101, status: 'in_progress', conclusion: null, head_sha: SAMPLE_SHA, html_url: 'https://example/101' },
                        ],
                    }),
                    stderr: '',
                };
            }
            if (endpoint.includes('status=queued')) {
                return {
                    status: 0,
                    stdout: JSON.stringify({
                        workflow_runs: [
                            { id: 102, status: 'queued', conclusion: null, head_sha: SAMPLE_SHA, html_url: 'https://example/102' },
                        ],
                    }),
                    stderr: '',
                };
            }
            if (endpoint.includes('/runs/101/jobs')) {
                const page1 = JSON.stringify({
                    jobs: [
                        { id: 1, name: 'Lint', status: 'completed', labels: ['ubuntu-26.04'], runner_name: 'gh-1' },
                        { id: 2, name: 'Rust (other)', status: 'in_progress', labels: ['ubuntu-26.04'], runner_name: 'gh-2' },
                        { id: 3, name: 'Desktop Native (macos)', status: 'in_progress', labels: ['macos-15'], runner_name: 'mac-1' },
                    ],
                });
                const page2 = JSON.stringify({
                    jobs: [{ id: 4, name: 'Electron E2E', status: 'queued', labels: ['ubuntu-26.04'], runner_name: null }],
                });
                return { status: 0, stdout: `${page1}\n${page2}`, stderr: '' };
            }
            if (endpoint.includes('/runs/102/jobs')) {
                // Freshly queued run before GitHub expands jobs still counts as 1 queued job.
                return { status: 0, stdout: JSON.stringify({ jobs: [] }), stderr: '' };
            }
            return { status: 1, stdout: '', stderr: `unexpected ${endpoint}` };
        };

        const snapshot = probeRepoActionsConcurrency(runner);
        expect(snapshot.activeRuns).toBe(2);
        expect(snapshot.runningTotalJobs).toBe(2);
        expect(snapshot.queuedTotalJobs).toBe(2);
        expect(snapshot.activeTotalJobs).toBe(4);
        expect(snapshot.activeMacosJobs).toBe(1);
    });
});

describe('ghaOffload route decisions', () => {
    it('always keeps private, benchmark, and visible-ui workloads local even when fleet is saturated', () => {
        const request = validateLaneRequest({
            lane: 'rust-native',
            target: 'default',
            suite: 'default',
            filter: '',
            runEmulator: false,
        });
        const saturated = makeLocalHost({ admitHeavy: false, reasons: ['lanes 1 >= cap 1'] });
        for (const flags of [
            { benchmark: true, visibleUi: false, privateData: false },
            { benchmark: false, visibleUi: true, privateData: false },
            { benchmark: false, visibleUi: false, privateData: true },
        ]) {
            const decision = decideOffloadRoute({
                request,
                flags,
                localHost: saturated,
                fleetPolicy: makeFleetPolicy({ heavyPaused: true }),
                concurrency: makeConcurrency(),
            });
            expect(decision.action).toBe('local');
        }
    });

    it('routes missing-toolchain targets to GHA when budget allows and waits when full', () => {
        const request = validateLaneRequest({
            lane: 'desktop-build',
            target: 'win-arm64',
            suite: 'default',
            filter: '',
            runEmulator: false,
        });
        const ghaDecision = decideOffloadRoute({
            request,
            flags: { benchmark: false, visibleUi: false, privateData: false },
            localHost: makeLocalHost({ admitHeavy: true }),
            fleetPolicy: makeFleetPolicy(),
            concurrency: makeConcurrency({ activeTotalJobs: 10 }),
        });
        expect(ghaDecision.action).toBe('gha');

        const waitDecision = decideOffloadRoute({
            request,
            flags: { benchmark: false, visibleUi: false, privateData: false },
            localHost: makeLocalHost({ admitHeavy: true }),
            fleetPolicy: makeFleetPolicy(),
            concurrency: makeConcurrency({ activeTotalJobs: 20 }),
        });
        expect(waitDecision.action).toBe('wait');
        expect(waitDecision.budgetOk).toBe(false);
    });

    it('routes local when idle and GHA when saturated for portable lanes', () => {
        const request = validateLaneRequest({
            lane: 'rust-native',
            target: 'default',
            suite: 'default',
            filter: 'evb-djvu',
            runEmulator: false,
        });
        const idle = decideOffloadRoute({
            request,
            flags: { benchmark: false, visibleUi: false, privateData: false },
            localHost: makeLocalHost({ admitHeavy: true }),
            fleetPolicy: makeFleetPolicy(),
            concurrency: makeConcurrency({ activeTotalJobs: 4 }),
        });
        expect(idle.action).toBe('local');

        const saturated = decideOffloadRoute({
            request,
            flags: { benchmark: false, visibleUi: false, privateData: false },
            localHost: makeLocalHost({ admitHeavy: false, reasons: ['lanes 1 >= cap 1'] }),
            fleetPolicy: makeFleetPolicy(),
            concurrency: makeConcurrency({ activeTotalJobs: 4 }),
        });
        expect(saturated.action).toBe('gha');

        // Live fleet placement overrides Mac-only saturation when a Linux worker (e.g. vps) has headroom.
        const remoteHeadroom = decideOffloadRoute({
            request,
            flags: { benchmark: false, visibleUi: false, privateData: false },
            localHost: makeLocalHost({ admitHeavy: false, reasons: ['lanes 1 >= cap 1'] }),
            fleetPolicy: makeFleetPolicy(),
            fleetPlan: { hosts: ['vps'], detail: 'auto r9, recommend vps | vps 0.16 load/cpu, 15.0 GiB free warm' },
            concurrency: makeConcurrency({ activeTotalJobs: 4 }),
        });
        expect(remoteHeadroom.action).toBe('local');

        // When live fleet placement finds zero eligible hosts, offload to GHA if budget allows.
        const allFleetFull = decideOffloadRoute({
            request,
            flags: { benchmark: false, visibleUi: false, privateData: false },
            localHost: makeLocalHost({ admitHeavy: false, reasons: ['lanes 1 >= cap 1'] }),
            fleetPolicy: makeFleetPolicy(),
            fleetPlan: { hosts: [], detail: 'auto r9, recommend wait | bgk headroom 0.0 GiB | vps busy' },
            concurrency: makeConcurrency({ activeTotalJobs: 4 }),
        });
        expect(allFleetFull.action).toBe('gha');
    });

    it('protects the 2/5 macOS offload ceiling', () => {
        const request = validateLaneRequest({
            lane: 'macos-headless',
            target: 'default',
            suite: 'macos-print-dialog',
            filter: '',
            runEmulator: false,
        });
        const saturatedMac = makeLocalHost({ host: 'macos', admitHeavy: false, reasons: ['load'] });
        expect(
            decideOffloadRoute({
                request,
                flags: { benchmark: false, visibleUi: false, privateData: false },
                localHost: saturatedMac,
                fleetPolicy: makeFleetPolicy(),
                concurrency: makeConcurrency({ activeMacosJobs: 1 }),
            }).action,
        ).toBe('gha');

        expect(
            decideOffloadRoute({
                request,
                flags: { benchmark: false, visibleUi: false, privateData: false },
                localHost: saturatedMac,
                fleetPolicy: makeFleetPolicy(),
                concurrency: makeConcurrency({ activeMacosJobs: 2 }),
            }).action,
        ).toBe('wait');
    });

    it('does not hold a Windows run back for busy macOS runners', () => {
        const target = (name: 'win-x64' | 'macos-arm64') =>
            validateLaneRequest({ lane: 'desktop-build', target: name, suite: 'default', filter: '', runEmulator: false });
        const concurrency = makeConcurrency({ activeTotalJobs: 12, activeMacosJobs: 8 });
        const route = (name: 'win-x64' | 'macos-arm64') =>
            decideOffloadRoute({
                request: target(name),
                flags: { benchmark: false, visibleUi: false, privateData: false },
                localHost: makeLocalHost({ admitHeavy: false, reasons: ['load'] }),
                fleetPolicy: makeFleetPolicy(),
                concurrency,
            }).budgetOk;
        expect(route('win-x64')).toBe(true);
        expect(route('macos-arm64')).toBe(false);

        const run = {
            id: 7,
            workflow_run_id: 7,
            status: 'queued',
            conclusion: null,
            head_sha: SAMPLE_SHA,
            html_url: `https://github.com/${CANONICAL_REPOSITORY}/actions/runs/7`,
        };
        const dispatch = (name: 'win-x64' | 'macos-arm64') =>
            dispatchOffloadWorkflow({
                request: target(name),
                gitState: { branch: 'topic', headSha: SAMPLE_SHA, remoteSha: SAMPLE_SHA },
                concurrency,
                runCommand: () => ({ status: 0, stdout: JSON.stringify(run), stderr: '' }),
            });
        expect(dispatch('win-x64').runId).toBe(7);
        expect(() => dispatch('macos-arm64')).toThrow(/Refusing macOS/u);
    });
});

describe('ghaOffload git verification, dispatch, and provenance-checked pull', () => {
    const tempDirs: string[] = [];

    afterEach(() => {
        for (const dir of tempDirs.splice(0)) {
            rmSync(dir, { recursive: true, force: true });
        }
    });

    it('rejects dirty trees, main branch, and unpushed commits before dispatch', () => {
        const dirtyRunner: TCommandRunner = () => ({ status: 0, stdout: ' M AGENTS.md\n', stderr: '' });
        expect(() => verifyGitReadyForOffload('/tmp', null, dirtyRunner)).toThrow(/uncommitted edits/u);

        const mainRunner: TCommandRunner = (_cmd, args) => {
            if (args[0] === 'status') {
                return { status: 0, stdout: '', stderr: '' };
            }
            if (args[0] === 'branch') {
                return { status: 0, stdout: 'main\n', stderr: '' };
            }
            return { status: 0, stdout: '', stderr: '' };
        };
        expect(() => verifyGitReadyForOffload('/tmp', null, mainRunner)).toThrow(/refuses main\/master/u);

        const unpushedRunner: TCommandRunner = (_cmd, args) => {
            if (args[0] === 'status') {
                return { status: 0, stdout: '', stderr: '' };
            }
            if (args[0] === 'branch') {
                return { status: 0, stdout: 'feat/test\n', stderr: '' };
            }
            if (args[0] === 'rev-parse') {
                return { status: 0, stdout: `${SAMPLE_SHA}\n`, stderr: '' };
            }
            if (args[0] === 'ls-remote') {
                return { status: 0, stdout: '', stderr: '' };
            }
            return { status: 0, stdout: '', stderr: '' };
        };
        expect(() => verifyGitReadyForOffload('/tmp', null, unpushedRunner)).toThrow(/not pushed to origin/u);
    });

    it('dispatches with return_run_details=true, verifies head_sha, and enforces concurrency caps', () => {
        const request = validateLaneRequest({
            lane: 'desktop-build',
            target: 'linux-x64',
            suite: 'default',
            filter: '',
            runEmulator: false,
        });
        const gitState = { branch: 'feat/gpui', headSha: SAMPLE_SHA, remoteSha: SAMPLE_SHA };

        expect(() =>
            dispatchOffloadWorkflow({
                request,
                gitState,
                concurrency: makeConcurrency({ activeTotalJobs: 20 }),
                runCommand: () => ({ status: 0, stdout: '', stderr: '' }),
            }),
        ).toThrow(/offload cap/u);

        const calls: string[][] = [];
        const okRunner: TCommandRunner = (_cmd, args) => {
            calls.push([...args]);
            if (args[1] === '-X' && args[2] === 'POST') {
                return {
                    status: 0,
                    stdout: JSON.stringify({
                        workflow_run_id: 987654,
                        html_url: `https://github.com/${CANONICAL_REPOSITORY}/actions/runs/987654`,
                    }),
                    stderr: '',
                };
            }
            return {
                status: 0,
                stdout: JSON.stringify({
                    id: 987654,
                    status: 'queued',
                    conclusion: null,
                    head_sha: SAMPLE_SHA,
                    html_url: `https://github.com/${CANONICAL_REPOSITORY}/actions/runs/987654`,
                }),
                stderr: '',
            };
        };

        const dispatched = dispatchOffloadWorkflow({
            request,
            gitState,
            concurrency: makeConcurrency({ activeTotalJobs: 5 }),
            runCommand: okRunner,
        });
        expect(dispatched.runId).toBe(987654);
        expect(dispatched.expectedArtifactName).toBe('offload-desktop-x86_64-unknown-linux-gnu');
        expect(calls[0]).toContain('return_run_details=true');

        const mismatchRunner: TCommandRunner = (_cmd, args) => {
            if (args[1] === '-X') {
                return { status: 0, stdout: JSON.stringify({ workflow_run_id: 987655 }), stderr: '' };
            }
            return {
                status: 0,
                stdout: JSON.stringify({
                    id: 987655,
                    status: 'queued',
                    conclusion: null,
                    head_sha: OTHER_SHA,
                    html_url: `https://github.com/${CANONICAL_REPOSITORY}/actions/runs/987655`,
                }),
                stderr: '',
            };
        };
        expect(() =>
            dispatchOffloadWorkflow({
                request,
                gitState,
                concurrency: makeConcurrency({ activeTotalJobs: 5 }),
                runCommand: mismatchRunner,
            }),
        ).toThrow(/instead of expected/u);
    });

    it('rejects fork-produced artifacts and restores +x on verified Linux GPUI binary downloads', () => {
        const forkRunner: TCommandRunner = () => ({
            status: 0,
            stdout: JSON.stringify({
                id: 555,
                status: 'completed',
                conclusion: 'success',
                head_sha: SAMPLE_SHA,
                html_url: 'https://github.com/evb0110/evb-viewer/actions/runs/555',
                path: '.github/workflows/ci.yml',
                repository: { full_name: CANONICAL_REPOSITORY },
                head_repository: { full_name: 'attacker/evb-viewer' },
            }),
            stderr: '',
        });
        expect(() =>
            pullVerifiedArtifact({
                runId: 555,
                artifactName: 'evb-viewer-next-x86_64-unknown-linux-gnu',
                expectedSha: null,
                outDir: null,
                runCommand: forkRunner,
            }),
        ).toThrow(/fork-produced artifact/u);

        const outDir = mkdtempSync(path.join(tmpdir(), 'evb-offload-pull-'));
        tempDirs.push(outDir);
        const okRunner: TCommandRunner = (_cmd, args) => {
            if (args[0] === 'api' && args[1] === `repos/${CANONICAL_REPOSITORY}/actions/runs/777`) {
                return {
                    status: 0,
                    stdout: JSON.stringify({
                        id: 777,
                        status: 'completed',
                        conclusion: 'success',
                        head_sha: SAMPLE_SHA,
                        html_url: 'https://github.com/evb0110/evb-viewer/actions/runs/777',
                        path: '.github/workflows/offload.yml',
                        repository: { full_name: CANONICAL_REPOSITORY },
                        head_repository: { full_name: CANONICAL_REPOSITORY },
                    }),
                    stderr: '',
                };
            }
            if (args[0] === 'api' && args[2]?.includes('/runs/777/artifacts')) {
                return {
                    status: 0,
                    stdout: JSON.stringify({
                        artifacts: [{ id: 1, name: 'offload-desktop-x86_64-unknown-linux-gnu', expired: false, size_in_bytes: 12 }],
                    }),
                    stderr: '',
                };
            }
            if (args[0] === 'run' && args[1] === 'download') {
                const dest = args[args.indexOf('-D') + 1] ?? outDir;
                const binPath = path.join(dest, 'evb-viewer-next');
                writeFileSync(binPath, 'fake-elf-bin', { mode: 0o644 });
                return { status: 0, stdout: '', stderr: '' };
            }
            return { status: 1, stdout: '', stderr: `unexpected ${args.join(' ')}` };
        };

        const pulled = pullVerifiedArtifact({
            runId: 777,
            artifactName: null,
            expectedSha: SAMPLE_SHA,
            outDir,
            runCommand: okRunner,
        });
        expect(pulled.artifactName).toBe('offload-desktop-x86_64-unknown-linux-gnu');
        expect(pulled.files).toHaveLength(1);
        expect(pulled.files[0]?.sha256).toMatch(/^[0-9a-f]{64}$/u);
        expect(pulled.companionNote).toContain('evb-engine');
        if (process.platform !== 'win32') {
            expect(pulled.files[0]?.chmodApplied).toBe(true);
            expect(statSync(pulled.files[0]!.path).mode & 0o111).toBe(0o111);
        }
    });
});

const workflowSchema = v.object({
    on: v.record(v.string(), v.unknown()),
    permissions: v.record(v.string(), v.string()),
    concurrency: v.object({
        group: v.string(),
        'cancel-in-progress': v.boolean(),
    }),
    jobs: v.record(
        v.string(),
        v.object({
            if: v.optional(v.string()),
            'timeout-minutes': v.optional(v.number()),
            env: v.optional(v.record(v.string(), v.union([v.string(), v.number(), v.boolean()]))),
            steps: v.array(
                v.object({
                    uses: v.optional(v.string()),
                    with: v.optional(v.record(v.string(), v.unknown())),
                    run: v.optional(v.string()),
                }),
            ),
        }),
    ),
});

describe('offload.yml and ci.yml structural safety invariants', () => {
    it('enforces read-only caches, topic-branch guards, short retention, and no direct input interpolation in offload.yml', () => {
        const raw = readFileSync(path.resolve(process.cwd(), '.github/workflows/offload.yml'), 'utf8');
        const doc = v.parse(workflowSchema, parse(raw));

        expect(Object.keys(doc.on)).toEqual(['workflow_dispatch']);
        expect(doc.permissions).toEqual({ contents: 'read' });
        expect(doc.concurrency['cancel-in-progress']).toBe(true);

        for (const [jobId, job] of Object.entries(doc.jobs)) {
            expect(job['timeout-minutes'], `${jobId} timeout`).toBeDefined();
            const limit = jobId === 'installed_update_trial' ? 75 : jobId === 'desktop_build' ? 70 : 45;
            expect(job['timeout-minutes'] ?? 999, `${jobId} timeout <= ${limit}`).toBeLessThanOrEqual(limit);

            if (jobId !== 'reject_invalid_ref') {
                expect(job.if, `${jobId} guards canonical repo`).toContain(`github.repository == '${CANONICAL_REPOSITORY}'`);
                expect(job.if, `${jobId} guards branch ref`).toContain("github.ref_type == 'branch'");
                expect(job.if, `${jobId} rejects main`).toContain("github.ref != 'refs/heads/main'");
            }

            for (const step of job.steps) {
                if (step.uses) {
                    expect(step.uses, `${jobId} must never save Actions caches`).not.toMatch(/^actions\/cache\/save@/u);
                    if (step.uses.startsWith('Swatinem/rust-cache@')) {
                        expect(String(step.with?.['save-if']), `${jobId} rust-cache must be read-only`).toBe('false');
                    }
                    if (step.uses.startsWith('actions/upload-artifact@')) {
                        const retention = Number(step.with?.['retention-days']);
                        expect(retention, `${jobId} upload-artifact retention-days <= 2`).toBeGreaterThanOrEqual(1);
                        expect(retention, `${jobId} upload-artifact retention-days <= 2`).toBeLessThanOrEqual(2);
                    }
                }
                if (step.run) {
                    expect(step.run, `${jobId} must pass inputs via env, not run interpolation`).not.toMatch(/\$\{\{\s*inputs\./u);
                }
            }
        }
    });

    it('keeps installed_update_trial read-only across all five installed systems without optional service gates', () => {
        const raw = readFileSync(path.resolve(process.cwd(), '.github/workflows/offload.yml'), 'utf8');
        const trialSchema = v.object({
            jobs: v.object({
                installed_update_trial: v.object({
                    permissions: v.record(v.string(), v.string()),
                    strategy: v.object({
                        'fail-fast': v.boolean(),
                        matrix: v.object({
                            include: v.array(v.object({ system: v.string(), os: v.string(), suffix: v.string() })),
                        }),
                    }),
                    steps: v.array(
                        v.object({
                            id: v.optional(v.string()),
                            name: v.optional(v.string()),
                            if: v.optional(v.string()),
                            uses: v.optional(v.string()),
                            env: v.optional(v.record(v.string(), v.string())),
                            with: v.optional(v.record(v.string(), v.unknown())),
                            run: v.optional(v.string()),
                        }),
                    ),
                }),
            }),
        });
        const trial = v.parse(trialSchema, parse(raw)).jobs.installed_update_trial;
        expect(trial.permissions).toEqual({ actions: 'read', contents: 'read' });
        expect(trial.strategy).toEqual({
            'fail-fast': false,
            matrix: {
                include: [
                    { system: 'mac-arm64', os: 'macos-15', suffix: 'arm64.dmg' },
                    { system: 'win-x64', os: 'windows-2022', suffix: 'x64-setup.exe' },
                    { system: 'win-arm64', os: 'windows-11-arm', suffix: 'arm64-setup.exe' },
                    { system: 'linux-x64', os: 'ubuntu-22.04', suffix: 'amd64.deb' },
                    { system: 'linux-arm64', os: 'ubuntu-22.04-arm', suffix: 'arm64.deb' },
                ],
            },
        });
        expect(JSON.stringify(trial)).not.toContain('secrets.');
        const inputs = trial.steps.find((step) => step.id === 'inputs');
        expect(inputs?.env).toEqual({ GH_TOKEN: '${{ github.token }}' });
        expect(inputs?.run).not.toContain('evb-viewer.com');
        const check = trial.steps.find((step) => step.name === 'Check installed updates on a fresh account');
        expect(check?.env?.GH_TOKEN).toBeUndefined();
        expect(check?.env?.GITHUB_TOKEN).toBeUndefined();
        expect(check?.run).toContain('scripts/release/rehearsal/installedUpdate.mjs');
        expect(check?.run).not.toMatch(/\b\d+\.\d+\.\d+\b/u);
        const upload = trial.steps.find((step) => step.uses?.startsWith('actions/upload-artifact@'));
        expect(upload?.if).toBeUndefined();
        expect(upload?.with).toEqual({
            name: 'installed-update-${{ matrix.system }}-${{ github.run_attempt }}',
            path: 'evidence/${{ matrix.system }}.json',
            'if-no-files-found': 'error',
            'retention-days': 2,
        });
    });

    it('keeps desktop_native and offload desktop_build in sync and includes unit-policy for macOS policy tests', () => {
        const ciRaw = readFileSync(path.resolve(process.cwd(), '.github/workflows/ci.yml'), 'utf8');
        const offloadRaw = readFileSync(path.resolve(process.cwd(), '.github/workflows/offload.yml'), 'utf8');
        const jobStepSchema = v.object({
            uses: v.optional(v.string()),
            with: v.optional(v.record(v.string(), v.unknown())),
            run: v.optional(v.string()),
        });
        const ciDoc = v.parse(
            v.object({
                env: v.object({ NODE_VERSION: v.string() }),
                jobs: v.object({
                    desktop_native: v.object({
                        env: v.record(v.string(), v.string()),
                        steps: v.array(jobStepSchema),
                    }),
                    desktop_native_windows_exe: v.object({
                        env: v.record(v.string(), v.string()),
                        steps: v.array(jobStepSchema),
                    }),
                }),
            }),
            parse(ciRaw),
        );
        const offloadDoc = v.parse(
            v.object({
                env: v.object({ NODE_VERSION: v.string() }),
                jobs: v.object({
                    desktop_build: v.object({
                        env: v.record(v.string(), v.string()),
                        steps: v.array(jobStepSchema),
                    }),
                    macos_headless: v.object({
                        steps: v.array(jobStepSchema),
                    }),
                }),
            }),
            parse(offloadRaw),
        );

        expect(offloadDoc.env.NODE_VERSION).toBe(ciDoc.env.NODE_VERSION);

        const ciEnv = ciDoc.jobs.desktop_native.env;
        const ciWinExeEnv = ciDoc.jobs.desktop_native_windows_exe.env;
        const offloadEnv = offloadDoc.jobs.desktop_build.env;
        expect(ciEnv.CARGO_PROFILE_DEV_DEBUG).toBe('0');
        expect(ciWinExeEnv.CARGO_PROFILE_RELEASE_LTO).toBe('off');
        expect(ciWinExeEnv.CARGO_PROFILE_RELEASE_CODEGEN_UNITS).toBe('16');
        expect(offloadEnv.CARGO_PROFILE_DEV_DEBUG).toBe(ciEnv.CARGO_PROFILE_DEV_DEBUG);
        expect(offloadEnv.CARGO_PROFILE_RELEASE_LTO).toBe(ciWinExeEnv.CARGO_PROFILE_RELEASE_LTO);
        expect(offloadEnv.CARGO_PROFILE_RELEASE_CODEGEN_UNITS).toBe(ciWinExeEnv.CARGO_PROFILE_RELEASE_CODEGEN_UNITS);

        const ciCheckout = ciDoc.jobs.desktop_native.steps.find((step) => step.uses?.startsWith('actions/checkout@'));
        const offloadCheckout = offloadDoc.jobs.desktop_build.steps.find((step) => step.uses?.startsWith('actions/checkout@'));
        expect(offloadCheckout?.uses).toBe(ciCheckout?.uses);
        expect(String(offloadCheckout?.with?.['sparse-checkout'] ?? '').trim()).toBe(
            String(ciCheckout?.with?.['sparse-checkout'] ?? '').trim(),
        );

        const ciNode = ciDoc.jobs.desktop_native.steps.find((step) => step.uses?.startsWith('actions/setup-node@'));
        const offloadNode = offloadDoc.jobs.desktop_build.steps.find((step) => step.uses?.startsWith('actions/setup-node@'));
        expect(ciNode).toBeDefined();
        expect(offloadNode?.uses).toBe(ciNode?.uses);
        expect(offloadNode?.with).toEqual(ciNode?.with);

        const ciRustCache = ciDoc.jobs.desktop_native.steps.find((step) => step.uses === './.github/actions/setup-desktop-cargo-cache');
        const offloadRustCache = offloadDoc.jobs.desktop_build.steps.find(
            (step) => step.uses === './.github/actions/setup-desktop-cargo-cache',
        );
        expect(ciRustCache).toBeDefined();
        expect(offloadRustCache?.uses).toBe(ciRustCache?.uses);
        expect(offloadRustCache?.with?.profile).toBe(ciRustCache?.with?.profile);
        expect(offloadDoc.jobs.desktop_build.steps.some((step) => step.uses === './.github/actions/save-desktop-cargo-cache')).toBe(false);

        const uploadedNames = ciDoc.jobs.desktop_native_windows_exe.steps
            .filter((step) => step.uses?.startsWith('actions/upload-artifact@'))
            .map((step) => step.with?.name);
        expect(uploadedNames).toContain('evb-viewer-next-x86_64-pc-windows-msvc');

        const offloadTestRun = offloadDoc.jobs.desktop_build.steps.find((step) => step.run?.includes('cargo test'))?.run ?? '';
        const buildExamplesIdx = offloadTestRun.indexOf('cargo build --locked --offline --target "$TARGET" -p evb-desktop --examples');
        const cargoTestIdx = offloadTestRun.indexOf('cargo test --locked --offline --target "$TARGET"');
        expect(buildExamplesIdx).toBeGreaterThanOrEqual(0);
        expect(cargoTestIdx).toBeGreaterThan(buildExamplesIdx);

        const macosRun = offloadDoc.jobs.macos_headless.steps.find((step) => step.run?.includes('macNightlySigningPolicy.test.ts'))?.run;
        expect(macosRun).toContain('--project unit-policy');
    });

    it.skipIf(process.platform === 'win32').each([
        ['platform-breakpoint.yml', 2],
        ['ci.yml', 1],
    ])('%s runs every desktop test command after a red one, and ends red', (file, steps) => {
        const workflow = v.parse(
            v.object({ jobs: v.record(v.string(), v.object({ steps: v.array(v.object({ run: v.optional(v.string()) })) })) }),
            parse(readFileSync(path.resolve(process.cwd(), '.github/workflows', file), 'utf8')),
        );
        const testRuns = Object.values(workflow.jobs)
            .flatMap((job) => job.steps)
            .flatMap((step) => (step.run?.includes('needs_desktop_integration') ? [step.run] : []));
        expect(testRuns).toHaveLength(steps);
        const run = (script: string, tests: 'red' | 'green', needsIntegration: boolean, crates: string) => {
            const commands = [
                `node() { echo ${String(needsIntegration)}; }`,
                `cargo() { echo "cargo $*"; [ "$1" = build ] || [ ${tests} = green ]; }`,
                script,
            ].join('\n');
            const { status, stdout } = spawnSync('bash', ['-e', '-o', 'pipefail', '-c', commands], {
                encoding: 'utf8',
                env: { ...process.env, RUNNER_OS: 'Windows', TARGET: 'x86_64-pc-windows-msvc', DESKTOP_CRATES: crates },
            });
            return { status, tests: stdout.split('\n').filter((line) => line.startsWith('cargo test')) };
        };
        for (const script of testRuns) {
            for (const needsIntegration of [false, true]) {
                for (const crates of ['[]', '["evb-desktop","evb-updater"]']) {
                    const green = run(script, 'green', needsIntegration, crates);
                    const red = run(script, 'red', needsIntegration, crates);
                    expect(green.status).toBe(0);
                    expect(red.status).toBe(1);
                    expect(red.tests).toEqual(green.tests);
                    expect(red.tests.length).toBeGreaterThanOrEqual(needsIntegration ? 1 : 2);
                    expect(red.tests.filter((line) => !line.includes(' --no-fail-fast'))).toEqual([]);
                }
            }
        }
    });
});

describe('resolveOffloadE2EPlan', () => {
    it('resolves esbuild and nuxt browser specs with exact modes and strict-build needs', () => {
        const esbuildSpec = listEsbuildOnlyBrowserSpecs()[0];
        const nuxtSpec = listNuxtAppBrowserSpecs()[0];
        expect(esbuildSpec).toBeDefined();
        expect(nuxtSpec).toBeDefined();

        expect(
            resolveOffloadE2EPlan({
                suite: 'browser-integration',
                filter: esbuildSpec ?? '',
            }),
        ).toMatchObject({
            needs_node: 'true',
            needs_strict_build: 'false',
            needs_chromium: 'true',
            apt_group: 'chromium-pdf',
            browser_mode: 'esbuild',
        });

        expect(
            resolveOffloadE2EPlan({
                suite: 'browser-integration',
                filter: nuxtSpec ?? '',
            }),
        ).toMatchObject({
            needs_node: 'true',
            needs_strict_build: 'true',
            needs_chromium: 'true',
            needs_tessdata: 'true',
            apt_group: 'chromium-djvu-print',
            browser_mode: 'nuxt',
        });
    });

    it('resolves Electron E2E lanes and single specs with exact planner apt dependencies', () => {
        const saveLane = resolveOffloadE2EPlan({
            suite: 'electron-e2e',
            filter: 'e2e-save',
        });
        expect(saveLane.electron_project).toBe('e2e-save');
        expect(saveLane.electron_spec).toBe('');
        expect(new Set([saveLane.apt_group, ...(saveLane.extra_apt_packages ? saveLane.extra_apt_packages.split(' ') : [])])).toEqual(
            expect.objectContaining({ size: 2 }),
        );
        const saveTools = `${saveLane.apt_group} ${saveLane.extra_apt_packages}`;
        expect(saveTools).toContain('ffmpeg');
        expect(saveTools).toContain('xdotool');

        expect(
            resolveOffloadE2EPlan({
                suite: 'electron-e2e',
                filter: 'tests/e2e/electron/save/unsavedWorkQuit.e2e.test.ts',
            }),
        ).toMatchObject({
            electron_project: 'e2e-save',
            electron_spec: 'tests/e2e/electron/save/unsavedWorkQuit.e2e.test.ts',
            apt_group: 'pdf-xdotool',
            extra_apt_packages: '',
        });

        expect(
            resolveOffloadE2EPlan({
                suite: 'electron-e2e',
                filter: 'tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts',
            }),
        ).toMatchObject({
            electron_project: 'e2e-annotations',
            electron_spec: 'tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts',
            apt_group: 'pdf-imagemagick',
            extra_apt_packages: '',
        });

        expect(() =>
            resolveOffloadE2EPlan({
                suite: 'electron-e2e',
                filter: 'e2e-visible-window',
            }),
        ).toThrow(/Unknown headless Electron E2E lane or spec/u);
    });

    it('resolves scan-cleanup-native and scan-cleanup-export plans cleanly', () => {
        expect(resolveOffloadE2EPlan({ suite: 'scan-cleanup-native' })).toMatchObject({
            needs_node: 'false',
            needs_strict_build: 'false',
            apt_group: '',
        });
        expect(resolveOffloadE2EPlan({ suite: 'scan-cleanup-export' })).toMatchObject({
            needs_node: 'true',
            needs_strict_build: 'true',
            apt_group: 'pdf',
        });
    });
});
