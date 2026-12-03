import {describe, expect, it, vi} from 'vitest';
import {collectLanding, evaluateLandingTargets, formatLandingReport, summarizeLanding, syncLandingIssue} from '@scripts/ci/ci-health.mjs';

const SCOPE = {
    from: Date.parse('2026-12-03T00:00:00Z'),
    to: Date.parse('2026-12-03T03:00:00Z'),
    branch: 'main',
    workflow: 'ci.yml',
};

type Inspected = Parameters<typeof summarizeLanding>[0][number];
type PullRequest = Parameters<typeof summarizeLanding>[1][number];
type Job = Inspected['attempts'][number]['jobs'][number];
type Metrics = ReturnType<typeof summarizeLanding>;

function at(minute: number) {
    return new Date(SCOPE.from + minute * 60_000).toISOString();
}

function job(id: number, name: string, conclusion: Job['conclusion'], completed: number): Job {
    return {
        id,
        name,
        conclusion,
        completed_at: at(completed),
    };
}

function run(id: number, sha: string, created: number, jobAttempts: Job[][], fields: Partial<Inspected['run']> = {}): Inspected {
    return {
        run: {
            id,
            run_number: id,
            run_attempt: jobAttempts.length,
            head_sha: sha,
            created_at: at(created),
            status: 'completed',
            conclusion: 'success',
            event: 'pull_request',
            html_url: `https://github.com/example/viewer/actions/runs/${id}`,
            head_branch: 'feature',
            repositoryId: 123,
            pullNumbers: [1],
            ...fields,
        },
        attempts: jobAttempts.map((jobs, index) => ({
            number: index + 1,
            jobs,
        })),
    };
}

function mergedPr(number: number, open: number, merge: number, head: string): PullRequest {
    return {
        number,
        created_at: at(open),
        updated_at: at(merge),
        closed_at: at(merge),
        merged_at: at(merge),
        merge_commit_sha: `merge-${number}`,
        base: 'main',
        head,
        headBranch: 'feature',
        repositoryId: 123,
    };
}

function greenPush(id: number, sha: string, extraJobs: Job[] = [], fields: Partial<Inspected['run']> = {}): Inspected {
    const minimal = ['Changed Area Detection', 'Publication Policy', 'Build Browser WASM', 'gates_ok'].map((name, index) => ({
        ...job(id * 10 + index, name, 'success', 169),
        started_at: at(165),
    }));
    return run(id, sha, 150, [[...minimal, ...extraJobs]], {
        event: 'push',
        head_branch: 'main',
        pullNumbers: [],
        ...fields,
    });
}

