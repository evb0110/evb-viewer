import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    isDesktopFocusEnabledAtCommit,
    listSuccessfulMainPushRuns,
    requireFullCiForDesktopFocus,
    resolveTargetSha,
    waitForExactShaCiGates,
} from '@scripts/release/wait-for-exact-sha-ci.mjs';

const TARGET_SHA = 'a'.repeat(40);
const PARENT_SHA = 'b'.repeat(40);
const RUN_URL = 'https://github.com/evb0110/evb-viewer/actions/runs/424242';
const PARENT_RUN_URL = 'https://github.com/evb0110/evb-viewer/actions/runs/313131';

interface IScriptedMinute {
    status: 'in_progress' | 'completed' | 'absent';
    conclusion?: string;
    /** null: the API answer carries no event field. */
    event?: 'push' | 'pull_request' | 'workflow_dispatch' | null;
    gatesOk?: string;
    branch?: string;
    repository?: string;
    sha?: string;
    changedFile?: string;
    gitError?: boolean;
}

// Deterministic virtual-clock harness: each poll advances the clock by the
// poll interval; the scripted timeline decides what the CI API reports at
// each minute. No real sleeping, no network.
function createHarness(timeline: (elapsedMs: number) => IScriptedMinute) {
    let now = 0;
    const nowFn = () => now;
    const sleepFn = async (ms?: number) => {
        now += ms ?? 0;
    };
    const runCommand = (command: string, args: string[]) => {
        const spec = args.join(' ');
        const frame = timeline(now);
        if (command === 'git' && spec.includes('rev-parse --verify --quiet')) {
            return PARENT_SHA;
        }
        if (command === 'git' && spec.includes('diff --numstat')) {
            return '5\t5\tsrc/feature.ts\n';
        }
        if (command === 'git' && spec.includes('fetch --depth=2')) {
            return '';
        }
        if (command === 'git' && spec.endsWith(':scripts/ci/lanes.ts')) {
            if (frame.changedFile === 'scripts/ci/lanes.ts' && args[1]?.startsWith(TARGET_SHA)) {
                return "export const CI_POLICY_MODE: TCiPolicyMode = 'full';";
            }
            return "export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';";
        }
        if (command === 'git' && args[0] === 'diff' && args[1] !== '--numstat') {
            expect(args.slice(2, 5)).toEqual(['refs/remotes/origin/main', TARGET_SHA, '--']);
            if (frame.gitError) {
                throw new Error('cannot read origin/main');
            }
            const changed = frame.changedFile;
            if (changed && args.slice(5).some((file) => changed === file || changed.startsWith(file.replace(/\/$/u, '') + '/'))) {
                if (args[1] === '--quiet') {
                    throw new Error('git diff exited 1');
                }
                expect(args[1]).toBe('--name-only');
                return changed;
            }
            return '';
        }
        if (spec.includes('/runs?head_sha=')) {
            if (frame.status === 'absent' || (frame.branch && frame.branch !== 'main' && spec.includes('&branch=main'))) {
                return JSON.stringify({ workflow_runs: [] });
            }
            return JSON.stringify({
                workflow_runs: [
                    {
                        conclusion: frame.status === 'completed' ? (frame.conclusion ?? 'success') : null,
                        event: frame.event === null ? undefined : (frame.event ?? 'push'),
                        head_branch: frame.branch ?? 'main',
                        head_repository: { full_name: frame.repository ?? 'evb0110/evb-viewer' },
                        head_sha: frame.sha ?? TARGET_SHA,
                        html_url: RUN_URL,
                        id: 424242,
                        run_number: 7,
                        status: frame.status,
                    },
                ],
            });
        }
        if (spec.includes('/jobs?per_page=100')) {
            return frame.gatesOk ? JSON.stringify({ name: 'gates_ok', conclusion: frame.gatesOk }) : '';
        }
        throw new Error(`Unexpected command in harness: ${spec}`);
    };
    return {
        nowFn,
        runCommand,
        sleepFn,
        stderr: { write: () => true },
    };
}

