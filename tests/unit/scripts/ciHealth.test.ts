import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

const ciHealthPath = resolve(process.cwd(), 'scripts/ci/ci-health.mjs');

interface IJobFixture {
    id: number;
    name: string;
    conclusion: string | null;
    created_at?: string | null;
    started_at?: string | null;
    completed_at?: string | null;
}

interface ILandingRunFixture {
    id: number;
    run_number: number;
    run_attempt?: number;
    head_sha: string;
    head_branch: string;
    event: 'pull_request' | 'push';
    status: string;
    conclusion: string | null;
    created_at: string;
    html_url: string;
    repositoryId: number | null;
    pullNumbers: number[];
    trigger_action?: 'opened' | 'synchronize' | 'labeled' | 'reopened' | 'ready_for_review';
}

interface ILandingPrFixture {
    number: number;
    created_at: string;
    closed_at: string | null;
    updated_at: string;
    merged_at: string | null;
    merge_commit_sha: string | null;
    base: string;
    head: string;
    headBranch: string;
    repositoryId: number | null;
}

interface ILandingMetrics {
    runnerMinutesPerLandedPr: number | null;
    triggerCauses: {
        opened: number;
        synchronize: number;
        labeled: number;
        reopened: number;
        ready_for_review: number;
        pull_request_unknown: number;
        push: number;
        rerun: number;
    };
    inferredPrRunPatterns: {
        firstSeenInWindow: number;
        newHead: number;
        sameHeadRetrigger: number;
    };
    samples: {
        mergedPrs: number;
        totalRunnerMinutes: number;
        prRunnerMinutes: number;
        mainRunnerMinutes: number;
        failedOrCancelledRunnerMinutes: number;
        unmatchedRunnerMinutes: number;
        missingTimestampJobCount: number;
        runs: number;
    };
}

interface ITargetEvaluation {
    targets: { metric: string; value: number | null; meets: boolean | null; actual: string; target: string }[];
    breaches: { metric: string; value: number | null; meets: boolean | null; actual: string; target: string }[];
    allGreen: boolean;
}

interface ICiHealthModule {
    summarizeLanding: (
        inspected: { run: ILandingRunFixture; attempts: { number: number; jobs: IJobFixture[] }[] }[],
        prs: ILandingPrFixture[],
        scope: { from: number; to: number; branch: string; workflow: string },
    ) => ILandingMetrics;
    evaluateLandingTargets: (metrics: ILandingMetrics) => ITargetEvaluation;
    collectNonLandingWorkflows: (
        runGh: (args: string[]) => string | Promise<string>,
        scope: { from: number; to: number; branch: string; workflow: string },
    ) => Promise<{ workflow: string; runs: number; sampledRuns?: number; runnerMinutes: number; unavailable: boolean }[]>;
    formatLandingReport: (report: {
        scope: { from: number; to: number; branch: string; workflow: string };
        metrics: ILandingMetrics;
        targets: ITargetEvaluation['targets'];
        breaches: ITargetEvaluation['breaches'];
        allGreen: boolean;
        flipFindings: unknown[];
        nonLandingWorkflows?: { workflow: string; runs: number; sampledRuns?: number; runnerMinutes: number; unavailable: boolean }[];
    }) => string;
    collectLanding: (
        runGh: (args: string[]) => string | Promise<string>,
        scope: { from: number; to: number; branch: string; workflow: string },
    ) => Promise<{ metrics: ILandingMetrics; flipFindings: unknown[]; nonLandingWorkflows: unknown[] }>;
    failedTests: (log: string) => { file: string; title: string }[];
    createNativeGithubApiRunner: (config: {
        token: string;
        repo: string;
        apiBaseUrl?: string;
        fetchImpl?: typeof globalThis.fetch;
        retryDelayMs?: number;
        fallbackGh?: ((args: string[]) => string | Promise<string>) | null;
    }) => (args: string[]) => Promise<string>;
}

