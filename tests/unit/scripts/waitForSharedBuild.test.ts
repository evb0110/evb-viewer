import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
    SHARED_BUILD_ARTIFACT_NAME,
    SHARED_BUILD_JOB_NAME,
    SHARED_BUILD_POLL_INTERVAL_MS,
    SHARED_BUILD_TIMEOUT_MS,
    waitForSharedBuild,
    writeSharedBuildOutputs,
} from '@scripts/release/wait-for-shared-build.mjs';

const REPOSITORY = 'evb0110/evb-viewer';
const RUN_ID = '48774259646';
const SHA256_A = '2e3e775a00e24d248fb133d102cdf4a390793ae37b25caf47bd5bc378da1e3c4';
const SHA256_B = 'f0e1d2c3b4a5968778695a4b3c2d1e0f1234567890abcdef0123456789abcdef';

interface IStubJob {
    completed_at?: string | null;
    conclusion?: string | null;
    created_at?: string | null;
    id: number;
    name: string;
    run_attempt: number;
    run_id?: number;
    started_at?: string | null;
    status: string;
}

interface IStubArtifact {
    created_at?: string | null;
    digest?: string | null;
    expired?: boolean;
    id: number;
    name: string;
}

interface IHarnessFrame {
    artifacts?: IStubArtifact[] | Array<{ artifacts: IStubArtifact[] }> | Error;
    jobs: IStubJob[] | Array<{ jobs: IStubJob[] }> | Error;
}

function createHarness(timeline: (pollIndex: number, elapsedMs: number) => IHarnessFrame) {
    let now = 0;
    let jobPollCount = 0;
    const sleeps: number[] = [];
    const commands: string[] = [];
    const stderrLines: string[] = [];

    const nowFn = () => now;
    const sleepFn = (milliseconds: number) => {
        sleeps.push(milliseconds);
        now += milliseconds;
    };

    const runCommand = (command: string, args: string[]) => {
        const spec = args.join(' ');
        commands.push(`${command} ${spec}`);

        if (command === 'gh' && spec.includes(`/actions/runs/${RUN_ID}/jobs?filter=all&per_page=100`)) {
            const frame = timeline(jobPollCount, now);
            jobPollCount += 1;
            if (frame.jobs instanceof Error) {
                throw frame.jobs;
            }
            if (Array.isArray(frame.jobs) && frame.jobs.length > 0 && 'jobs' in frame.jobs[0]!) {
                return JSON.stringify(frame.jobs);
            }
            return JSON.stringify([{ jobs: frame.jobs }]);
        }

        if (command === 'gh' && spec.includes(`/actions/runs/${RUN_ID}/artifacts?name=${SHARED_BUILD_ARTIFACT_NAME}&per_page=100`)) {
            const frame = timeline(Math.max(0, jobPollCount - 1), now);
            const artifacts = frame.artifacts ?? [];
            if (artifacts instanceof Error) {
                throw artifacts;
            }
            if (Array.isArray(artifacts) && artifacts.length > 0 && 'artifacts' in artifacts[0]!) {
                return JSON.stringify(artifacts);
            }
            return JSON.stringify([{ artifacts }]);
        }

        throw new Error(`Unexpected command in harness: ${command} ${spec}`);
    };

    return {
        commands,
        nowFn,
        runCommand,
        sleepFn,
        sleeps,
        stderr: {
            write: (chunk: string) => {
                stderrLines.push(chunk);
                return true;
            },
        },
        stderrLines,
    };
}