describe('CI landing telemetry', () => {
    it('counts ready attempts before merge and times the green verdict on each final head', () => {
        const prs = [
            mergedPr(1, 0, 60, 'head-a'),
            mergedPr(2, 100, 130, 'head-b'),
            {...mergedPr(3, 20, 30, 'other-base'), base: 'integration'},
        ];
        const metrics = summarizeLanding(
            [
                run(1, 'old-a', 2, [[job(1, 'draft_gates', 'success', 4)]]),
                run(2, 'old-a', 5, [[job(2, 'Strict Build', 'cancelled', 11)]], {conclusion: 'cancelled'}),
                run(
                    3,
                    'head-a',
                    25,
                    [
                        [job(3, 'gates_ok', 'failure', 34)],
                        [{...job(4, 'gates_ok', 'success', 48), created_at: at(40)}],
                        [{...job(5, 'gates_ok', 'success', 81), created_at: at(70)}],
                    ],
                    {pullNumbers: []},
                ),
                run(4, 'head-b', 110, [[job(6, 'gates_ok', 'success', 126)]], {pullNumbers: [2]}),
                run(5, 'other-base', 23, [[job(7, 'gates_ok', 'success', 29)]], {pullNumbers: [3]}),
                run(6, 'head-a', 28, [[job(8, 'gates_ok', 'success', 38)]], {pullNumbers: [], repositoryId: 555}),
            ],
            prs,
            SCOPE,
        );

        expect(metrics).toMatchObject({
            matrixRunsPerPr: 2,
            prOpenToMergeMedianMin: 45,
            prOpenToMergeP90Min: 60,
            readyMatrixVerdictMedianMin: 12,
            readyMatrixVerdictP90Min: 16,
            samples: {
                mergedPrs: 2,
                readyAttempts: 4,
                readyVerdicts: 2,
            },
        });
    });

    it('weights queued minutes by total elapsed job-minutes from both events', () => {
        const jobs = [
            {...job(10, 'Lint', 'success', 16), created_at: at(6), started_at: at(8)},
            {...job(11, 'Window checks', 'skipped', 48), created_at: at(1), started_at: at(48)},
            {...job(12, 'Rust', null, 181), created_at: at(5), started_at: at(25)},
        ];
        const pushJob = {...job(15, 'Typecheck And Unit Tests', 'failure', 50), created_at: at(20), started_at: at(24)};
        const metrics = summarizeLanding(
            [run(1, 'a', 5, [jobs]), run(2, 'b', 20, [[pushJob]], {event: 'push'}), run(3, 'c', -5, [[{...pushJob, id: 16}]])],
            [],
            SCOPE,
        );
        expect(metrics.queuedJobMinutesShare).toBe(6 / 40);
        expect(metrics.samples).toMatchObject({queuedJobMinutes: 6, totalJobMinutes: 40, attempts: 2});
    });

    it('compares green main merge runs against the minimal proof-reuse job set', () => {
        const prs = [mergedPr(1, 0, 60, 'head-a'), mergedPr(2, 100, 130, 'head-b'), mergedPr(3, 105, 130, 'head-c')];
        const metrics = summarizeLanding(
            [
                greenPush(1, 'merge-1', [{...job(10, 'Lint', 'skipped', 166), started_at: at(166)}]),
                greenPush(2, 'merge-2', [{...job(20, 'Lint', 'success', 166), started_at: at(165)}]),
                greenPush(3, 'merge-3', [], {conclusion: 'failure'}),
                greenPush(4, 'merge-1', [], {head_branch: 'feature/integration'}),
                greenPush(5, 'direct-push'),
            ],
            prs,
            SCOPE,
        );
        expect(metrics.mainReuseShare).toBe(0.5);
        expect(metrics.samples).toMatchObject({
            greenMainMergeRuns: 2,
            reusedMainMergeRuns: 1,
        });
    });

    it('finds same-SHA flips across attempts and replacement runs, excluding both aggregates', () => {
        const metrics = summarizeLanding(
            [
                run(1, 'a', 5, [
                    [
                        job(10, 'Lint', 'failure', 10),
                        job(11, 'gates_ok', 'failure', 11),
                        job(12, 'draft_gates', 'failure', 11),
                        job(13, 'Rust', 'success', 11),
                    ],
                    [job(14, 'Lint', 'failure', 16), job(15, 'Rust', 'failure', 17)],
                    [job(16, 'Lint', 'success', 20), job(17, 'gates_ok', 'success', 21), job(18, 'draft_gates', 'success', 21)],
                ]),
                run(2, 'a', 22, [[job(20, 'Rust', 'success', 23), job(21, 'Browser', 'failure', 25)]]),
                run(3, 'b', 24, [[job(30, 'Browser', 'success', 26)]]),
                run(4, 'a', 30, [[job(40, 'Browser', 'success', 181)]]),
            ],
            [],
            SCOPE,
        );
        expect(metrics.sameShaFlips).toEqual([
            {
                jobName: 'Lint',
                sha: 'a',
                runId: 1,
                attempts: [
                    {
                        runId: 1,
                        attempt: 1,
                        jobId: 10,
                        conclusion: 'failure',
                        url: 'https://github.com/example/viewer/actions/runs/1/job/10',
                    },
                    {
                        runId: 1,
                        attempt: 2,
                        jobId: 14,
                        conclusion: 'failure',
                        url: 'https://github.com/example/viewer/actions/runs/1/job/14',
                    },
                    {
                        runId: 1,
                        attempt: 3,
                        jobId: 16,
                        conclusion: 'success',
                        url: 'https://github.com/example/viewer/actions/runs/1/job/16',
                    },
                ],
            },
            {
                jobName: 'Rust',
                sha: 'a',
                runId: 1,
                attempts: [
                    {
                        runId: 1,
                        attempt: 2,
                        jobId: 15,
                        conclusion: 'failure',
                        url: 'https://github.com/example/viewer/actions/runs/1/job/15',
                    },
                    {
                        runId: 2,
                        attempt: 1,
                        jobId: 20,
                        conclusion: 'success',
                        url: 'https://github.com/example/viewer/actions/runs/2/job/20',
                    },
                ],
            },
        ]);
    });

    it('groups uninterrupted streaks over distinct PR heads and stops at a head with no same-job failure', () => {
        const metrics = summarizeLanding(
            [
                run(1, 'a', 5, [[job(10, 'Lint', 'failure', 10), job(11, 'gates_ok', 'failure', 10)]]),
                run(2, 'a', 11, [[job(20, 'Lint', 'failure', 15)]]),
                run(3, 'b', 16, [[job(30, 'Lint', 'failure', 20), job(31, 'gates_ok', 'failure', 20)]]),
                run(4, 'c', 21, [[job(40, 'Lint', 'failure', 26), job(41, 'draft_gates', 'failure', 26)]]),
                run(5, 'd', 27, [[job(50, 'Lint', 'cancelled', 30), job(51, 'draft_gates', 'failure', 30)]]),
                run(6, 'e', 32, [[job(60, 'Lint', 'failure', 35)]]),
            ],
            [],
            SCOPE,
        );
        expect(metrics.consecutiveHeadSameJobFailures).toEqual([{prNumber: 1, jobName: 'Lint', heads: ['a', 'b', 'c']}]);
    });

    it.each([false, true])('reads both events and all attempts, even when an attempt endpoint returns 502 (%s)', async (unavailable) => {
        const failed = {...job(11, 'Browser Integration', 'failure', 9), steps: [{name: 'Run Vitest', conclusion: 'failure'}]};
        const saved = run(1, 'a', 5, [[failed], [job(12, 'Browser Integration', 'success', 20)]]);
        const pushed = greenPush(2, 'merge-1');
        const runner = vi.fn((args: string[]) => {
            const endpoint = args.find((arg) => arg.startsWith('repos/'));
            if (endpoint?.includes('/pulls?')) {
                return JSON.stringify([mergedPr(1, 0, 60, 'a')]);
            }
            if (endpoint?.includes('event=pull_request')) {
                return JSON.stringify(saved.run);
            }
            if (endpoint?.includes('event=push')) {
                return JSON.stringify(pushed.run);
            }
            if (endpoint?.endsWith('/jobs/11/logs')) {
                return '2026-12-03T00:09:00Z \u001b[31m FAIL \u001b[0m |browser| tests/integration/browser/preview.test.ts > preview > keeps status visible\n';
            }
            if (endpoint?.includes('/runs/1/jobs?filter=all')) {
                expect(args.at(-1)).toContain('select(.run_attempt == 2)');
                return JSON.stringify(job(12, 'Browser Integration', 'success', 20));
            }
            const match = /runs\/(\d+)\/attempts\/(\d+)\/jobs\?/u.exec(endpoint ?? '');
            if (match) {
                if (unavailable && match[1] === '1' && match[2] === '2') {
                    throw new Error('gh: Server Error (HTTP 502)');
                }
                const entry = match[1] === '1' ? saved : pushed;
                const attempt = entry.attempts[Number(match[2]) - 1];
                if (attempt) {
                    return attempt.jobs.map((record) => JSON.stringify(record)).join('\n');
                }
            }
            throw new Error(`Unexpected gh arguments ${args.join(' ')}`);
        });

        const report = await collectLanding(runner, SCOPE);
        expect(runner.mock.calls.filter(([args]) => args.includes('--paginate'))).toHaveLength(unavailable ? 6 : 5);
        expect(
            runner.mock.calls
                .map(([args]) => args.find((arg) => arg.includes('/attempts/')))
                .filter(Boolean)
                .sort(),
        ).toEqual([
            'repos/{owner}/{repo}/actions/runs/1/attempts/1/jobs?per_page=100',
            'repos/{owner}/{repo}/actions/runs/1/attempts/2/jobs?per_page=100',
            'repos/{owner}/{repo}/actions/runs/2/attempts/1/jobs?per_page=100',
        ]);
        expect(report.metrics.samples).toMatchObject({runs: 2, attempts: 3});
        expect(report.flipFindings[0]?.evidence).toEqual([
            {
                jobId: 11,
                tests: [
                    {
                        file: 'tests/integration/browser/preview.test.ts',
                        title: 'preview > keeps status visible',
                    },
                ],
                failedSteps: ['Run Vitest'],
                logAvailable: true,
            },
        ]);
        expect(formatLandingReport(report)).toContain('keeps status visible');
        expect(formatLandingReport(report)).toContain('/actions/runs/1/job/11');
    });
});