const ciHealth = (await import(pathToFileURL(ciHealthPath).href)) as ICiHealthModule;

const WINDOW_FROM = Date.parse('2026-12-01T00:00:00Z');
const WINDOW_TO = Date.parse('2026-12-08T00:00:00Z');
const SCOPE = { from: WINDOW_FROM, to: WINDOW_TO, branch: 'main', workflow: 'ci.yml' };

function makeJob(id: number, overrides: Partial<IJobFixture> = {}): IJobFixture {
    return {
        id,
        name: `Job ${id}`,
        conclusion: 'success',
        created_at: '2026-12-02T10:00:00Z',
        started_at: '2026-12-02T10:01:00Z',
        completed_at: '2026-12-02T10:11:00Z',
        ...overrides,
    };
}

describe('ci-health landing runnerMinutesPerLandedPr', () => {
    it('deduplicates job IDs, excludes skipped/unstarted jobs, and computes breakdowns and trigger causes', () => {
        const prs: ILandingPrFixture[] = [
            {
                number: 101,
                created_at: '2026-12-02T09:50:00Z',
                closed_at: '2026-12-02T11:00:00Z',
                updated_at: '2026-12-02T11:00:00Z',
                merged_at: '2026-12-02T11:00:00Z',
                merge_commit_sha: 'merge101',
                base: 'main',
                head: 'head101b',
                headBranch: 'feat/101',
                repositoryId: 1,
            },
            {
                number: 102,
                created_at: '2026-12-03T09:50:00Z',
                closed_at: '2026-12-03T11:00:00Z',
                updated_at: '2026-12-03T11:00:00Z',
                merged_at: '2026-12-03T11:00:00Z',
                merge_commit_sha: 'merge102',
                base: 'main',
                head: 'head102',
                headBranch: 'feat/102',
                repositoryId: 1,
            },
        ];

        const inspected = [
            {
                run: {
                    id: 1,
                    run_number: 1,
                    run_attempt: 2,
                    head_sha: 'head101a',
                    head_branch: 'feat/101',
                    event: 'pull_request' as const,
                    status: 'completed',
                    conclusion: 'failure',
                    created_at: '2026-12-02T10:00:00Z',
                    html_url: 'https://example.test/runs/1',
                    repositoryId: 1,
                    pullNumbers: [101],
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [
                            // 10m failed job
                            makeJob(10, { conclusion: 'failure' }),
                            // Skipped job must be excluded
                            makeJob(11, {
                                conclusion: 'skipped',
                                started_at: '2026-12-02T10:01:00Z',
                                completed_at: '2026-12-02T10:06:00Z',
                            }),
                            // Unstarted cancelled job must be excluded and not counted as missing timestamp
                            makeJob(12, { conclusion: 'cancelled', started_at: null, completed_at: '2026-12-02T10:02:00Z' }),
                            // Verdict-bearing job missing completed_at counts toward missingTimestampJobCount
                            makeJob(13, { conclusion: 'success', started_at: '2026-12-02T10:01:00Z', completed_at: null }),
                        ],
                    },
                    {
                        number: 2,
                        jobs: [
                            // Duplicate job ID 10 must be deduplicated
                            makeJob(10, { conclusion: 'failure' }),
                            // 20m rerun job on failed run
                            makeJob(14, { started_at: '2026-12-02T10:15:00Z', completed_at: '2026-12-02T10:35:00Z' }),
                        ],
                    },
                ],
            },
            {
                // Same-PR new SHA -> synchronize, 30m success
                run: {
                    id: 2,
                    run_number: 2,
                    run_attempt: 1,
                    head_sha: 'head101b',
                    head_branch: 'feat/101',
                    event: 'pull_request' as const,
                    status: 'completed',
                    conclusion: 'success',
                    created_at: '2026-12-02T10:40:00Z',
                    html_url: 'https://example.test/runs/2',
                    repositoryId: 1,
                    pullNumbers: [101],
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [
                            makeJob(20, { started_at: '2026-12-02T10:41:00Z', completed_at: '2026-12-02T11:11:00Z' }),
                            // In-progress job must be excluded
                            makeJob(21, { conclusion: null, started_at: '2026-12-02T10:41:00Z', completed_at: null }),
                        ],
                    },
                ],
            },
            {
                // Same-PR same SHA -> labeled, 5m cancelled job
                run: {
                    id: 3,
                    run_number: 3,
                    run_attempt: 1,
                    head_sha: 'head101b',
                    head_branch: 'feat/101',
                    event: 'pull_request' as const,
                    status: 'completed',
                    conclusion: 'cancelled',
                    created_at: '2026-12-02T10:45:00Z',
                    html_url: 'https://example.test/runs/3',
                    repositoryId: 1,
                    pullNumbers: [101],
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [
                            makeJob(30, {
                                conclusion: 'cancelled',
                                started_at: '2026-12-02T10:45:00Z',
                                completed_at: '2026-12-02T10:50:00Z',
                            }),
                        ],
                    },
                ],
            },
            {
                // Unmatched PR run (open PR #999 not merged) -> 15m pr + unmatched
                run: {
                    id: 4,
                    run_number: 4,
                    run_attempt: 1,
                    head_sha: 'head999',
                    head_branch: 'feat/999',
                    event: 'pull_request' as const,
                    status: 'completed',
                    conclusion: 'success',
                    created_at: '2026-12-03T10:00:00Z',
                    html_url: 'https://example.test/runs/4',
                    repositoryId: 1,
                    pullNumbers: [999],
                    trigger_action: 'ready_for_review' as const,
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [makeJob(40, { started_at: '2026-12-03T10:00:00Z', completed_at: '2026-12-03T10:15:00Z' })],
                    },
                ],
            },
            {
                // Main push matching merged PR #101 -> 25m main
                run: {
                    id: 5,
                    run_number: 5,
                    run_attempt: 1,
                    head_sha: 'merge101',
                    head_branch: 'main',
                    event: 'push' as const,
                    status: 'completed',
                    conclusion: 'success',
                    created_at: '2026-12-02T11:01:00Z',
                    html_url: 'https://example.test/runs/5',
                    repositoryId: 1,
                    pullNumbers: [],
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [makeJob(50, { started_at: '2026-12-02T11:02:00Z', completed_at: '2026-12-02T11:27:00Z' })],
                    },
                ],
            },
            {
                // Direct main push not matching any merged PR -> 15m main + unmatched
                run: {
                    id: 6,
                    run_number: 6,
                    run_attempt: 1,
                    head_sha: 'direct-main',
                    head_branch: 'main',
                    event: 'push' as const,
                    status: 'completed',
                    conclusion: 'success',
                    created_at: '2026-12-04T11:01:00Z',
                    html_url: 'https://example.test/runs/6',
                    repositoryId: 1,
                    pullNumbers: [],
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [makeJob(60, { started_at: '2026-12-04T11:02:00Z', completed_at: '2026-12-04T11:17:00Z' })],
                    },
                ],
            },
            {
                // Non-main integration branch push must be excluded from landing runner-minutes
                run: {
                    id: 7,
                    run_number: 7,
                    run_attempt: 1,
                    head_sha: 'int-sha',
                    head_branch: 'team/integration',
                    event: 'push' as const,
                    status: 'completed',
                    conclusion: 'success',
                    created_at: '2026-12-04T12:00:00Z',
                    html_url: 'https://example.test/runs/7',
                    repositoryId: 1,
                    pullNumbers: [],
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [makeJob(70, { started_at: '2026-12-04T12:00:00Z', completed_at: '2026-12-04T13:00:00Z' })],
                    },
                ],
            },
        ];

        const metrics = ciHealth.summarizeLanding(inspected, prs, SCOPE);

        // PR minutes: 10 (job 10) + 20 (job 14) + 30 (job 20) + 5 (job 30) + 15 (job 40) = 80
        // Main minutes: 25 (job 50) + 15 (job 60) = 40
        // Total = 120 across 2 merged PRs => 60m/PR
        expect(metrics.samples.prRunnerMinutes).toBe(80);
        expect(metrics.samples.mainRunnerMinutes).toBe(40);
        expect(metrics.samples.totalRunnerMinutes).toBe(120);
        expect(metrics.runnerMinutesPerLandedPr).toBe(60);
        // Failed or cancelled: job 10 (10) + job 14 on failed run (20) + job 30 cancelled (5) = 35
        expect(metrics.samples.failedOrCancelledRunnerMinutes).toBe(35);
        // Unmatched: job 40 (15) + job 60 (15) = 30
        expect(metrics.samples.unmatchedRunnerMinutes).toBe(30);
        expect(metrics.samples.missingTimestampJobCount).toBe(1);
        expect(metrics.triggerCauses).toEqual({
            opened: 0,
            synchronize: 0,
            labeled: 0,
            reopened: 0,
            ready_for_review: 1,
            pull_request_unknown: 3,
            push: 2,
            rerun: 1,
        });
        expect(metrics.inferredPrRunPatterns).toEqual({
            firstSeenInWindow: 1,
            newHead: 1,
            sameHeadRetrigger: 1,
        });
    });

    it('attributes failed attempt runner-minutes even when a later rerun succeeds', () => {
        const inspected = [
            {
                run: {
                    id: 90,
                    run_number: 90,
                    run_attempt: 2,
                    head_sha: 'head90',
                    head_branch: 'feat/90',
                    event: 'pull_request' as const,
                    status: 'completed',
                    conclusion: 'success',
                    created_at: '2026-12-02T10:00:00Z',
                    html_url: 'https://example.test/runs/90',
                    repositoryId: 1,
                    pullNumbers: [101],
                    trigger_action: 'synchronize' as const,
                },
                attempts: [
                    {
                        number: 1,
                        jobs: [
                            // 10m failed job + 8m green sibling job on failed attempt 1 => 18m failed/cancelled
                            makeJob(901, {
                                conclusion: 'failure',
                                started_at: '2026-12-02T10:00:00Z',
                                completed_at: '2026-12-02T10:10:00Z',
                            }),
                            makeJob(902, {
                                conclusion: 'success',
                                started_at: '2026-12-02T10:00:00Z',
                                completed_at: '2026-12-02T10:08:00Z',
                            }),
                        ],
                    },
                    {
                        number: 2,
                        jobs: [
                            // 12m green rerun job on passing attempt 2 => not failed/cancelled
                            makeJob(903, {
                                conclusion: 'success',
                                started_at: '2026-12-02T10:20:00Z',
                                completed_at: '2026-12-02T10:32:00Z',
                            }),
                        ],
                    },
                ],
            },
        ];

        const metrics = ciHealth.summarizeLanding(inspected, [], SCOPE);
        expect(metrics.samples.totalRunnerMinutes).toBe(30);
        expect(metrics.samples.failedOrCancelledRunnerMinutes).toBe(18);
        expect(metrics.triggerCauses.synchronize).toBe(1);
        expect(metrics.triggerCauses.rerun).toBe(1);
    });

    it('evaluates runnerMinutesPerLandedPr against the 200m interim ceiling while displaying the 150m standing target', () => {
        const makeMetrics = (runnerMinutesPerLandedPr: number) => ({
            ...ciHealth.summarizeLanding([], [], SCOPE),
            runnerMinutesPerLandedPr,
        });

        const metInterim = ciHealth.evaluateLandingTargets(makeMetrics(180));
        const metEntry = metInterim.targets.find((entry) => entry.metric === 'runnerMinutesPerLandedPr');
        expect(metEntry).toEqual({
            metric: 'runnerMinutesPerLandedPr',
            value: 180,
            meets: true,
            actual: '180m',
            target: '≤ 200m (standing ≤ 150m)',
        });
        expect(metInterim.breaches.some((entry) => entry.metric === 'runnerMinutesPerLandedPr')).toBe(false);

        const breached = ciHealth.evaluateLandingTargets(makeMetrics(205.5));
        const breachedEntry = breached.targets.find((entry) => entry.metric === 'runnerMinutesPerLandedPr');
        expect(breachedEntry?.meets).toBe(false);
        expect(breachedEntry?.actual).toBe('205.5m');
        expect(breached.breaches.some((entry) => entry.metric === 'runnerMinutesPerLandedPr')).toBe(true);

        const markdown = ciHealth.formatLandingReport({
            scope: SCOPE,
            metrics: makeMetrics(205.5),
            ...breached,
            flipFindings: [],
            nonLandingWorkflows: [
                { workflow: 'ci-nightly.yml', runs: 20, sampledRuns: 15, runnerMinutes: 42.5, unavailable: false },
                { workflow: 'release.yml', runs: 0, sampledRuns: 0, runnerMinutes: 0, unavailable: true },
            ],
        });
        expect(markdown).toContain('| runnerMinutesPerLandedPr | 205.5m | ≤ 200m (standing ≤ 150m) | Breached |');
        expect(markdown).toContain('Runner-minutes:');
        expect(markdown).toContain('Trigger causes:');
        expect(markdown).toContain(
            'Non-landing workflows (outside PR denominator): ci-nightly.yml 42.5m (15/20 runs), release.yml unavailable.',
        );

        const greenMarkdown = ciHealth.formatLandingReport({
            scope: SCOPE,
            metrics: makeMetrics(180),
            targets: metInterim.targets,
            breaches: [],
            allGreen: true,
            flipFindings: [],
        });
        expect(greenMarkdown).toContain('All evaluated limits met.');
    });

    it('excludes non-landing jobs completed after the report window cutoff and keeps completed attempts on active reruns', async () => {
        const summaries = await ciHealth.collectNonLandingWorkflows(async (args) => {
            const endpoint = args.find((arg) => arg.startsWith('repos/')) ?? '';
            if (endpoint.includes('/workflows/release.yml/runs')) {
                return JSON.stringify({
                    id: 700,
                    run_attempt: 2,
                    status: 'in_progress',
                    conclusion: null,
                    created_at: '2026-12-07T23:00:00Z',
                });
            }
            if (endpoint.includes('/runs/700/attempts/1/jobs')) {
                return JSON.stringify(
                    makeJob(701, {
                        started_at: '2026-12-07T23:10:00Z',
                        completed_at: '2026-12-07T23:20:00Z',
                    }),
                );
            }
            if (endpoint.includes('/runs/700/attempts/2/jobs')) {
                return JSON.stringify(
                    makeJob(702, {
                        started_at: '2026-12-08T00:05:00Z',
                        completed_at: '2026-12-08T01:05:00Z',
                    }),
                );
            }
            return '';
        }, SCOPE);

        const releaseSummary = summaries.find((entry) => entry.workflow === 'release.yml');
        expect(releaseSummary).toEqual({
            workflow: 'release.yml',
            runs: 1,
            sampledRuns: 1,
            runnerMinutes: 10,
            unavailable: false,
        });
    });

    it('reads every run of a window that passes the 1,000-run query limit, once each', async () => {
        const RUNS = 1_301;
        const stepMs = Math.floor((WINDOW_TO - WINDOW_FROM) / RUNS / 1_000) * 1_000;
        const runs = Array.from({ length: RUNS }, (_, index) => ({
            id: index + 1,
            run_number: index + 1,
            run_attempt: 1,
            head_sha: `head${index + 1}`,
            head_branch: `feat/${index + 1}`,
            event: 'pull_request',
            status: 'completed',
            conclusion: 'success',
            created_at: new Date(WINDOW_FROM + index * stepMs).toISOString(),
            html_url: `https://example.test/runs/${index + 1}`,
            repositoryId: 1,
            pullNumbers: [],
        }));
        const inspectedRunIds: number[] = [];
        const report = await ciHealth.collectLanding((args) => {
            const endpoint = args.find((arg) => arg.startsWith('repos/')) ?? '';
            const attempt = /\/runs\/(\d+)\/attempts\/1\/jobs/u.exec(endpoint);
            if (attempt) {
                inspectedRunIds.push(Number(attempt[1]));
                return '';
            }
            if (endpoint.includes('/pulls?')) {
                return '[]';
            }
            const created = /event=pull_request&.*created=([^&]+)\.\.([^&]+)/u.exec(endpoint);
            if (!created) {
                return '';
            }
            const [from, to] = [Date.parse(created[1]!), Date.parse(created[2]!)];
            return runs
                .filter((run) => Date.parse(run.created_at) >= from && Date.parse(run.created_at) <= to)
                .reverse()
                .slice(0, 1_000)
                .map((run) => JSON.stringify(run))
                .join('\n');
        }, SCOPE);

        expect(report.metrics.samples.runs).toBe(RUNS);
        expect(inspectedRunIds.sort((left, right) => left - right)).toEqual(runs.map(({ id }) => id));
    });

    it('refuses to report when a window at the 1,000-run limit cannot be split further', async () => {
        const full = Array.from({ length: 1_000 }, (_, index) => JSON.stringify({ id: index + 1 })).join('\n');
        await expect(
            ciHealth.collectLanding((args) => {
                const endpoint = args.find((arg) => arg.startsWith('repos/')) ?? '';
                return endpoint.includes('event=pull_request') ? full : endpoint.includes('/pulls?') ? '[]' : '';
            }, SCOPE),
        ).rejects.toThrow("pull_request reached the Actions API's 1,000-run limit");
    });

    it('names the failed tests of Vitest, cargo test and cargo nextest in a job log, each once', () => {
        const log = [
            'FAIL  unit-core tests/unit/a.test.ts > a suite > a title',
            'test store::tests::keeps_the_file ... FAILED',
            'test store::tests::refuses - should panic ... FAILED',
            'test store::tests::passes ... ok',
            'test result: FAILED. 12 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.20s',
            '        FAIL [   0.123s] (12/345) evb-engine files::tests::reads',
            '     Summary [   4.000s] 345 tests run: 344 passed, 1 failed, 0 skipped',
            '        FAIL [   0.123s] evb-engine files::tests::reads',
        ]
            .map((line) => `2026-12-02T10:11:12.1234567Z ${line}`)
            .join('\n');
        expect(ciHealth.failedTests(log)).toEqual([
            { file: 'tests/unit/a.test.ts', title: 'a suite > a title' },
            { file: 'cargo test', title: 'store::tests::keeps_the_file' },
            { file: 'cargo test', title: 'store::tests::refuses' },
            { file: 'evb-engine', title: 'files::tests::reads' },
        ]);
    });

    it('serves paginated landing REST calls via native fetch with 502 attempt fallback, retries, and gh fallback for non-API commands', async () => {
        const requests: string[] = [];
        let pullListCalls = 0;
        const fallbackCalls: string[][] = [];

        const fetchImpl: typeof globalThis.fetch = async (input) => {
            const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
            requests.push(url);
            if (url.includes('/pulls?') && pullListCalls === 0) {
                pullListCalls += 1;
                return new Response('transient gateway timeout', { status: 504 });
            }
            if (url.includes('/pulls?')) {
                return new Response(
                    JSON.stringify([
                        {
                            number: 42,
                            created_at: '2026-12-02T09:50:00Z',
                            closed_at: '2026-12-02T11:00:00Z',
                            updated_at: '2026-12-02T11:00:00Z',
                            merged_at: '2026-12-02T11:00:00Z',
                            merge_commit_sha: 'merge42',
                            base: { ref: 'main' },
                            head: { sha: 'head42', ref: 'feat/42', repo: { id: 1 } },
                        },
                    ]),
                    { status: 200, headers: { 'content-type': 'application/json' } },
                );
            }
            if (url.includes('/workflows/ci.yml/runs?event=pull_request') && !url.includes('page=2')) {
                return new Response(
                    JSON.stringify({
                        workflow_runs: [
                            {
                                id: 501,
                                run_number: 501,
                                run_attempt: 1,
                                run_started_at: '2026-12-02T10:00:00Z',
                                head_sha: 'head42',
                                head_branch: 'feat/42',
                                event: 'pull_request',
                                status: 'completed',
                                conclusion: 'success',
                                created_at: '2026-12-02T10:00:00Z',
                                html_url: 'https://example.test/runs/501',
                                head_repository: { id: 1 },
                                pull_requests: [{ number: 42 }],
                            },
                        ],
                    }),
                    {
                        status: 200,
                        headers: {
                            'content-type': 'application/json',
                            link: '<https://api.github.com/repos/evb0110/evb-viewer/actions/workflows/ci.yml/runs?event=pull_request&per_page=100&page=2>; rel="next"',
                        },
                    },
                );
            }
            if (url.includes('/workflows/ci.yml/runs?event=pull_request') && url.includes('page=2')) {
                return new Response(JSON.stringify({ workflow_runs: [] }), {
                    status: 200,
                    headers: { 'content-type': 'application/json' },
                });
            }
            if (url.includes('/runs/501/attempts/1/jobs')) {
                return new Response('bad gateway', { status: 502 });
            }
            if (url.includes('/runs/501/jobs?filter=all')) {
                return new Response(
                    JSON.stringify({
                        jobs: [
                            {
                                id: 5011,
                                run_attempt: 1,
                                name: 'Lint',
                                conclusion: 'success',
                                created_at: '2026-12-02T10:00:00Z',
                                started_at: '2026-12-02T10:01:00Z',
                                completed_at: '2026-12-02T10:11:00Z',
                                steps: [{ name: 'Lint', conclusion: 'success' }],
                            },
                            {
                                id: 5012,
                                run_attempt: 2,
                                name: 'Lint',
                                conclusion: 'success',
                                created_at: '2026-12-02T10:20:00Z',
                                started_at: '2026-12-02T10:21:00Z',
                                completed_at: '2026-12-02T10:31:00Z',
                                steps: [{ name: 'Lint', conclusion: 'success' }],
                            },
                        ],
                    }),
                    { status: 200, headers: { 'content-type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ workflow_runs: [] }), {
                status: 200,
                headers: { 'content-type': 'application/json' },
            });
        };

        const runGh = ciHealth.createNativeGithubApiRunner({
            token: 'test-token',
            repo: 'evb0110/evb-viewer',
            fetchImpl,
            retryDelayMs: 0,
            fallbackGh: async (args) => {
                fallbackCalls.push(args);
                return '[]';
            },
        });

        const report = await ciHealth.collectLanding(runGh, SCOPE);
        expect(report.metrics.samples.mergedPrs).toBe(1);
        expect(report.metrics.samples.prRunnerMinutes).toBe(10);
        // Attempt 502 must fall back immediately without retrying 4 times.
        expect(requests.filter((url) => url.includes('/runs/501/attempts/1/jobs'))).toHaveLength(1);
        expect(requests.some((url) => url.includes('/runs/501/jobs?filter=all'))).toBe(true);
        // Transient 504 on pulls must retry and succeed.
        expect(requests.filter((url) => url.includes('/pulls?'))).toHaveLength(2);
        // Pagination Link header followed.
        expect(requests.some((url) => url.includes('page=2'))).toBe(true);
        // Non-API commands delegate to fallbackGh.
        expect(await runGh(['issue', 'list', '--label', 'ci-regression'])).toBe('[]');
        expect(fallbackCalls).toEqual([['issue', 'list', '--label', 'ci-regression']]);
    });
});
