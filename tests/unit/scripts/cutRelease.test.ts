import {describe, expect, it} from 'vitest';
import {bumpReleaseVersion, main, releaseVersionParts, selectReleaseCandidate} from '@scripts/release/cut-release.mjs';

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
});
