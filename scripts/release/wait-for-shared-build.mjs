// Waits for the same-run shared build producer job (`prepare_shared`) to finish
// and resolves the physical producer attempt, artifact ID, and SHA-256 digest
// for `release-shared-build.tar`.
//
// Usage: node scripts/release/wait-for-shared-build.mjs
//        Reads GITHUB_REPOSITORY, GITHUB_RUN_ID, optional GITHUB_RUN_ATTEMPT,
//        and optional GITHUB_OUTPUT from the environment.
import { appendFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { briefErrorMessage, isTransientGitHubCliError } from './github-workflow-run.mjs';
import { errorMessage, sleep } from './shared.mjs';
import { defaultCommandRunner } from './wait-for-exact-sha-ci.mjs';

export const SHARED_BUILD_JOB_NAME = 'Build shared WASM, renderer, and Electron JS';
export const SHARED_BUILD_ARTIFACT_NAME = 'release-shared-build.tar';
export const SHARED_BUILD_POLL_INTERVAL_MS = 5_000;
export const SHARED_BUILD_TIMEOUT_MS = 20 * 60_000;

const REPOSITORY_PATTERN = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/u;
const POSITIVE_INTEGER_PATTERN = /^[1-9]\d*$/u;
const ARTIFACT_DIGEST_PATTERN = /^sha256:([a-f0-9]{64})$/u;

/**
 * @typedef {{
 *   completed_at?: string | null,
 *   conclusion?: string | null,
 *   created_at?: string | null,
 *   id: number,
 *   name?: string,
 *   run_attempt?: number,
 *   run_id?: number,
 *   started_at?: string | null,
 *   status?: string,
 * }} IWorkflowJob
 */
/**
 * @typedef {{
 *   created_at?: string | null,
 *   digest?: string | null,
 *   expired?: boolean,
 *   id: number,
 *   name?: string,
 * }} IWorkflowArtifact
 */
/** @typedef {(command: string, args: string[], options?: import('node:child_process').ExecFileSyncOptions) => string} TCommandRunner */
/** @typedef {{write: (chunk: string) => unknown}} IWritable */
/** @typedef {{artifactId: string, attempt: string, sha256: string}} ISharedBuildBinding */
/**
 * @typedef {{
 *   currentAttempt?: number | string | undefined,
 *   nowFn?: (() => number) | undefined,
 *   pollIntervalMs?: number | undefined,
 *   repository: string,
 *   runCommand?: TCommandRunner | undefined,
 *   runId: number | string,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown> | void) | undefined,
 *   stderr?: IWritable | undefined,
 *   timeoutMs?: number | undefined,
 * }} IWaitForSharedBuildOptions
 */

/** @param {unknown} value @returns {number} */
function parseTimestampMs(value) {
    if (typeof value !== 'string' || value.trim().length === 0) {
        return Number.NaN;
    }

    return Date.parse(value);
}

/** @param {number | string} value @param {string} label @returns {string} */
function requirePositiveIntegerString(value, label) {
    const normalized = String(value ?? '').trim();
    if (!POSITIVE_INTEGER_PATTERN.test(normalized)) {
        throw new Error(`${label} must be a positive integer (received "${normalized}")`);
    }

    return normalized;
}

/** @param {string} repository @returns {string} */
function requireRepository(repository) {
    const normalized = String(repository ?? '').trim();
    if (!REPOSITORY_PATTERN.test(normalized)) {
        throw new Error(`GITHUB_REPOSITORY must be in owner/repo format (received "${normalized}")`);
    }

    return normalized;
}

/**
 * Parses either a single GitHub REST response object (`{jobs: [...]}`) or the
 * array of page objects produced by `gh api --paginate --slurp`.
 *
 * @template T
 * @param {string} payload
 * @param {'artifacts' | 'jobs'} collectionKey
 * @param {string} context
 * @returns {T[]}
 */
function parsePaginatedCollection(payload, collectionKey, context) {
    let parsed;
    try {
        parsed = JSON.parse(payload);
    } catch (error) {
        throw new Error(`Invalid JSON response while ${context}: ${briefErrorMessage(error)}`, { cause: error });
    }

    if (Array.isArray(parsed)) {
        /** @type {T[]} */
        const items = [];
        for (const page of parsed) {
            if (!page || typeof page !== 'object' || !Array.isArray(page[collectionKey])) {
                throw new Error(`Unexpected paginated GitHub API response while ${context}`);
            }
            items.push(...page[collectionKey]);
        }
        return items;
    }

    if (parsed && typeof parsed === 'object' && Array.isArray(parsed[collectionKey])) {
        return parsed[collectionKey];
    }

    throw new Error(`Unexpected GitHub API response while ${context}`);
}

/**
 * @param {string} repository
 * @param {string} runId
 * @param {TCommandRunner} [runCommand]
 * @returns {IWorkflowJob[]}
 */
export function listRunJobs(repository, runId, runCommand = defaultCommandRunner) {
    const payload = runCommand('gh', [
        'api',
        '--paginate',
        '--slurp',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/${repository}/actions/runs/${runId}/jobs?filter=all&per_page=100`,
    ]);

    return parsePaginatedCollection(payload, 'jobs', `listing jobs for run ${runId}`);
}

/**
 * @param {string} repository
 * @param {string} runId
 * @param {TCommandRunner} [runCommand]
 * @returns {IWorkflowArtifact[]}
 */
export function listSharedBuildArtifacts(repository, runId, runCommand = defaultCommandRunner) {
    const payload = runCommand('gh', [
        'api',
        '--paginate',
        '--slurp',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/${repository}/actions/runs/${runId}/artifacts?name=${encodeURIComponent(SHARED_BUILD_ARTIFACT_NAME)}&per_page=100`,
    ]);

    return parsePaginatedCollection(payload, 'artifacts', `listing ${SHARED_BUILD_ARTIFACT_NAME} artifacts for run ${runId}`);
}

/** @param {IWorkflowJob} left @param {IWorkflowJob} right @returns {number} */
function compareProducerJobs(left, right) {
    const attemptDiff = (left.run_attempt ?? 0) - (right.run_attempt ?? 0);
    if (attemptDiff !== 0) {
        return attemptDiff;
    }

    const leftStart = parseTimestampMs(left.started_at);
    const rightStart = parseTimestampMs(right.started_at);
    const leftFinite = Number.isFinite(leftStart);
    const rightFinite = Number.isFinite(rightStart);
    if (leftFinite !== rightFinite) {
        return leftFinite ? 1 : -1;
    }
    if (leftFinite && rightFinite && leftStart !== rightStart) {
        return leftStart - rightStart;
    }

    return (left.id ?? 0) - (right.id ?? 0);
}

/**
 * Filters run jobs to the exact shared-build producer job (optionally bounded
 * by `currentAttempt`) and returns both all candidate rows and the latest row.
 *
 * @param {IWorkflowJob[]} jobs
 * @param {{currentAttempt?: number | undefined, runId: string}} options
 * @returns {{candidates: IWorkflowJob[], latest: IWorkflowJob | null}}
 */
export function selectLatestProducerJob(jobs, { currentAttempt, runId }) {
    const candidates = jobs.filter((job) => {
        if (!job || typeof job !== 'object') {
            return false;
        }
        if (job.name !== SHARED_BUILD_JOB_NAME) {
            return false;
        }
        if (job.run_id != null && String(job.run_id) !== runId) {
            return false;
        }
        if (!Number.isSafeInteger(job.run_attempt) || (job.run_attempt ?? 0) <= 0) {
            return false;
        }
        if (currentAttempt !== undefined && (job.run_attempt ?? 0) > currentAttempt) {
            return false;
        }
        return true;
    });

    const matchingCurrentAttempt =
        currentAttempt !== undefined ? candidates.filter((job) => job.run_attempt === currentAttempt) : candidates;
    const latest = [...matchingCurrentAttempt].sort(compareProducerJobs).at(-1) ?? null;
    return { candidates, latest };
}

/**
 * On partial workflow reruns, GitHub carries a previously succeeded producer
 * job forward under every later `run_attempt` with distinct job IDs and
 * `created_at` values but identical `started_at` and `completed_at` timestamps,
 * while the archive manifest inside `release-shared-build.tar` remains stamped
 * with the earliest attempt that actually executed the build.
 *
 * @param {IWorkflowJob[]} candidates
 * @param {IWorkflowJob} selectedJob
 * @returns {{physicalAttempt: number, startedAtMs: number}}
 */
export function resolvePhysicalProducerAttempt(candidates, selectedJob) {
    const startedAtMs = parseTimestampMs(selectedJob.started_at);
    if (!Number.isFinite(startedAtMs)) {
        throw new Error(`Shared build job ${selectedJob.id} (attempt ${selectedJob.run_attempt}) is missing a valid started_at timestamp.`);
    }

    const completedAtMs = parseTimestampMs(selectedJob.completed_at);
    const hasCompletedAt = Number.isFinite(completedAtMs);
    const selectedAttempt = /** @type {number} */ (selectedJob.run_attempt);

    const matchingAttempts = candidates
        .filter((row) => {
            if (row.status !== 'completed' || row.conclusion !== 'success') {
                return false;
            }
            if ((row.run_attempt ?? 0) > selectedAttempt) {
                return false;
            }
            if (parseTimestampMs(row.started_at) !== startedAtMs) {
                return false;
            }
            if (hasCompletedAt && parseTimestampMs(row.completed_at) !== completedAtMs) {
                return false;
            }
            return true;
        })
        .map((row) => /** @type {number} */ (row.run_attempt));

    const physicalAttempt = matchingAttempts.length > 0 ? Math.min(...matchingAttempts) : selectedAttempt;
    return { physicalAttempt, startedAtMs };
}

/**
 * Selects the newest unexpired `release-shared-build.tar` artifact created at
 * or after the physical producer started, and extracts its lowercase SHA-256.
 *
 * @param {IWorkflowArtifact[]} artifacts
 * @param {number} producerStartedAtMs
 * @returns {{artifactId: string, sha256: string}}
 */
export function selectSharedBuildArtifact(artifacts, producerStartedAtMs) {
    const namedArtifacts = artifacts.filter(
        (artifact) => artifact && typeof artifact === 'object' && artifact.name === SHARED_BUILD_ARTIFACT_NAME,
    );
    if (namedArtifacts.length === 0) {
        throw new Error(`Shared build artifact "${SHARED_BUILD_ARTIFACT_NAME}" was not found for this run.`);
    }

    const eligible = namedArtifacts
        .map((artifact) => ({
            artifact,
            createdAtMs: parseTimestampMs(artifact.created_at),
        }))
        .filter(({ artifact, createdAtMs }) => {
            if (artifact.expired !== false) {
                return false;
            }
            if (!Number.isSafeInteger(artifact.id) || artifact.id <= 0) {
                return false;
            }
            return Number.isFinite(createdAtMs) && createdAtMs >= producerStartedAtMs;
        })
        .sort((left, right) => {
            if (left.createdAtMs !== right.createdAtMs) {
                return left.createdAtMs - right.createdAtMs;
            }
            return left.artifact.id - right.artifact.id;
        });

    const chosen = eligible.at(-1)?.artifact;
    if (!chosen) {
        throw new Error(
            `No unexpired "${SHARED_BUILD_ARTIFACT_NAME}" artifact created at or after producer start ` +
                `(${new Date(producerStartedAtMs).toISOString()}) was found.`,
        );
    }

    const digestMatch = typeof chosen.digest === 'string' ? ARTIFACT_DIGEST_PATTERN.exec(chosen.digest) : null;
    if (!digestMatch?.[1]) {
        throw new Error(
            `Shared build artifact ${chosen.id} ("${SHARED_BUILD_ARTIFACT_NAME}") has missing or malformed digest ` +
                `"${String(chosen.digest ?? '')}".`,
        );
    }

    return {
        artifactId: String(chosen.id),
        sha256: digestMatch[1],
    };
}

/**
 * Polls the current workflow run until the shared build producer completes
 * successfully, then resolves the physical producer attempt, artifact ID, and
 * SHA-256 digest. Fails immediately on producer non-success or invalid artifact
 * metadata, and retries transient GitHub CLI failures inside the deadline.
 *
 * @param {IWaitForSharedBuildOptions} options
 * @returns {Promise<ISharedBuildBinding>}
 */
export async function waitForSharedBuild({
    currentAttempt,
    nowFn = Date.now,
    pollIntervalMs = SHARED_BUILD_POLL_INTERVAL_MS,
    repository,
    runCommand = defaultCommandRunner,
    runId,
    sleepFn = sleep,
    stderr = { write: (chunk) => process.stderr.write(chunk) },
    timeoutMs = SHARED_BUILD_TIMEOUT_MS,
}) {
    const normalizedRepo = requireRepository(repository);
    const normalizedRunId = requirePositiveIntegerString(runId, 'GITHUB_RUN_ID');
    const normalizedCurrentAttempt =
        currentAttempt !== undefined && String(currentAttempt).trim() !== ''
            ? Number.parseInt(requirePositiveIntegerString(currentAttempt, 'GITHUB_RUN_ATTEMPT'), 10)
            : undefined;

    const startedAt = nowFn();
    let transientFailures = 0;

    while (true) {
        /** @type {IWorkflowJob[]} */
        let jobs;
        try {
            jobs = listRunJobs(normalizedRepo, normalizedRunId, runCommand);
            transientFailures = 0;
        } catch (error) {
            if (!isTransientGitHubCliError(error)) {
                throw error;
            }
            transientFailures += 1;
            if (nowFn() - startedAt >= timeoutMs) {
                throw new Error(
                    `Timed out waiting for shared build after ${Math.round(timeoutMs / 60_000)} minutes; ` +
                        `last GitHub API error: ${briefErrorMessage(error)}`,
                    { cause: error },
                );
            }
            stderr.write(
                `Transient GitHub API error while polling shared build (attempt ${transientFailures}); ` +
                    `retrying: ${briefErrorMessage(error)}\n`,
            );
            await sleepFn(pollIntervalMs);
            continue;
        }

        const { candidates, latest } = selectLatestProducerJob(jobs, {
            currentAttempt: normalizedCurrentAttempt,
            runId: normalizedRunId,
        });

        if (latest && latest.status === 'in_progress') {
            const startedAtMs = parseTimestampMs(latest.started_at);
            if (Number.isFinite(startedAtMs) && Number.isSafeInteger(latest.run_attempt) && (latest.run_attempt ?? 0) > 0) {
                /** @type {IWorkflowArtifact[] | null} */
                let artifacts = null;
                try {
                    artifacts = listSharedBuildArtifacts(normalizedRepo, normalizedRunId, runCommand);
                    transientFailures = 0;
                } catch (error) {
                    if (!isTransientGitHubCliError(error)) {
                        throw error;
                    }
                    transientFailures += 1;
                    stderr.write(
                        `Transient GitHub API error while checking in-progress shared build artifacts (attempt ${transientFailures}); ` +
                            `retrying: ${briefErrorMessage(error)}\n`,
                    );
                }

                if (artifacts !== null) {
                    try {
                        const { artifactId, sha256 } = selectSharedBuildArtifact(artifacts, startedAtMs);
                        return {
                            artifactId,
                            attempt: String(latest.run_attempt),
                            sha256,
                        };
                    } catch {
                        // Artifact is not finalized yet (or still uploading);
                        // keep polling until either a finalized artifact
                        // appears or the producer job reaches `completed`.
                    }
                }
            }
        }

        if (latest && latest.status === 'completed') {
            if (latest.conclusion !== 'success') {
                throw new Error(
                    `Shared build job "${SHARED_BUILD_JOB_NAME}" (attempt ${latest.run_attempt}, id ${latest.id}) ` +
                        `concluded '${latest.conclusion ?? 'unknown'}'.`,
                );
            }

            const { physicalAttempt, startedAtMs } = resolvePhysicalProducerAttempt(candidates, latest);

            /** @type {IWorkflowArtifact[]} */
            let artifacts;
            try {
                artifacts = listSharedBuildArtifacts(normalizedRepo, normalizedRunId, runCommand);
                transientFailures = 0;
            } catch (error) {
                if (!isTransientGitHubCliError(error)) {
                    throw error;
                }
                transientFailures += 1;
                if (nowFn() - startedAt >= timeoutMs) {
                    throw new Error(
                        `Shared build succeeded (attempt ${physicalAttempt}) but artifact lookup kept failing: ` + briefErrorMessage(error),
                        { cause: error },
                    );
                }
                stderr.write(
                    `Transient GitHub API error while reading shared build artifacts (attempt ${transientFailures}); ` +
                        `retrying: ${briefErrorMessage(error)}\n`,
                );
                await sleepFn(pollIntervalMs);
                continue;
            }

            const { artifactId, sha256 } = selectSharedBuildArtifact(artifacts, startedAtMs);
            return {
                artifactId,
                attempt: String(physicalAttempt),
                sha256,
            };
        }

        const elapsedMs = nowFn() - startedAt;
        if (elapsedMs >= timeoutMs) {
            throw new Error(
                latest
                    ? `Shared build job "${SHARED_BUILD_JOB_NAME}" (attempt ${latest.run_attempt}, status: ${latest.status ?? 'unknown'}) ` +
                          `did not complete within ${Math.round(timeoutMs / 60_000)} minutes.`
                    : `Shared build job "${SHARED_BUILD_JOB_NAME}" did not appear for run ${normalizedRunId} ` +
                          `within ${Math.round(timeoutMs / 60_000)} minutes.`,
            );
        }

        stderr.write(
            latest
                ? `Waiting for "${SHARED_BUILD_JOB_NAME}" (attempt ${latest.run_attempt}, status: ${latest.status ?? 'unknown'}, ` +
                      `${Math.round(elapsedMs / 1_000)}s elapsed).\n`
                : `Waiting for "${SHARED_BUILD_JOB_NAME}" to appear in run ${normalizedRunId} (${Math.round(elapsedMs / 1_000)}s elapsed).\n`,
        );
        await sleepFn(pollIntervalMs);
    }
}

/** @param {string} outputPath @param {ISharedBuildBinding} result */
export function writeSharedBuildOutputs(outputPath, result) {
    appendFileSync(outputPath, `attempt=${result.attempt}\nsha256=${result.sha256}\nartifact_id=${result.artifactId}\n`, 'utf8');
}

const isDirectCliRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectCliRun) {
    waitForSharedBuild({
        currentAttempt: process.env.GITHUB_RUN_ATTEMPT,
        repository: process.env.GITHUB_REPOSITORY ?? '',
        runId: process.env.GITHUB_RUN_ID ?? '',
    })
        .then((result) => {
            if (process.env.GITHUB_OUTPUT) {
                writeSharedBuildOutputs(process.env.GITHUB_OUTPUT, result);
            }
            process.stdout.write(
                `Resolved shared build artifact ${result.artifactId} from attempt ${result.attempt} (sha256:${result.sha256}).\n`,
            );
        })
        .catch((error) => {
            process.stderr.write(`::error::${errorMessage(error)}\n`);
            process.exit(1);
        });
}