function createParentVerificationHarness({
    parentEvent = 'push',
    parentGates = 'success',
    parentStatus = 'completed',
    parentConclusion = 'success',
    numstat = '1\t1\tpackage.json\n',
    diff = [
        'diff --git a/package.json b/package.json',
        '--- a/package.json',
        '+++ b/package.json',
        '@@ -4 +4 @@',
        '-  "version": "0.1.445",',
        '+  "version": "0.1.446",',
    ].join('\n'),
} = {}) {
    let now = 0;
    const commands: string[] = [];
    const runCommand = (command: string, args: string[]) => {
        const spec = args.join(' ');
        commands.push(`${command} ${spec}`);
        if (command === 'gh' && spec.includes('/runs?head_sha=')) {
            if (spec.includes(`head_sha=${TARGET_SHA}`)) {
                return JSON.stringify({ workflow_runs: [] });
            }
            if (spec.includes(`head_sha=${PARENT_SHA}`)) {
                return JSON.stringify({
                    workflow_runs: [
                        {
                            conclusion: parentConclusion,
                            event: parentEvent,
                            head_branch: 'main',
                            head_sha: PARENT_SHA,
                            html_url: PARENT_RUN_URL,
                            id: 313131,
                            run_number: 6,
                            status: parentStatus,
                        },
                    ],
                });
            }
        }
        if (command === 'gh' && spec.includes('/jobs?per_page=100')) {
            return JSON.stringify({ name: 'gates_ok', conclusion: parentGates });
        }
        if (command === 'git' && spec.includes('rev-parse --verify --quiet')) {
            return PARENT_SHA;
        }
        if (command === 'git' && spec.includes('diff --numstat')) {
            return numstat;
        }
        if (command === 'git' && spec.includes('diff -U0')) {
            return diff;
        }
        throw new Error(`Unexpected command in parent harness: ${command} ${spec}`);
    };

    return {
        commands,
        nowFn: () => now,
        runCommand,
        sleepFn: async (duration: number) => {
            now += duration;
        },
        stderr: { write: () => true },
    };
}