const atTargets: Metrics = {
    ...summarizeLanding([], [], SCOPE),
    matrixRunsPerPr: 1.2,
    prOpenToMergeMedianMin: 25,
    prOpenToMergeP90Min: 35,
    readyMatrixVerdictMedianMin: 12,
    readyMatrixVerdictP90Min: 16,
    queuedJobMinutesShare: 0.049,
    mainReuseShare: 0.75,
};

function reportWith(metrics: Metrics) {
    return {
        scope: SCOPE,
        metrics,
        ...evaluateLandingTargets(metrics),
        flipFindings: [],
    };
}

describe('CI landing targets and rolling issue', () => {
    const red = reportWith({...atTargets, queuedJobMinutesShare: 0.05});
    const green = reportWith(atTargets);
    const issue = {number: 13, title: 'CI landing targets regressed', body: 'Previous report'};

    function mockGithub(issues: (typeof issue)[], hasLabel = true) {
        return vi.fn((args: string[]) => {
            if (args[0] === 'issue' && args[1] === 'list') {
                expect(args).toEqual(['issue', 'list', '--label', 'ci-regression', '--state', 'open', '--json', 'number,title,body']);
                return JSON.stringify(issues);
            }
            if (args[0] === 'label' && args[1] === 'list') {
                return JSON.stringify(hasLabel ? [{name: 'ci-regression'}] : []);
            }
            return '';
        });
    }

    it('evaluates every target with its exact boundary and reports missing samples', () => {
        const report = evaluateLandingTargets({
            ...atTargets,
            matrixRunsPerPr: 1.2001,
            prOpenToMergeMedianMin: 26,
            prOpenToMergeP90Min: 36,
            readyMatrixVerdictMedianMin: 13,
            readyMatrixVerdictP90Min: 17,
            sameShaFlips: [{jobName: 'Lint', sha: 'a', runId: 1, attempts: []}],
            queuedJobMinutesShare: 0.05,
            mainReuseShare: 0.7499,
        });
        expect(report.breaches.map(({metric}) => metric)).toEqual([
            'matrixRunsPerPr',
            'prOpenToMergeMedianMin',
            'prOpenToMergeP90Min',
            'readyMatrixVerdictMedianMin',
            'readyMatrixVerdictP90Min',
            'sameShaFlips',
            'queuedJobMinutesShare',
            'mainReuseShare',
        ]);
        expect(red.breaches.map(({metric}) => metric)).toEqual(['queuedJobMinutesShare']);
        expect(green.allGreen).toBe(true);
        const missing = evaluateLandingTargets({...atTargets, mainReuseShare: null});
        expect(missing.breaches).toEqual([]);
        expect(missing.allGreen).toBe(false);
    });

    it('creates the missing label and exactly one rolling issue on a breach', async () => {
        const gh = mockGithub([], false);
        const result = await syncLandingIssue(gh, red);
        expect(result.action).toBe('create');
        expect(result.body).toContain('queuedJobMinutesShare was 5% (target < 5%)');
        expect(gh.mock.calls.slice(1).map(([args]) => args.slice(0, 3))).toEqual([
            ['label', 'list', '--search'],
            ['label', 'create', 'ci-regression'],
            ['issue', 'create', '--title'],
        ]);
        expect(gh).toHaveBeenLastCalledWith(['issue', 'create', '--title', issue.title, '--label', 'ci-regression', '--body', result.body]);
    });

    it('updates the existing issue when targets regress and closes it with the green summary', async () => {
        const gh = mockGithub([issue]);
        const update = await syncLandingIssue(gh, red);
        expect(update).toMatchObject({action: 'update', issueNumber: 13});
        expect(gh).toHaveBeenLastCalledWith(['issue', 'edit', '13', '--body', update.body]);

        const close = await syncLandingIssue(gh, green);
        expect(close.action).toBe('close');
        expect(close.body).toContain('All standing targets met.');
        expect(gh).toHaveBeenLastCalledWith(['issue', 'close', '13', '--comment', close.body]);
    });

    it('leaves identical reports, healthy windows without an issue and unmeasurable windows alone', async () => {
        const identical = mockGithub([{...issue, body: formatLandingReport(red)}]);
        expect((await syncLandingIssue(identical, red)).action).toBe('noop');
        expect(identical).toHaveBeenCalledTimes(1);

        const noIssue = mockGithub([]);
        expect((await syncLandingIssue(noIssue, green)).action).toBe('noop');
        expect(noIssue).toHaveBeenCalledTimes(1);

        const missing = mockGithub([issue]);
        const result = await syncLandingIssue(missing, reportWith({...atTargets, mainReuseShare: null}));
        expect(result.action).toBe('noop');
        expect(result.body).toContain('Some targets have no sample.');
        expect(missing).toHaveBeenCalledTimes(1);
    });

    it('plans each dry-run action and its body using only the issue list', async () => {
        for (const [issues, report, action] of [
            [[], red, 'create'],
            [[issue], red, 'update'],
            [[issue], green, 'close'],
            [[], green, 'noop'],
        ] as const) {
            const gh = mockGithub([...issues]);
            expect(await syncLandingIssue(gh, report, {dryRun: true})).toMatchObject({
                action,
                body: formatLandingReport(report),
            });
            expect(gh).toHaveBeenCalledTimes(1);
        }
    });
});
