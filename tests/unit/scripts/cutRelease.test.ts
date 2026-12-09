import {describe, expect, it} from 'vitest';
import {
    assertNoReleaseInFlight,
    bumpReleaseVersion,
    main,
    parseCutReleaseArgs,
    planReleaseWithWait,
    releaseVersionParts,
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
            run: {id: 9},
        });
        expect(
            selectReleaseCandidate({
                runCommand,
                findRun: () => tipRun('failure'),
                listRuns: () => [olderRun],
                gates: () => 'success',
            }),
        ).toMatchObject({sha: 'older'});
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

    it('parses wait, preflight, and plan-json flags while rejecting unknown arguments', () => {
        expect(parseCutReleaseArgs(['patch'])).toEqual({
            level: 'patch',
            preflight: false,
            wait: false,
            planJson: false,
        });
        expect(parseCutReleaseArgs(['--', 'minor', '--wait', '--plan-json'])).toEqual({
            level: 'minor',
            preflight: false,
            wait: true,
            planJson: true,
        });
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
            stderr: {write: (chunk) => stderrChunks.push(chunk)},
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
                waitForCiFn: async () => ({id: 1, url: ''}),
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
});