describe('waitForExactShaCiGates', () => {
    it('accepts a skipped-CI release commit after its version-only parent is green', async () => {
        const harness = createParentVerificationHarness();

        await expect(
            waitForExactShaCiGates(TARGET_SHA, {
                ...harness,
                appearanceTimeoutMs: 0,
            }),
        ).resolves.toEqual({
            id: 313131,
            parentSha: PARENT_SHA,
            url: PARENT_RUN_URL,
            verifiedByParent: true,
        });
        expect(harness.commands.some((command) => command.includes(`head_sha=${PARENT_SHA}`))).toBe(true);
    });

    it('rejects a target whose diff is not exactly one package.json version line', async () => {
        const harness = createParentVerificationHarness({ numstat: '2\t1\tpackage.json\n' });

        await expect(
            waitForExactShaCiGates(TARGET_SHA, {
                ...harness,
                appearanceTimeoutMs: 0,
            }),
        ).rejects.toThrow(/not a version-only package\.json commit/u);
    });

    it('rejects a red parent run', async () => {
        const harness = createParentVerificationHarness({ parentConclusion: 'failure' });

        await expect(
            waitForExactShaCiGates(TARGET_SHA, {
                ...harness,
                appearanceTimeoutMs: 0,
            }),
        ).rejects.toThrow(/parent.*concluded 'failure'/u);
    });

    it('rejects a parent without a successful gates_ok aggregate', async () => {
        const harness = createParentVerificationHarness({ parentGates: 'failure' });

        await expect(
            waitForExactShaCiGates(TARGET_SHA, {
                ...harness,
                appearanceTimeoutMs: 0,
            }),
        ).rejects.toThrow(/parent.*did not contain a successful gates_ok/u);
    });

    it('lists successful main push runs newest first, filtering the conclusion itself', () => {
        const runs = listSuccessfulMainPushRuns((_command: string, args: string[]) => {
            expect(args.join(' ')).toContain('runs?branch=main&event=push&per_page=30');
            return JSON.stringify({
                workflow_runs: [
                    {
                        conclusion: 'failure',
                        event: 'push',
                        head_branch: 'main',
                        head_sha: TARGET_SHA,
                        id: 4,
                        run_number: 9,
                    },
                    {
                        conclusion: null,
                        event: 'push',
                        head_branch: 'main',
                        head_sha: TARGET_SHA,
                        id: 5,
                        run_number: 10,
                    },
                    {
                        conclusion: 'success',
                        event: 'push',
                        head_branch: 'main',
                        head_sha: PARENT_SHA,
                        id: 1,
                        run_number: 5,
                    },
                    {
                        conclusion: 'success',
                        event: 'workflow_dispatch',
                        head_branch: 'main',
                        head_sha: TARGET_SHA,
                        id: 2,
                        run_number: 7,
                    },
                    {
                        conclusion: 'success',
                        event: 'pull_request',
                        head_branch: 'main',
                        head_sha: TARGET_SHA,
                        id: 6,
                        run_number: 8,
                    },
                    {
                        conclusion: 'success',
                        event: 'push',
                        head_branch: 'main',
                        head_sha: TARGET_SHA,
                        id: 3,
                        run_number: 6,
                    },
                ],
            });
        });

        expect(runs.map((runInfo) => runInfo.id)).toEqual([3, 1]);
    });

    // A pull request's gates_ok covers the merge gate only, and its head can be
    // the same commit as main, or a fork branch that is also named main.
    it.each(['pull_request', 'workflow_dispatch', null] as const)(
        'never releases from a green gates_ok whose run event is %s',
        async (event) => {
            const harness = createHarness(() => ({ conclusion: 'success', event, gatesOk: 'success', status: 'completed' }));

            await expect(waitForExactShaCiGates(TARGET_SHA, harness)).rejects.toThrow(/No ci\.yml push run appeared/u);
        },
    );

    describe('Stable exact-SHA and desktop-focus gates', () => {
        const dispatch = {
            branch: 'fix/tested',
            event: 'workflow_dispatch',
            status: 'completed',
            gatesOk: 'success',
        } as const satisfies IScriptedMinute;

        beforeEach(() => {
            vi.stubEnv('GITHUB_REPOSITORY', 'evb0110/evb-viewer');
            vi.stubEnv('EVB_RELEASE_CHANNEL', 'stable');
        });
        afterEach(() => {
            vi.unstubAllEnvs();
        });

        it('accepts one successful branch dispatch for both gates only for Stable', async () => {
            const harness = createHarness(() => dispatch);
            await expect(waitForExactShaCiGates(TARGET_SHA, { ...harness, stable: true })).resolves.toMatchObject({ id: 424242 });
            expect(requireFullCiForDesktopFocus(TARGET_SHA, harness.runCommand).run?.id).toBe(424242);

            vi.stubEnv('EVB_RELEASE_CHANNEL', 'nightly');
            await expect(waitForExactShaCiGates(TARGET_SHA, harness)).rejects.toThrow(/No ci\.yml push run/u);
            expect(() => requireFullCiForDesktopFocus(TARGET_SHA, harness.runCommand)).toThrow(/require a completed green/u);
        });

        // Follow the real imports, including re-exports, so a new dependency cannot silently escape the guard.
        const policy = new Set([
            'scripts/ci/classify-changed-areas.mjs',
            'scripts/ci/lanes.ts',
            'scripts/release/wait-for-exact-sha-ci.mjs',
        ]);
        for (const file of policy) {
            for (const [, specifier] of readFileSync(file, 'utf8').matchAll(/\bfrom\s+['"](\.[^'"]+)['"]/gu)) {
                if (specifier) {
                    policy.add(join(dirname(file), specifier).replaceAll('\\', '/'));
                }
            }
        }

        it.each(['.github/workflows/ci.yml', '.github/actions/setup-ci-env/action.yml', ...policy])(
            'refuses a dispatch with a different %s at both gates',
            async (changedFile) => {
                const harness = createHarness(() => ({ ...dispatch, changedFile }));
                await expect(waitForExactShaCiGates(TARGET_SHA, { ...harness, stable: true })).rejects.toThrow(changedFile);
                expect(() => requireFullCiForDesktopFocus(TARGET_SHA, harness.runCommand)).toThrow(changedFile);
            },
        );

        it('fails both gates if git cannot compare the candidate to protected main', async () => {
            const harness = createHarness(() => ({ ...dispatch, gitError: true }));
            await expect(waitForExactShaCiGates(TARGET_SHA, { ...harness, stable: true })).rejects.toThrow('cannot read origin/main');
            expect(() => requireFullCiForDesktopFocus(TARGET_SHA, harness.runCommand)).toThrow('cannot read origin/main');
        });

        it.each([
            { event: 'pull_request', branch: 'main' },
            { event: 'push' },
            { repository: 'fork/evb-viewer' },
            { repository: 'fork/evb-viewer', branch: 'main' },
            { sha: PARENT_SHA },
            { conclusion: 'failure' },
            { conclusion: 'cancelled' },
            { status: 'in_progress' },
            { gatesOk: '' },
            { gatesOk: 'failure' },
        ] as const)('refuses %j at both gates', async (override) => {
            const harness = createHarness(() => ({ ...dispatch, ...override }));
            await expect(waitForExactShaCiGates(TARGET_SHA, { ...harness, stable: true, completionTimeoutMs: 0 })).rejects.toThrow(
                /No ci\.yml|was cancelled|concluded 'failure'|did not reach a terminal state|successful gates_ok/u,
            );
            expect(() => requireFullCiForDesktopFocus(TARGET_SHA, harness.runCommand)).toThrow(
                /require a completed green|successful gates_ok/u,
            );
        });
    });

    it('never lets a pull request run vouch for the parent of a release commit', async () => {
        const harness = createParentVerificationHarness({ parentEvent: 'pull_request' });

        await expect(waitForExactShaCiGates(TARGET_SHA, { ...harness, appearanceTimeoutMs: 0 })).rejects.toThrow(
            /No ci\.yml run appeared for release parent/u,
        );
    });

    it('stops when the exact target run was cancelled', async () => {
        const harness = createHarness(() => ({
            conclusion: 'cancelled',
            status: 'completed',
        }));

        await expect(waitForExactShaCiGates(TARGET_SHA, harness)).rejects.toThrow(/run 424242 .*was cancelled, so it has no verdict/u);
    });

    it('reports a successful run whose gates_ok aggregate is not green', async () => {
        const harness = createHarness(() => ({
            conclusion: 'success',
            gatesOk: 'failure',
            status: 'completed',
        }));

        await expect(waitForExactShaCiGates(TARGET_SHA, harness)).rejects.toThrow(
            /did not contain a successful gates_ok aggregate \(saw 'failure'\)/u,
        );
    });

    it('fails closed when the gates_ok lookup never recovers', async () => {
        const base = createHarness(() => ({
            conclusion: 'success',
            gatesOk: 'success',
            status: 'completed',
        }));
        const brokenRunCommand = (command: string, args: string[]) => {
            if (args.join(' ').includes('/jobs?per_page=100')) {
                throw new Error('TLS handshake timeout');
            }
            return base.runCommand(command, args);
        };

        await expect(
            waitForExactShaCiGates(TARGET_SHA, {
                ...base,
                runCommand: brokenRunCommand,
            }),
        ).rejects.toThrow(/succeeded but the gates_ok lookup kept failing: .*TLS handshake timeout/u);
    });

    it('says what did not resolve instead of rejecting the spelling', () => {
        expect(() =>
            resolveTargetSha('not-a-ref', () => {
                throw new Error('fatal: Needed a single revision');
            }),
        ).toThrow(/Could not resolve 'not-a-ref' to a commit.*Needed a single revision/su);

        expect(() => resolveTargetSha('weird-tag', () => 'refs/tags/weird-tag')).toThrow(
            /produced 'refs\/tags\/weird-tag', which is not a commit SHA/u,
        );
    });

    it('requires a green exact-SHA full ci.yml run for Stable and Android releases while desktop-focus mode is enabled', () => {
        // Reads declarative CI_POLICY_MODE from scripts/ci/lanes.ts directly.
        const fullModeRunner = (command: string, args: string[]) => {
            if (command === 'git' && args[0] === 'show' && args[1]?.endsWith(':scripts/ci/lanes.ts')) {
                return "export const CI_POLICY_MODE: TCiPolicyMode = 'full';\n";
            }
            throw new Error(`Unexpected call: ${command} ${args.join(' ')}`);
        };
        expect(isDesktopFocusEnabledAtCommit(TARGET_SHA, fullModeRunner)).toBe(false);
        expect(requireFullCiForDesktopFocus(TARGET_SHA, fullModeRunner)).toEqual({ required: false, run: null });

        // Also supports legacy commits predating scripts/ci/lanes.ts via ci.yml fallback.
        const legacyDisabledRunner = (command: string, args: string[]) => {
            if (command === 'git' && args[0] === 'show' && args[1]?.endsWith(':scripts/ci/lanes.ts')) {
                throw new Error('fatal: path does not exist');
            }
            if (command === 'git' && args[0] === 'show' && args[1]?.endsWith(':.github/workflows/ci.yml')) {
                return "env:\n  DESKTOP_FOCUS: 'false'\n";
            }
            throw new Error(`Unexpected call: ${command} ${args.join(' ')}`);
        };
        expect(isDesktopFocusEnabledAtCommit(TARGET_SHA, legacyDisabledRunner)).toBe(false);
        expect(requireFullCiForDesktopFocus(TARGET_SHA, legacyDisabledRunner)).toEqual({ required: false, run: null });

        const pushOnlyRunner = (command: string, args: string[]) => {
            if (command === 'git' && args[0] === 'show' && args[1]?.endsWith(':scripts/ci/lanes.ts')) {
                return "export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';\n";
            }
            if (args.join(' ').includes('workflows/ci.yml/runs')) {
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 101,
                            event: 'push',
                            head_branch: 'main',
                            head_sha: TARGET_SHA,
                            status: 'completed',
                            conclusion: 'success',
                            run_number: 10,
                        },
                    ],
                });
            }
            throw new Error(`Unexpected call: ${command} ${args.join(' ')}`);
        };
        expect(isDesktopFocusEnabledAtCommit(TARGET_SHA, pushOnlyRunner)).toBe(true);
        expect(() => requireFullCiForDesktopFocus(TARGET_SHA, pushOnlyRunner)).toThrow(
            /CI policy mode 'desktop-focus'.*require a completed green full ci\.yml run/u,
        );

        for (const fullEvent of ['workflow_dispatch', 'schedule'] as const) {
            const fullRunRunner = (command: string, args: string[]) => {
                if (command === 'git' && args[0] === 'show' && args[1]?.endsWith(':scripts/ci/lanes.ts')) {
                    return "export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';\n";
                }
                if (args.join(' ').includes('workflows/ci.yml/runs')) {
                    return JSON.stringify({
                        workflow_runs: [
                            {
                                id: 202,
                                event: fullEvent,
                                head_branch: 'main',
                                head_sha: TARGET_SHA,
                                status: 'completed',
                                conclusion: 'success',
                                run_number: 20,
                            },
                        ],
                    });
                }
                if (args.join(' ').includes('/runs/202/jobs')) {
                    return JSON.stringify({ name: 'gates_ok', conclusion: 'success' });
                }
                throw new Error(`Unexpected call: ${command} ${args.join(' ')}`);
            };
            expect(requireFullCiForDesktopFocus(TARGET_SHA, fullRunRunner)).toEqual({
                required: true,
                run: expect.objectContaining({ id: 202, event: fullEvent }),
            });
        }
    });
});