describe('waitForSharedBuild', () => {
    it('polls from queued through in_progress to success and writes GITHUB_OUTPUT bindings', async () => {
        const harness = createHarness((poll) => {
            if (poll === 0) {
                return {
                    jobs: [
                        {
                            completed_at: null,
                            conclusion: null,
                            created_at: '2026-12-11T11:34:29Z',
                            id: 1001,
                            name: SHARED_BUILD_JOB_NAME,
                            run_attempt: 1,
                            run_id: Number(RUN_ID),
                            started_at: null,
                            status: 'queued',
                        },
                    ],
                };
            }
            if (poll === 1) {
                return {
                    jobs: [
                        {
                            completed_at: null,
                            conclusion: null,
                            created_at: '2026-12-11T11:34:29Z',
                            id: 1001,
                            name: SHARED_BUILD_JOB_NAME,
                            run_attempt: 1,
                            run_id: Number(RUN_ID),
                            started_at: '2026-12-11T11:34:30Z',
                            status: 'in_progress',
                        },
                    ],
                };
            }
            return {
                artifacts: [
                    {
                        created_at: '2026-12-11T11:36:44Z',
                        digest: `sha256:${SHA256_A}`,
                        expired: false,
                        id: 16517354601,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                jobs: [
                    {
                        completed_at: '2026-12-11T11:36:47Z',
                        conclusion: 'success',
                        created_at: '2026-12-11T11:34:29Z',
                        id: 1001,
                        name: SHARED_BUILD_JOB_NAME,
                        run_attempt: 1,
                        run_id: Number(RUN_ID),
                        started_at: '2026-12-11T11:34:30Z',
                        status: 'completed',
                    },
                ],
            };
        });

        const result = await waitForSharedBuild({
            currentAttempt: '1',
            nowFn: harness.nowFn,
            repository: REPOSITORY,
            runCommand: harness.runCommand,
            runId: RUN_ID,
            sleepFn: harness.sleepFn,
            stderr: harness.stderr,
        });

        expect(result).toEqual({
            artifactId: '16517354601',
            attempt: '1',
            sha256: SHA256_A,
        });
        expect(harness.sleeps).toEqual([SHARED_BUILD_POLL_INTERVAL_MS, SHARED_BUILD_POLL_INTERVAL_MS]);

        const scratch = mkdtempSync(join(tmpdir(), 'evb-wait-shared-'));
        try {
            const outputPath = join(scratch, 'github-output.txt');
            writeSharedBuildOutputs(outputPath, result);
            expect(readFileSync(outputPath, 'utf8')).toBe(`attempt=1\nsha256=${SHA256_A}\nartifact_id=16517354601\n`);
        } finally {
            rmSync(scratch, { force: true, recursive: true });
        }
    });

    it.each(['failure', 'cancelled'])('fails immediately without polling further when the producer concludes %s', async (conclusion) => {
        const harness = createHarness(() => ({
            jobs: [
                {
                    completed_at: '2026-12-11T11:36:47Z',
                    conclusion,
                    created_at: '2026-12-11T11:34:29Z',
                    id: 1001,
                    name: SHARED_BUILD_JOB_NAME,
                    run_attempt: 1,
                    started_at: '2026-12-11T11:34:30Z',
                    status: 'completed',
                },
            ],
        }));

        await expect(
            waitForSharedBuild({
                currentAttempt: '1',
                nowFn: harness.nowFn,
                repository: REPOSITORY,
                runCommand: harness.runCommand,
                runId: RUN_ID,
                sleepFn: harness.sleepFn,
                stderr: harness.stderr,
            }),
        ).rejects.toThrow(new RegExp(`concluded '${conclusion}'`, 'u'));
        expect(harness.sleeps).toEqual([]);
    });

    it('fails cleanly when the 20 minute deadline is exceeded', async () => {
        const harness = createHarness(() => ({
            jobs: [
                {
                    completed_at: null,
                    conclusion: null,
                    created_at: '2026-12-11T11:34:29Z',
                    id: 1001,
                    name: SHARED_BUILD_JOB_NAME,
                    run_attempt: 1,
                    started_at: '2026-12-11T11:34:30Z',
                    status: 'in_progress',
                },
            ],
        }));

        await expect(
            waitForSharedBuild({
                currentAttempt: '1',
                nowFn: harness.nowFn,
                repository: REPOSITORY,
                runCommand: harness.runCommand,
                runId: RUN_ID,
                sleepFn: harness.sleepFn,
                stderr: harness.stderr,
            }),
        ).rejects.toThrow(/did not complete within 20 minutes/u);
        expect(harness.sleeps.length).toBe(SHARED_BUILD_TIMEOUT_MS / SHARED_BUILD_POLL_INTERVAL_MS);
    });

    it('fails cleanly when the shared build artifact is missing, expired, or created before producer start', async () => {
        const succeededJob: IStubJob = {
            completed_at: '2026-12-11T11:36:47Z',
            conclusion: 'success',
            created_at: '2026-12-11T11:34:29Z',
            id: 1001,
            name: SHARED_BUILD_JOB_NAME,
            run_attempt: 1,
            started_at: '2026-12-11T11:34:30Z',
            status: 'completed',
        };

        for (const [label, artifacts, expectedError] of [
            ['missing', [], /was not found for this run/u],
            [
                'expired',
                [
                    {
                        created_at: '2026-12-11T11:36:44Z',
                        digest: `sha256:${SHA256_A}`,
                        expired: true,
                        id: 2001,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                /No unexpired "release-shared-build\.tar" artifact/u,
            ],
            [
                'created before producer start',
                [
                    {
                        created_at: '2026-12-11T11:34:29Z',
                        digest: `sha256:${SHA256_A}`,
                        expired: false,
                        id: 2002,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                /No unexpired "release-shared-build\.tar" artifact/u,
            ],
        ] as const) {
            const harness = createHarness(() => ({
                artifacts: [...artifacts],
                jobs: [succeededJob],
            }));

            await expect(
                waitForSharedBuild({
                    currentAttempt: '1',
                    nowFn: harness.nowFn,
                    repository: REPOSITORY,
                    runCommand: harness.runCommand,
                    runId: RUN_ID,
                    sleepFn: harness.sleepFn,
                    stderr: harness.stderr,
                }),
                label,
            ).rejects.toThrow(expectedError);
            expect(harness.sleeps).toEqual([]);
        }
    });

    it.each([null, '', 'md5:deadbeef', 'sha256:short', `sha256:${SHA256_A.toUpperCase()}`])(
        'fails cleanly when the artifact digest is missing or malformed (%s)',
        async (digest) => {
            const harness = createHarness(() => ({
                artifacts: [
                    {
                        created_at: '2026-12-11T11:36:44Z',
                        digest,
                        expired: false,
                        id: 3001,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                jobs: [
                    {
                        completed_at: '2026-12-11T11:36:47Z',
                        conclusion: 'success',
                        created_at: '2026-12-11T11:34:29Z',
                        id: 1001,
                        name: SHARED_BUILD_JOB_NAME,
                        run_attempt: 1,
                        started_at: '2026-12-11T11:34:30Z',
                        status: 'completed',
                    },
                ],
            }));

            await expect(
                waitForSharedBuild({
                    currentAttempt: '1',
                    nowFn: harness.nowFn,
                    repository: REPOSITORY,
                    runCommand: harness.runCommand,
                    runId: RUN_ID,
                    sleepFn: harness.sleepFn,
                    stderr: harness.stderr,
                }),
            ).rejects.toThrow(/missing or malformed digest/u);
        },
    );

    it('resolves carried-forward partial rerun copies (live run 48774259646 shape) back to physical attempt 1', async () => {
        // GitHub returns the carried-forward successful producer under every
        // attempt 1..6 with distinct ids and created_at values, but identical
        // started_at and completed_at timestamps, while the manifest inside
        // release-shared-build.tar stays stamped with attempt 1.
        const carriedForwardJobs: IStubJob[] = [
            {
                completed_at: '2026-12-11T11:36:47Z',
                conclusion: 'success',
                created_at: '2026-12-11T11:34:29Z',
                id: 149946184714,
                name: SHARED_BUILD_JOB_NAME,
                run_attempt: 1,
                started_at: '2026-12-11T11:34:30Z',
                status: 'completed',
            },
            {
                completed_at: '2026-12-11T11:36:47Z',
                conclusion: 'success',
                created_at: '2026-12-11T11:48:25Z',
                id: 149953567564,
                name: SHARED_BUILD_JOB_NAME,
                run_attempt: 2,
                started_at: '2026-12-11T11:34:30Z',
                status: 'completed',
            },
            {
                completed_at: '2026-12-11T11:36:47Z',
                conclusion: 'success',
                created_at: '2026-12-11T11:54:23Z',
                id: 149956676878,
                name: SHARED_BUILD_JOB_NAME,
                run_attempt: 3,
                started_at: '2026-12-11T11:34:30Z',
                status: 'completed',
            },
            {
                completed_at: '2026-12-11T11:36:47Z',
                conclusion: 'success',
                created_at: '2026-12-11T13:37:33Z',
                id: 150013741017,
                name: SHARED_BUILD_JOB_NAME,
                run_attempt: 4,
                started_at: '2026-12-11T11:34:30Z',
                status: 'completed',
            },
            {
                completed_at: '2026-12-11T11:36:47Z',
                conclusion: 'success',
                created_at: '2026-12-11T13:41:51Z',
                id: 150016229866,
                name: SHARED_BUILD_JOB_NAME,
                run_attempt: 5,
                started_at: '2026-12-11T11:34:30Z',
                status: 'completed',
            },
            {
                completed_at: '2026-12-11T11:36:47Z',
                conclusion: 'success',
                created_at: '2026-12-11T13:48:52Z',
                id: 150020374668,
                name: SHARED_BUILD_JOB_NAME,
                run_attempt: 6,
                started_at: '2026-12-11T11:34:30Z',
                status: 'completed',
            },
        ];

        const harness = createHarness(() => ({
            artifacts: [
                {
                    created_at: '2026-12-11T11:36:44Z',
                    digest: `sha256:${SHA256_A}`,
                    expired: false,
                    id: 16517354601,
                    name: SHARED_BUILD_ARTIFACT_NAME,
                },
            ],
            jobs: [{ jobs: carriedForwardJobs.slice(0, 3) }, { jobs: carriedForwardJobs.slice(3) }],
        }));

        await expect(
            waitForSharedBuild({
                currentAttempt: '6',
                nowFn: harness.nowFn,
                repository: REPOSITORY,
                runCommand: harness.runCommand,
                runId: RUN_ID,
                sleepFn: harness.sleepFn,
                stderr: harness.stderr,
            }),
        ).resolves.toEqual({
            artifactId: '16517354601',
            attempt: '1',
            sha256: SHA256_A,
        });
        expect(harness.sleeps).toEqual([]);
    });

    it('waits for a true producer rerun and binds to the new attempt and newer artifact', async () => {
        const attempt1Job: IStubJob = {
            completed_at: '2026-12-11T09:02:00Z',
            conclusion: 'success',
            created_at: '2026-12-11T09:00:00Z',
            id: 5001,
            name: SHARED_BUILD_JOB_NAME,
            run_attempt: 1,
            started_at: '2026-12-11T09:00:02Z',
            status: 'completed',
        };
        const attempt1Artifact: IStubArtifact = {
            created_at: '2026-12-11T09:01:55Z',
            digest: `sha256:${SHA256_A}`,
            expired: false,
            id: 6001,
            name: SHARED_BUILD_ARTIFACT_NAME,
        };

        const harness = createHarness((poll) => {
            if (poll === 0) {
                return {
                    artifacts: [attempt1Artifact],
                    jobs: [attempt1Job],
                };
            }
            if (poll === 1) {
                return {
                    artifacts: [attempt1Artifact],
                    jobs: [
                        attempt1Job,
                        {
                            completed_at: null,
                            conclusion: null,
                            created_at: '2026-12-11T09:10:00Z',
                            id: 5002,
                            name: SHARED_BUILD_JOB_NAME,
                            run_attempt: 2,
                            started_at: '2026-12-11T09:10:03Z',
                            status: 'queued',
                        },
                    ],
                };
            }
            return {
                artifacts: [
                    attempt1Artifact,
                    {
                        created_at: '2026-12-11T09:12:15Z',
                        digest: `sha256:${SHA256_B}`,
                        expired: false,
                        id: 6002,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                jobs: [
                    attempt1Job,
                    {
                        completed_at: '2026-12-11T09:12:20Z',
                        conclusion: 'success',
                        created_at: '2026-12-11T09:10:00Z',
                        id: 5002,
                        name: SHARED_BUILD_JOB_NAME,
                        run_attempt: 2,
                        started_at: '2026-12-11T09:10:03Z',
                        status: 'completed',
                    },
                ],
            };
        });

        await expect(
            waitForSharedBuild({
                currentAttempt: '2',
                nowFn: harness.nowFn,
                repository: REPOSITORY,
                runCommand: harness.runCommand,
                runId: RUN_ID,
                sleepFn: harness.sleepFn,
                stderr: harness.stderr,
            }),
        ).resolves.toEqual({
            artifactId: '6002',
            attempt: '2',
            sha256: SHA256_B,
        });
        expect(harness.sleeps).toEqual([SHARED_BUILD_POLL_INTERVAL_MS, SHARED_BUILD_POLL_INTERVAL_MS]);
    });

    it('retries transient GitHub API errors inside the deadline and fails immediately on non-transient errors', async () => {
        const succeededJob: IStubJob = {
            completed_at: '2026-12-11T11:36:47Z',
            conclusion: 'success',
            created_at: '2026-12-11T11:34:29Z',
            id: 1001,
            name: SHARED_BUILD_JOB_NAME,
            run_attempt: 1,
            started_at: '2026-12-11T11:34:30Z',
            status: 'completed',
        };
        const harness = createHarness((poll) => {
            if (poll === 0) {
                return { jobs: new Error('TLS handshake timeout') };
            }
            if (poll === 1) {
                return {
                    artifacts: new Error('503 Service Unavailable'),
                    jobs: [succeededJob],
                };
            }
            return {
                artifacts: [
                    {
                        created_at: '2026-12-11T11:36:44Z',
                        digest: `sha256:${SHA256_A}`,
                        expired: false,
                        id: 7001,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                jobs: [succeededJob],
            };
        });

        await expect(
            waitForSharedBuild({
                currentAttempt: '1',
                nowFn: harness.nowFn,
                repository: REPOSITORY,
                runCommand: harness.runCommand,
                runId: RUN_ID,
                sleepFn: harness.sleepFn,
                stderr: harness.stderr,
            }),
        ).resolves.toEqual({
            artifactId: '7001',
            attempt: '1',
            sha256: SHA256_A,
        });
        expect(harness.sleeps).toEqual([SHARED_BUILD_POLL_INTERVAL_MS, SHARED_BUILD_POLL_INTERVAL_MS]);
        expect(harness.stderrLines.some((line) => line.includes('TLS handshake timeout'))).toBe(true);
        expect(harness.stderrLines.some((line) => line.includes('503 Service Unavailable'))).toBe(true);

        const fatalHarness = createHarness(() => ({
            jobs: new Error('gh: Resource not accessible by integration (HTTP 403)'),
        }));
        await expect(
            waitForSharedBuild({
                currentAttempt: '1',
                nowFn: fatalHarness.nowFn,
                repository: REPOSITORY,
                runCommand: fatalHarness.runCommand,
                runId: RUN_ID,
                sleepFn: fatalHarness.sleepFn,
                stderr: fatalHarness.stderr,
            }),
        ).rejects.toThrow(/HTTP 403/u);
        expect(fatalHarness.sleeps).toEqual([]);
    });

    it('uses a 5s poll interval and unblocks as soon as an in-progress producer finalizes its artifact', async () => {
        expect(SHARED_BUILD_POLL_INTERVAL_MS).toBe(5_000);

        const attempt1Artifact: IStubArtifact = {
            created_at: '2026-12-11T09:01:55Z',
            digest: `sha256:${SHA256_A}`,
            expired: false,
            id: 6001,
            name: SHARED_BUILD_ARTIFACT_NAME,
        };
        const attempt2InProgress: IStubJob = {
            completed_at: null,
            conclusion: null,
            created_at: '2026-12-11T09:10:00Z',
            id: 5002,
            name: SHARED_BUILD_JOB_NAME,
            run_attempt: 2,
            started_at: '2026-12-11T09:10:03Z',
            status: 'in_progress',
        };

        const harness = createHarness((poll) => {
            if (poll === 0) {
                // Only attempt 1's stale artifact exists while attempt 2 is building.
                return {
                    artifacts: [attempt1Artifact],
                    jobs: [attempt2InProgress],
                };
            }
            if (poll === 1) {
                // Artifact listed before digest is finalized.
                return {
                    artifacts: [
                        attempt1Artifact,
                        {
                            created_at: '2026-12-11T09:11:10Z',
                            digest: null,
                            expired: false,
                            id: 6002,
                            name: SHARED_BUILD_ARTIFACT_NAME,
                        },
                    ],
                    jobs: [attempt2InProgress],
                };
            }
            // Finalized artifact uploaded while prepare_shared still uploads Sentry maps.
            return {
                artifacts: [
                    attempt1Artifact,
                    {
                        created_at: '2026-12-11T09:11:10Z',
                        digest: `sha256:${SHA256_B}`,
                        expired: false,
                        id: 6002,
                        name: SHARED_BUILD_ARTIFACT_NAME,
                    },
                ],
                jobs: [attempt2InProgress],
            };
        });

        await expect(
            waitForSharedBuild({
                currentAttempt: '2',
                nowFn: harness.nowFn,
                repository: REPOSITORY,
                runCommand: harness.runCommand,
                runId: RUN_ID,
                sleepFn: harness.sleepFn,
                stderr: harness.stderr,
            }),
        ).resolves.toEqual({
            artifactId: '6002',
            attempt: '2',
            sha256: SHA256_B,
        });
        expect(harness.sleeps).toEqual([5_000, 5_000]);
    });
});
