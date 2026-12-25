import { describe, expect, it } from 'vitest';
import {
    assertNoReleaseInFlight,
    assertReleaseCandidate,
    bumpReleaseVersion,
    dispatchReleaseWorkflow,
    main,
    parseCutReleaseArgs,
    planReleaseCandidate,
    planReleaseWithWait,
    releaseVersionParts,
    selectOverlappableCandidate,
    selectReleaseCandidate,
} from '@scripts/release/cut-release.mjs';

describe('tag release cutter', () => {
    it('runs candidate selection in preflight mode without pushing a tag', async () => {
        const commands: string[][] = [];
        let selectedLevel = '';
        await main(['patch', '--preflight'], {
            runCommand: (_command, args) => {
                commands.push(args);
                return '';
            },
            planReleaseFn: (level) => {
                selectedLevel = level;
                return {
                    candidateCiRunId: 42,
                    candidateCiRunUrl: '',
                    candidateSha: 'candidate-sha',
                    currentVersion: '1.2.3',
                    nextVersion: '1.2.4',
                    tag: 'v1.2.4',
                };
            },
        });
        expect(selectedLevel).toBe('patch');
        expect(commands).toEqual([]);
    });

    it('derives versions from the newest stable tag', () => {
        expect(releaseVersionParts('v1.2.3')).toEqual([1, 2, 3]);
        expect(bumpReleaseVersion([1, 2, 3], 'patch')).toBe('1.2.4');
        expect(bumpReleaseVersion([1, 2, 3], 'minor')).toBe('1.3.0');
        expect(bumpReleaseVersion([0, 1, 637], 'minor')).toBe('0.2.0');
        expect(bumpReleaseVersion([0, 2, 0], 'patch')).toBe('0.2.1');
        expect(bumpReleaseVersion([1, 2, 3], 'major')).toBe('2.0.0');
        expect(() => releaseVersionParts('v1.2.3-drill.42')).toThrow('Invalid stable release tag');
    });

    it('releases the tip of main from its exact-SHA run while the run list still lags', () => {
        const runCommand = (_command: string, args: string[]) => {
            if (args[0] === 'tag') {
                return 'v1.2.3';
            }
            if (args[0] === 'rev-parse') {
                return args[1] === 'origin/main' ? 'tip' : 'tag-sha';
            }
            return '';
        };
        const olderRun = {
            id: 7,
            head_sha: 'older',
        };
        const tipRun = (conclusion: string) => ({
            id: 9,
            head_sha: 'tip',
            conclusion,
            html_url: 'https://ci/tip',
        });

        expect(
            selectReleaseCandidate({
                runCommand,
                findRun: (sha) => (sha === 'tip' ? tipRun('success') : null),
                listRuns: () => [olderRun],
                gates: () => 'success',
            }),
        ).toMatchObject({
            sha: 'tip',
            run: { id: 9 },
        });
        expect(
            selectReleaseCandidate({
                runCommand,
                findRun: () => tipRun('failure'),
                listRuns: () => [olderRun],
                gates: () => 'success',
            }),
        ).toMatchObject({ sha: 'older' });
    });

    it('chooses the newest exact green CI commit descended from the last release', () => {
        const commands: string[][] = [];
        const result = selectReleaseCandidate({
            runCommand: (_command, args) => {
                commands.push(args);
                if (args[0] === 'tag') {
                    return 'v1.2.3';
                }
                if (args[0] === 'rev-parse') {
                    return args[1] === 'origin/main' ? 'main' : 'tag-sha';
                }
                if (args[0] === 'merge-base') {
                    return '';
                }
                return '';
            },
            findRun: () => null,
            listRuns: () => [
                {
                    id: 7,
                    head_sha: 'new',
                    html_url: 'https://ci/new',
                },
                {
                    id: 6,
                    head_sha: 'old',
                },
            ],
            gates: (id) => (id === 7 ? 'success' : 'failure'),
        });
        expect(result).toMatchObject({
            sha: 'new',
            lastTag: 'v1.2.3',
        });
        expect(commands).toContainEqual(['merge-base', '--is-ancestor', 'new', 'main']);
        expect(commands).toContainEqual(['merge-base', '--is-ancestor', 'tag-sha', 'new']);
    });

    it('parses wait, preflight, plan-json, candidate, and assert-candidate arguments while rejecting invalid combinations', () => {
        const candidateSha = 'a'.repeat(40);
        expect(parseCutReleaseArgs(['patch'])).toEqual({
            mode: 'cut',
            level: 'patch',
            preflight: false,
            wait: false,
            planJson: false,
            candidate: false,
        });
        expect(parseCutReleaseArgs(['--', 'minor', '--wait', '--plan-json'])).toEqual({
            mode: 'cut',
            level: 'minor',
            preflight: false,
            wait: true,
            planJson: true,
            candidate: false,
        });
        expect(parseCutReleaseArgs(['patch', '--candidate', '--plan-json'])).toEqual({
            mode: 'cut',
            level: 'patch',
            preflight: false,
            wait: false,
            planJson: true,
            candidate: true,
        });
        expect(parseCutReleaseArgs(['--assert-candidate', candidateSha, '1.2.4'])).toEqual({
            mode: 'assert-candidate',
            candidateSha,
            version: '1.2.4',
        });
        expect(() => parseCutReleaseArgs(['patch', '--candidate'])).toThrow('Usage:');
        expect(() => parseCutReleaseArgs(['patch', '--candidate', '--wait', '--plan-json'])).toThrow('Usage:');
        expect(() => parseCutReleaseArgs(['patch', '--candidate', '--preflight', '--plan-json'])).toThrow('Usage:');
        expect(() => parseCutReleaseArgs(['--assert-candidate', candidateSha])).toThrow('Usage:');
        expect(() => parseCutReleaseArgs(['--assert-candidate', candidateSha, '1.2.4', '--plan-json'])).toThrow('Usage:');
        expect(() => parseCutReleaseArgs(['patch', '--unknown'])).toThrow('Usage:');
        expect(() => parseCutReleaseArgs(['patch', 'minor'])).toThrow('Usage:');
    });

    it('rejects cutting when a release workflow run is already queued or in progress', () => {
        expect(() =>
            assertNoReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        displayTitle: 'Release v1.2.3',
                        status: 'completed',
                        url: 'https://github.com/evb0110/evb-viewer/actions/runs/1',
                    },
                ],
            }),
        ).not.toThrow();

        expect(() =>
            assertNoReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        displayTitle: 'Release v1.2.4',
                        status: 'in_progress',
                        url: 'https://github.com/evb0110/evb-viewer/actions/runs/2',
                    },
                ],
            }),
        ).toThrow('Release workflow already has an active run (Release v1.2.4, status: in_progress');
    });

    it('waits for origin/main exact-SHA CI and re-resolves when a newer push cancels the previous run', async () => {
        let mainTip = 'sha-first';
        const waitedShas: string[] = [];
        const stderrChunks: string[] = [];
        const runCommand = (_command: string, args: string[]) => {
            if (args[0] === 'fetch') {
                return '';
            }
            if (args[0] === 'tag') {
                return 'v1.2.3';
            }
            if (args[0] === 'rev-parse') {
                return args[1] === 'origin/main' ? mainTip : 'sha-tag';
            }
            if (args[0] === 'merge-base') {
                return '';
            }
            return '';
        };

        const plan = await planReleaseWithWait('patch', {
            runCommand,
            listWorkflowRunsFn: () => [],
            stderr: { write: (chunk) => stderrChunks.push(chunk) },
            waitForCiFn: async (sha) => {
                waitedShas.push(sha);
                if (sha === 'sha-first') {
                    mainTip = 'sha-second';
                    throw new Error(`Exact-SHA CI run 10 for ${sha} was cancelled, so it has no verdict.`);
                }
                return {
                    id: 11,
                    url: 'https://github.com/evb0110/evb-viewer/actions/runs/11',
                };
            },
        });

        expect(waitedShas).toEqual(['sha-first', 'sha-second']);
        expect(stderrChunks.join('')).toContain('origin/main advanced to sha-second');
        expect(plan).toEqual({
            candidateCiRunId: 11,
            candidateCiRunUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/11',
            candidateSha: 'sha-second',
            currentVersion: '1.2.3',
            nextVersion: '1.2.4',
            tag: 'v1.2.4',
        });
    });

    it('fails closed in wait mode on red CI, unchanged cancelled CI, or an already-tagged main tip', async () => {
        const makeRunCommand = (mainTip: string, lastTagSha: string) => (_command: string, args: string[]) => {
            if (args[0] === 'tag') {
                return 'v1.2.3';
            }
            if (args[0] === 'rev-parse') {
                return args[1] === 'origin/main' ? mainTip : lastTagSha;
            }
            return '';
        };

        await expect(
            planReleaseWithWait('patch', {
                runCommand: makeRunCommand('sha-tag', 'sha-tag'),
                listWorkflowRunsFn: () => [],
                waitForCiFn: async () => ({ id: 1, url: '' }),
            }),
        ).rejects.toThrow('already tagged as v1.2.3');

        await expect(
            planReleaseWithWait('patch', {
                runCommand: makeRunCommand('sha-red', 'sha-tag'),
                listWorkflowRunsFn: () => [],
                waitForCiFn: async () => {
                    throw new Error("Exact-SHA CI run 20 for sha-red concluded 'failure'.");
                },
            }),
        ).rejects.toThrow("concluded 'failure'");

        await expect(
            planReleaseWithWait('patch', {
                runCommand: makeRunCommand('sha-cancelled', 'sha-tag'),
                listWorkflowRunsFn: () => [],
                waitForCiFn: async () => {
                    throw new Error('Exact-SHA CI run 21 for sha-cancelled was cancelled, so it has no verdict.');
                },
            }),
        ).rejects.toThrow('was cancelled');
    });

    it('emits a JSON plan without pushing a tag when --plan-json is passed', async () => {
        const commands: string[][] = [];
        const stdoutChunks: string[] = [];
        const originalWrite = process.stdout.write.bind(process.stdout);
        process.stdout.write = ((chunk: string | Uint8Array) => {
            stdoutChunks.push(String(chunk));
            return true;
        }) as typeof process.stdout.write;
        try {
            await main(['patch', '--wait', '--plan-json'], {
                runCommand: (_command, args) => {
                    commands.push(args);
                    return '';
                },
                planReleaseWithWaitFn: async () => ({
                    candidateCiRunId: 99,
                    candidateCiRunUrl: 'https://ci/99',
                    candidateSha: 'sha-99',
                    currentVersion: '1.2.3',
                    nextVersion: '1.2.4',
                    tag: 'v1.2.4',
                }),
                assertNoReleaseInFlightFn: () => {},
            });
        } finally {
            process.stdout.write = originalWrite;
        }
        expect(commands).toEqual([]);
        expect(JSON.parse(stdoutChunks.join(''))).toMatchObject({
            candidateSha: 'sha-99',
            tag: 'v1.2.4',
        });
    });

    it('plans a main-tip release candidate without looking up CI and fails closed on invalid states', () => {
        const commands: Array<[string, string[]]> = [];
        const mainSha = 'b'.repeat(40);
        const tagSha = 'a'.repeat(40);
        const makeRunCommand =
            ({ mainTip = mainSha, lastTagSha = tagSha, isAncestor = true } = {}) =>
            (command: string, args: string[]) => {
                commands.push([command, args]);
                if (args[0] === 'fetch') {
                    return '';
                }
                if (args[0] === 'tag') {
                    return 'v1.2.3';
                }
                if (args[0] === 'rev-parse') {
                    return args[1] === 'origin/main' ? mainTip : lastTagSha;
                }
                if (args[0] === 'merge-base') {
                    if (!isAncestor) {
                        throw new Error('not an ancestor');
                    }
                    return '';
                }
                throw new Error(`Unexpected command: ${command} ${args.join(' ')}`);
            };

        const plan = planReleaseCandidate('minor', {
            runCommand: makeRunCommand(),
            listWorkflowRunsFn: () => [],
        });
        expect(plan).toEqual({
            candidateSha: mainSha,
            currentVersion: '1.2.3',
            nextVersion: '1.3.0',
            tag: 'v1.3.0',
        });
        expect(commands.some(([command]) => command === 'gh')).toBe(false);
        expect(commands).toContainEqual(['git', ['fetch', '--tags', 'origin', 'main']]);
        expect(commands).toContainEqual(['git', ['merge-base', '--is-ancestor', tagSha, mainSha]]);

        expect(() =>
            planReleaseCandidate('patch', {
                runCommand: makeRunCommand({ mainTip: tagSha, lastTagSha: tagSha }),
                listWorkflowRunsFn: () => [],
            }),
        ).toThrow('already tagged as v1.2.3');

        expect(() =>
            planReleaseCandidate('patch', {
                runCommand: makeRunCommand({ isAncestor: false }),
                listWorkflowRunsFn: () => [],
            }),
        ).toThrow('not an ancestor of origin/main');

        expect(() =>
            planReleaseCandidate('patch', {
                runCommand: makeRunCommand(),
                listWorkflowRunsFn: () => [
                    {
                        displayTitle: 'Release v1.2.4',
                        status: 'queued',
                        url: 'https://github.com/evb0110/evb-viewer/actions/runs/3',
                    },
                ],
            }),
        ).toThrow('Release workflow already has an active run');
    });

    it('validates candidate dispatches against existing tags, semver order, and ancestry', () => {
        const candidateSha = 'c'.repeat(40);
        const lastTagSha = 'a'.repeat(40);
        const otherSha = 'd'.repeat(40);
        const makeRunCommand =
            ({
                tags = ['v1.2.3', 'v1.9.0'],
                tagCommits = {
                    'v1.2.3': '1'.repeat(40),
                    'v1.9.0': lastTagSha,
                } as Record<string, string>,
                isAncestor = true,
            } = {}) =>
            (_command: string, args: string[]) => {
                if (args[0] === 'fetch') {
                    return '';
                }
                if (args[0] === 'tag') {
                    return tags.join('\n');
                }
                if (args[0] === 'rev-parse') {
                    const ref = args[1] ?? '';
                    const tagName = ref.replace(/^refs\/tags\//u, '').replace(/\^\{commit\}$/u, '');
                    const sha = tagCommits[tagName];
                    if (!sha) {
                        throw new Error(`Unknown tag ${ref}`);
                    }
                    return sha;
                }
                if (args[0] === 'merge-base') {
                    if (!isAncestor) {
                        throw new Error('not an ancestor');
                    }
                    return '';
                }
                throw new Error(`Unexpected git args: ${args.join(' ')}`);
            };

        expect(
            assertReleaseCandidate(
                { candidateSha, version: '1.10.0' },
                {
                    runCommand: makeRunCommand(),
                },
            ),
        ).toEqual({
            candidateSha,
            existingTag: false,
            tag: 'v1.10.0',
            version: '1.10.0',
        });

        expect(
            assertReleaseCandidate(
                { candidateSha, version: '1.10.0' },
                {
                    runCommand: makeRunCommand({
                        tags: ['v1.9.0', 'v1.10.0'],
                        tagCommits: { 'v1.9.0': lastTagSha, 'v1.10.0': candidateSha },
                    }),
                },
            ),
        ).toEqual({
            candidateSha,
            existingTag: true,
            tag: 'v1.10.0',
            version: '1.10.0',
        });

        expect(() =>
            assertReleaseCandidate(
                { candidateSha, version: '1.10.0' },
                {
                    runCommand: makeRunCommand({
                        tags: ['v1.9.0', 'v1.10.0'],
                        tagCommits: { 'v1.9.0': lastTagSha, 'v1.10.0': otherSha },
                    }),
                },
            ),
        ).toThrow(`Release tag v1.10.0 already exists at ${otherSha}, not candidate ${candidateSha}`);

        expect(() =>
            assertReleaseCandidate(
                { candidateSha, version: '1.8.9' },
                {
                    runCommand: makeRunCommand(),
                },
            ),
        ).toThrow('must be greater than the latest stable release tag v1.9.0');

        expect(() =>
            assertReleaseCandidate(
                { candidateSha, version: '1.10.0' },
                {
                    runCommand: makeRunCommand({ isAncestor: false }),
                },
            ),
        ).toThrow('is not an ancestor of candidate');

        expect(() =>
            assertReleaseCandidate(
                { candidateSha: lastTagSha, version: '1.10.0' },
                {
                    runCommand: makeRunCommand(),
                },
            ),
        ).toThrow('already tagged as v1.9.0');

        expect(() => assertReleaseCandidate({ candidateSha: 'not-a-sha', version: '1.10.0' }, { runCommand: makeRunCommand() })).toThrow(
            'Invalid release candidate SHA',
        );
        expect(() => assertReleaseCandidate({ candidateSha, version: 'v1.10.0' }, { runCommand: makeRunCommand() })).toThrow(
            'Invalid release candidate version',
        );
        expect(() => assertReleaseCandidate({ candidateSha, version: '999.0.1' }, { runCommand: makeRunCommand() })).toThrow(
            'Invalid release candidate version',
        );
        expect(() => assertReleaseCandidate({ candidateSha, version: '0.01.573' }, { runCommand: makeRunCommand() })).toThrow(
            'Invalid release candidate version',
        );
    });

    it('dispatches candidate planning and candidate assertion modes through main without pushing tags', async () => {
        const candidateSha = 'e'.repeat(40);
        const commands: string[][] = [];
        const stdoutChunks: string[] = [];
        let asserted: { candidateSha: string; version: string } | null = null;
        let checkedInFlight = false;
        const originalWrite = process.stdout.write.bind(process.stdout);
        process.stdout.write = ((chunk: string | Uint8Array) => {
            stdoutChunks.push(String(chunk));
            return true;
        }) as typeof process.stdout.write;
        try {
            await main(['patch', '--candidate', '--plan-json'], {
                runCommand: (_command, args) => {
                    commands.push(args);
                    return '';
                },
                planReleaseCandidateFn: () => ({
                    candidateSha,
                    currentVersion: '1.2.3',
                    nextVersion: '1.2.4',
                    tag: 'v1.2.4',
                }),
                assertNoReleaseInFlightFn: () => {
                    checkedInFlight = true;
                },
            });
            await main(['--assert-candidate', candidateSha, '1.2.4'], {
                runCommand: (_command, args) => {
                    commands.push(args);
                    return '';
                },
                assertReleaseCandidateFn: (candidate) => {
                    asserted = candidate;
                    return {
                        ...candidate,
                        existingTag: false,
                        tag: `v${candidate.version}`,
                    };
                },
                assertNoReleaseInFlightFn: () => {
                    checkedInFlight = true;
                },
            });
        } finally {
            process.stdout.write = originalWrite;
        }
        expect(commands).toEqual([]);
        expect(checkedInFlight).toBe(false);
        expect(JSON.parse(stdoutChunks.join(''))).toEqual({
            candidateSha,
            currentVersion: '1.2.3',
            nextVersion: '1.2.4',
            tag: 'v1.2.4',
        });
        expect(asserted).toEqual({
            candidateSha,
            version: '1.2.4',
        });
    });

    it('dispatches release.yml from protected main instead of pushing a direct tag', async () => {
        const candidateSha = 'f'.repeat(40);
        const calls: Array<{ command: string; args: string[] }> = [];
        const stdoutChunks: string[] = [];
        const originalWrite = process.stdout.write.bind(process.stdout);
        process.stdout.write = ((chunk: string | Uint8Array) => {
            stdoutChunks.push(String(chunk));
            return true;
        }) as typeof process.stdout.write;
        try {
            await main(['patch'], {
                runCommand: (command, args) => {
                    calls.push({ command, args });
                    if (command === 'gh' && args[0] === 'repo') {
                        return 'evb0110/evb-viewer';
                    }
                    return '';
                },
                planReleaseFn: () => ({
                    candidateCiRunId: 108,
                    candidateCiRunUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/108',
                    candidateSha,
                    currentVersion: '0.1.596',
                    nextVersion: '0.1.597',
                    tag: 'v0.1.597',
                }),
                assertNoReleaseInFlightFn: () => {},
            });
        } finally {
            process.stdout.write = originalWrite;
        }

        expect(calls).toEqual([
            {
                command: 'gh',
                args: ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner'],
            },
            {
                command: 'gh',
                args: [
                    'workflow',
                    'run',
                    'release.yml',
                    '--repo',
                    'evb0110/evb-viewer',
                    '--ref',
                    'main',
                    '-f',
                    `candidate_sha=${candidateSha}`,
                    '-f',
                    'version=0.1.597',
                    '-f',
                    'channel=stable',
                ],
            },
        ]);
        expect(stdoutChunks.join('')).toContain(
            `Dispatched release.yml on main for ${candidateSha} as v0.1.597. Release workflow: https://github.com/evb0110/evb-viewer/actions/workflows/release.yml`,
        );

        await expect(
            main(['patch'], {
                runCommand: () => '',
                planReleaseFn: () => ({
                    candidateCiRunId: 108,
                    candidateCiRunUrl: '',
                    candidateSha,
                    currentVersion: '0.1.596',
                    nextVersion: '0.1.597',
                    tag: 'v0.1.597',
                }),
                assertNoReleaseInFlightFn: () => {},
            }),
        ).rejects.toThrow('Could not determine GitHub repository nameWithOwner');
    });

    it('selectOverlappableCandidate accepts success and in_progress while rejecting queued, pending, and waiting', () => {
        const makeRunCommand = (firstParentCommits: string[]) => (_command: string, args: string[]) => {
            if (args[0] === 'tag') {
                return 'v1.2.3';
            }
            if (args[0] === 'rev-parse') {
                return args[1] === 'origin/main' ? (firstParentCommits[0] ?? 'tag-sha') : 'tag-sha';
            }
            if (args[0] === 'rev-list') {
                return firstParentCommits.join('\n');
            }
            return '';
        };

        // Tip is queued, second is pending, third is waiting, fourth is in_progress -> picks fourth.
        const inProgressResult = selectOverlappableCandidate({
            runCommand: makeRunCommand(['sha-queued', 'sha-pending', 'sha-waiting', 'sha-inprog', 'sha-green']),
            findRun: () => ({ id: 50, head_sha: 'sha-queued', status: 'queued', run_number: 50 }),
            listRuns: () => [
                { id: 50, head_sha: 'sha-queued', status: 'queued', run_number: 50 },
                { id: 49, head_sha: 'sha-pending', status: 'pending', run_number: 49 },
                { id: 48, head_sha: 'sha-waiting', status: 'waiting', run_number: 48 },
                { id: 47, head_sha: 'sha-inprog', status: 'in_progress', run_number: 47, html_url: 'https://ci/47' },
                { id: 46, head_sha: 'sha-green', status: 'completed', conclusion: 'success', run_number: 46 },
            ],
            gates: () => 'success',
        });
        expect(inProgressResult).toMatchObject({
            sha: 'sha-inprog',
            ciStatus: 'in_progress',
            lastTag: 'v1.2.3',
            run: { id: 47 },
        });

        // Tip is completed+success with gates_ok=success -> picks tip.
        const greenResult = selectOverlappableCandidate({
            runCommand: makeRunCommand(['sha-green', 'sha-older']),
            findRun: () => ({ id: 60, head_sha: 'sha-green', status: 'completed', conclusion: 'success', run_number: 60 }),
            listRuns: () => [],
            gates: (id) => (id === 60 ? 'success' : 'failure'),
        });
        expect(greenResult).toMatchObject({
            sha: 'sha-green',
            ciStatus: 'success',
            run: { id: 60 },
        });

        // Tip is completed+success but gates_ok failed -> skips tip, picks older green.
        const gatesFallback = selectOverlappableCandidate({
            runCommand: makeRunCommand(['sha-bad-gates', 'sha-good-gates']),
            findRun: () => ({ id: 61, head_sha: 'sha-bad-gates', status: 'completed', conclusion: 'success', run_number: 61 }),
            listRuns: () => [{ id: 60, head_sha: 'sha-good-gates', status: 'completed', conclusion: 'success', run_number: 60 }],
            gates: (id) => (id === 60 ? 'success' : 'failure'),
        });
        expect(gatesFallback).toMatchObject({
            sha: 'sha-good-gates',
            ciStatus: 'success',
            run: { id: 60 },
        });

        // Only queued/pending runs -> throws.
        expect(() =>
            selectOverlappableCandidate({
                runCommand: makeRunCommand(['sha-queued']),
                findRun: () => ({ id: 70, head_sha: 'sha-queued', status: 'queued', run_number: 70 }),
                listRuns: () => [],
                gates: () => 'success',
            }),
        ).toThrow('No newer first-parent commit on origin/main has a green or in_progress ci.yml push run after v1.2.3');
    });

    it('dispatchReleaseWorkflow parses workflow_run_id from return_run_details and falls back to run listing', async () => {
        const candidateSha = 'a'.repeat(40);
        const apiCalls: string[][] = [];
        const direct = await dispatchReleaseWorkflow(
            {
                repo: 'evb0110/evb-viewer',
                candidateSha,
                version: '0.1.600',
            },
            {
                runCommand: (_command, args) => {
                    apiCalls.push(args);
                    return JSON.stringify({
                        workflow_run_id: 987654,
                        html_url: 'https://github.com/evb0110/evb-viewer/actions/runs/987654',
                    });
                },
            },
        );
        expect(direct).toEqual({
            workflowRunId: 987654,
            runUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/987654',
        });
        expect(apiCalls[0]).toContain('return_run_details=true');
        expect(apiCalls[0]?.join(' ')).not.toContain('desktop');
        await dispatchReleaseWorkflow(
            { repo: 'evb0110/evb-viewer', candidateSha, version: '0.1.600', desktop: 'native' },
            {
                runCommand: (_command, args) => {
                    apiCalls.push(args);
                    return JSON.stringify({ workflow_run_id: 987655 });
                },
            },
        );
        expect(apiCalls[1]).toContain('inputs[desktop]=native');

        // Fallback when API returns empty (204 No Content).
        const nowMs = Date.parse('2026-12-16T02:00:00.000Z');
        const fallback = await dispatchReleaseWorkflow(
            {
                repo: 'evb0110/evb-viewer',
                candidateSha,
                version: '0.1.601',
            },
            {
                nowFn: () => nowMs,
                runCommand: () => '',
                listWorkflowRunsFn: () => [
                    {
                        createdAt: '2026-12-16T02:00:02.000Z',
                        databaseId: 555001,
                        displayTitle: 'Release v0.1.601',
                        event: 'workflow_dispatch',
                        url: 'https://github.com/evb0110/evb-viewer/actions/runs/555001',
                    },
                ],
            },
        );
        expect(fallback).toEqual({
            workflowRunId: 555001,
            runUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/555001',
        });

        // Fallback when API rejects return_run_details with 422.
        const fallbackCalls: string[][] = [];
        const fallback422 = await dispatchReleaseWorkflow(
            {
                repo: 'evb0110/evb-viewer',
                candidateSha,
                version: '0.1.602',
            },
            {
                nowFn: () => nowMs,
                runCommand: (_command, args) => {
                    fallbackCalls.push(args);
                    if (args[0] === 'api') {
                        throw new Error('HTTP 422: return_run_details is not a valid parameter');
                    }
                    return '';
                },
                listWorkflowRunsFn: () => [
                    {
                        createdAt: '2026-12-16T02:00:05.000Z',
                        databaseId: 555002,
                        displayTitle: 'Release v0.1.602',
                        event: 'workflow_dispatch',
                        url: 'https://github.com/evb0110/evb-viewer/actions/runs/555002',
                    },
                ],
            },
        );
        expect(fallbackCalls.map((args) => args[0])).toEqual(['api', 'workflow']);
        expect(fallback422).toEqual({
            workflowRunId: 555002,
            runUrl: 'https://github.com/evb0110/evb-viewer/actions/runs/555002',
        });
    });
});
