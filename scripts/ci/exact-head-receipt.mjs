#!/usr/bin/env node

import {execFileSync} from 'node:child_process';
import {mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import process from 'node:process';
import {fileURLToPath} from 'node:url';
import {parseArgs} from 'node:util';
import {classifyChangedFiles, getChangedFiles} from './classify-changed-areas.mjs';

export const EXACT_HEAD_RECEIPT_SCHEMA_VERSION = 2;
const SUPPORTED_RECEIPT_SCHEMA_VERSIONS = new Set([1, 2]);
export const RECEIPT_ARTIFACT_NAME = 'ci-exact-head-receipt';
export const RECEIPT_FILE_NAME = 'ci-exact-head-receipt.json';
export const BROWSER_WASM_ARTIFACT_NAME = 'browser-wasm';
const RUST_SHARD_TARGETS = new Set(['all', 'lib-bins', 'suite']);
const CATASTROPHE_JOB_NAME = 'Scan Cleanup Catastrophe Oracle';
export const REQUIRED_BASELINE_JOB_NAMES = Object.freeze([
    'Lint',
    'Typecheck',
    'Unit App & Core (1/2)',
    'Unit App & Core (2/2)',
    'Unit Electron & Scripts',
    'Build Browser WASM',
]);

const MAIN_PUSH_RERUN_JOBS = new Set(['publication_policy', 'build_wasm', 'rust', 'scan_cleanup_catastrophe']);
const SHA_PATTERN = /^[a-f0-9]{40}$/u;
const POSITIVE_INTEGER_PATTERN = /^[1-9][0-9]*$/u;
const MAX_RECEIPT_UNCOMPRESSED_BYTES = 1024 * 1024;

/** @param {string | number} attempt */
export function getReceiptArtifactName(attempt) {
    return `${RECEIPT_ARTIFACT_NAME}-attempt-${attempt}`;
}

/**
 * @typedef {'draft_gates' | 'gates_ok'} TGateMode
 * @typedef {{
 *   shard: string,
 *   cache_key: string,
 *   save_cache: boolean,
 *   crates: string[],
 *   exclude: string[],
 *   targets: 'all' | 'lib-bins' | 'suite',
 *   clippy: boolean,
 *   workspace_checks: boolean,
 *   needs_pdf_tools: boolean,
 * }} IRustShardReceiptEntry
 * @typedef {{
 *   schemaVersion: 1 | 2,
 *   repository: string,
 *   workflow: string,
 *   event: string,
 *   baseRef: string,
 *   baseSha: string,
 *   prHeadSha: string,
 *   testedCommitSha: string,
 *   testedTreeSha: string,
 *   runId: string,
 *   runAttempt: string,
 *   gateMode: TGateMode,
 *   nodeVersion: string,
 *   selectedJobs: string[],
 *   passedJobs: string[],
 *   lanes: string[],
 *   browserSpecs: string[],
 *   rustShards?: IRustShardReceiptEntry[],
 *   wasmProducerRunId: string,
 *   wasmProducerAttempt: string,
 *   createdAt: string,
 * }} IExactHeadReceipt
 * @typedef {{
 *   id: number,
 *   run_attempt?: number,
 *   status?: string,
 *   conclusion?: string | null,
 *   event?: string,
 *   head_sha?: string,
 *   repository?: {id?: number | null} | null,
 *   head_repository?: {id?: number | null} | null,
 * }} IGithubWorkflowRun
 * @typedef {{
 *   id: number,
 *   name: string,
 *   expired?: boolean,
 *   workflow_run?: {id?: number | null} | null,
 * }} IGithubArtifact
 * @typedef {{
 *   name: string,
 *   conclusion?: string | null,
 * }} IGithubJob
 * @typedef {{
 *   ghJson?: (endpoint: string) => unknown,
 *   ghBuffer?: (endpoint: string) => Buffer,
 *   gitRevParse?: (rev: string) => string,
 *   classifyMainMerge?: (headSha: string) => {selected: string[], lanes: string[], browser_specs: string[]},
 * }} IReceiptDeps
 */

/** @param {string} value */
function isSha(value) {
    return typeof value === 'string' && SHA_PATTERN.test(value);
}

/** @param {string} value */
function isPositiveInteger(value) {
    return typeof value === 'string' && POSITIVE_INTEGER_PATTERN.test(value);
}

/** @param {unknown} value */
function isStringArray(value) {
    return Array.isArray(value) && value.every((entry) => typeof entry === 'string' && entry.length > 0);
}

/** @param {unknown} value @returns {value is IRustShardReceiptEntry} */
function isValidRustShardEntry(value) {
    if (!value || typeof value !== 'object') {
        return false;
    }
    const candidate = /** @type {Record<string, unknown>} */ (value);
    return (
        typeof candidate.shard === 'string' &&
        candidate.shard.length > 0 &&
        typeof candidate.cache_key === 'string' &&
        candidate.cache_key.length > 0 &&
        typeof candidate.save_cache === 'boolean' &&
        isStringArray(candidate.crates) &&
        isStringArray(candidate.exclude) &&
        typeof candidate.targets === 'string' &&
        RUST_SHARD_TARGETS.has(candidate.targets) &&
        typeof candidate.clippy === 'boolean' &&
        typeof candidate.workspace_checks === 'boolean' &&
        typeof candidate.needs_pdf_tools === 'boolean'
    );
}

/** @param {unknown} value @returns {value is IRustShardReceiptEntry[]} */
function isValidRustShardsArray(value) {
    if (!Array.isArray(value) || !value.every(isValidRustShardEntry)) {
        return false;
    }
    return new Set(value.map((entry) => entry.shard)).size === value.length;
}

/** @param {string} rev */
function defaultGitRevParse(rev) {
    return execFileSync('git', ['rev-parse', '--verify', rev], {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
    }).trim();
}

/** @param {string} endpoint */
function defaultGhJson(endpoint) {
    const raw = execFileSync('gh', ['api', '-H', 'Accept: application/vnd.github+json', endpoint], {
        encoding: 'utf8',
        maxBuffer: 32 * 1024 * 1024,
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    return JSON.parse(raw);
}

/** @param {string} endpoint */
function defaultGhBuffer(endpoint) {
    return execFileSync('gh', ['api', '-H', 'Accept: application/vnd.github+json', endpoint], {
        maxBuffer: 32 * 1024 * 1024,
        stdio: ['ignore', 'pipe', 'pipe'],
    });
}

/**
 * Computes the applicable PR gates for a main merge diff, matching
 * `push-diff-base.sh`'s fast-forward path and `verifiedTree` (which still
 * reruns Rust at full scope whenever Rust is selected).
 * @param {string} headSha
 */
function defaultClassifyMainMerge(headSha) {
    return classifyChangedFiles(getChangedFiles({base: `${headSha}^1`, head: headSha}), {event: 'pull_request'});
}

/**
 * Extracts a single named regular file from a ZIP archive buffer using `unzip`.
 * Rejects archives with extra entries, unexpected names, or payloads exceeding `MAX_RECEIPT_UNCOMPRESSED_BYTES`.
 * @param {Buffer} zipBuffer
 * @param {string} [expectedFileName]
 * @returns {Buffer}
 */
export function extractSingleFileFromZip(zipBuffer, expectedFileName = RECEIPT_FILE_NAME) {
    if (!Buffer.isBuffer(zipBuffer) || zipBuffer.length === 0) {
        throw new Error('Artifact zip buffer is empty or truncated');
    }
    const scratch = mkdtempSync(path.join(tmpdir(), 'evb-receipt-zip-'));
    try {
        const zipPath = path.join(scratch, 'artifact.zip');
        writeFileSync(zipPath, zipBuffer);
        const listing = execFileSync('unzip', ['-Z1', zipPath], {
            encoding: 'utf8',
            maxBuffer: 64 * 1024,
            stdio: ['ignore', 'pipe', 'pipe'],
        }).replace(/\r?\n$/u, '');
        if (listing !== expectedFileName) {
            throw new Error(`Expected single receipt file ${expectedFileName} in artifact zip, found ${JSON.stringify(listing)}`);
        }
        return execFileSync('unzip', ['-p', zipPath, expectedFileName], {
            maxBuffer: MAX_RECEIPT_UNCOMPRESSED_BYTES,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
    } finally {
        rmSync(scratch, {recursive: true, force: true});
    }
}

/** @param {unknown} value @returns {value is IExactHeadReceipt} */
export function isValidExactHeadReceipt(value) {
    if (!value || typeof value !== 'object') {
        return false;
    }
    const candidate = /** @type {Record<string, unknown>} */ (value);
    const hasSupportedSchemaVersion =
        typeof candidate.schemaVersion === 'number' && SUPPORTED_RECEIPT_SCHEMA_VERSIONS.has(candidate.schemaVersion);
    const hasValidRustShards =
        candidate.schemaVersion === 1
            ? candidate.rustShards === undefined || isValidRustShardsArray(candidate.rustShards)
            : isValidRustShardsArray(candidate.rustShards);
    const hasWasmProducer =
        (candidate.wasmProducerRunId === '' && candidate.wasmProducerAttempt === '') ||
        (isPositiveInteger(String(candidate.wasmProducerRunId ?? '')) && isPositiveInteger(String(candidate.wasmProducerAttempt ?? '')));
    return (
        hasSupportedSchemaVersion &&
        typeof candidate.repository === 'string' &&
        candidate.repository.length > 0 &&
        typeof candidate.workflow === 'string' &&
        candidate.workflow.length > 0 &&
        typeof candidate.event === 'string' &&
        candidate.event.length > 0 &&
        typeof candidate.baseRef === 'string' &&
        (candidate.baseSha === '' || isSha(String(candidate.baseSha ?? ''))) &&
        (candidate.prHeadSha === '' || isSha(String(candidate.prHeadSha ?? ''))) &&
        isSha(String(candidate.testedCommitSha ?? '')) &&
        isSha(String(candidate.testedTreeSha ?? '')) &&
        isPositiveInteger(String(candidate.runId ?? '')) &&
        isPositiveInteger(String(candidate.runAttempt ?? '')) &&
        (candidate.gateMode === 'draft_gates' || candidate.gateMode === 'gates_ok') &&
        typeof candidate.nodeVersion === 'string' &&
        candidate.nodeVersion.length > 0 &&
        isStringArray(candidate.selectedJobs) &&
        isStringArray(candidate.passedJobs) &&
        isStringArray(candidate.lanes) &&
        isStringArray(candidate.browserSpecs) &&
        hasValidRustShards &&
        hasWasmProducer &&
        typeof candidate.createdAt === 'string' &&
        Number.isFinite(Date.parse(candidate.createdAt))
    );
}

/**
 * @param {Omit<IExactHeadReceipt, 'schemaVersion' | 'createdAt' | 'rustShards'> & {createdAt?: string, rustShards?: IRustShardReceiptEntry[]}} params
 * @returns {IExactHeadReceipt}
 */
export function createExactHeadReceipt(params) {
    const rustShards =
        params.rustShards === undefined
            ? []
            : Array.isArray(params.rustShards)
              ? params.rustShards.map((entry) =>
                    entry && typeof entry === 'object'
                        ? {
                              ...entry,
                              crates: Array.isArray(entry.crates) ? [...entry.crates] : entry.crates,
                              exclude: Array.isArray(entry.exclude) ? [...entry.exclude] : entry.exclude,
                          }
                        : entry,
                )
              : params.rustShards;
    const receipt = {
        schemaVersion: EXACT_HEAD_RECEIPT_SCHEMA_VERSION,
        repository: params.repository,
        workflow: params.workflow,
        event: params.event,
        baseRef: params.baseRef,
        baseSha: params.baseSha,
        prHeadSha: params.prHeadSha,
        testedCommitSha: params.testedCommitSha,
        testedTreeSha: params.testedTreeSha,
        runId: String(params.runId),
        runAttempt: String(params.runAttempt),
        gateMode: params.gateMode,
        nodeVersion: params.nodeVersion,
        selectedJobs: [...params.selectedJobs],
        passedJobs: [...params.passedJobs],
        lanes: [...(params.lanes ?? [])],
        browserSpecs: [...(params.browserSpecs ?? [])],
        rustShards,
        wasmProducerRunId: String(params.wasmProducerRunId),
        wasmProducerAttempt: String(params.wasmProducerAttempt),
        createdAt: params.createdAt ?? new Date().toISOString(),
    };
    if (!isValidExactHeadReceipt(receipt)) {
        throw new Error('Cannot create invalid exact-head CI receipt');
    }
    return /** @type {IExactHeadReceipt} */ (receipt);
}

/** @param {IGithubWorkflowRun | null | undefined} run */
function isSameRepoRun(run) {
    return (
        run != null &&
        run.repository?.id != null &&
        run.head_repository?.id != null &&
        String(run.repository.id) === String(run.head_repository.id)
    );
}

/** @param {string} repo @param {string} runId @param {IReceiptDeps} deps @returns {IGithubArtifact[]} */
function listRunArtifacts(repo, runId, deps) {
    const ghJson = deps.ghJson ?? defaultGhJson;
    const payload = /** @type {{artifacts?: IGithubArtifact[]}} */ (ghJson(`repos/${repo}/actions/runs/${runId}/artifacts?per_page=100`));
    return Array.isArray(payload?.artifacts) ? payload.artifacts : [];
}

/** @param {IGithubArtifact[]} artifacts @param {string} name @param {string} runId */
function findUnexpiredArtifact(artifacts, name, runId) {
    return artifacts.find(
        (artifact) =>
            artifact.name === name &&
            artifact.expired !== true &&
            (artifact.workflow_run?.id == null || String(artifact.workflow_run.id) === String(runId)),
    );
}

/** @param {string} repo @param {number} artifactId @param {IReceiptDeps} deps @returns {IExactHeadReceipt | null} */
function downloadReceiptArtifact(repo, artifactId, deps) {
    const ghBuffer = deps.ghBuffer ?? defaultGhBuffer;
    const zipBuffer = ghBuffer(`repos/${repo}/actions/artifacts/${artifactId}/zip`);
    const content = extractSingleFileFromZip(zipBuffer).toString('utf8');
    const parsed = JSON.parse(content);
    return isValidExactHeadReceipt(parsed) ? parsed : null;
}

/** @param {string} repo @param {string} runId @param {string} attempt @param {IReceiptDeps} deps @returns {IGithubJob[]} */
function listAttemptJobs(repo, runId, attempt, deps) {
    const ghJson = deps.ghJson ?? defaultGhJson;
    const payload = /** @type {{jobs?: IGithubJob[]}} */ (
        ghJson(`repos/${repo}/actions/runs/${runId}/attempts/${attempt}/jobs?per_page=100`)
    );
    return Array.isArray(payload?.jobs) ? payload.jobs : [];
}

/**
 * @param {IGithubWorkflowRun} run
 * @param {{
 *   repo: string,
 *   workflow: string,
 *   baseRef: string,
 *   prHeadSha: string,
 *   treeSha: string,
 *   nodeVersion: string,
 *   repoId: string,
 *   expectedTestedCommitSha?: string,
 *   expectedWasmProducerAttempt?: string,
 * }} options
 * @param {IReceiptDeps} deps
 * @returns {{valid: true, receipt: IExactHeadReceipt} | {valid: false, reason: string}}
 */
function verifyCandidateBaselineRun(run, options, deps) {
    if (
        !isSameRepoRun(run) ||
        String(run.repository?.id) !== String(options.repoId) ||
        run.status !== 'completed' ||
        run.conclusion !== 'success' ||
        run.event !== 'pull_request' ||
        run.head_sha !== options.prHeadSha
    ) {
        return {valid: false, reason: 'run_not_eligible'};
    }
    const runId = String(run.id);
    const runAttempt = String(run.run_attempt ?? '');
    if (!isPositiveInteger(runId) || !isPositiveInteger(runAttempt)) {
        return {valid: false, reason: 'invalid_run_identity'};
    }

    const artifacts = listRunArtifacts(options.repo, runId, deps);
    const receiptArtifact = findUnexpiredArtifact(artifacts, getReceiptArtifactName(runAttempt), runId);
    if (!receiptArtifact) {
        return {valid: false, reason: 'missing_receipt_artifact'};
    }

    const receipt = downloadReceiptArtifact(options.repo, receiptArtifact.id, deps);
    if (!receipt) {
        return {valid: false, reason: 'invalid_receipt_schema'};
    }
    if (
        !SUPPORTED_RECEIPT_SCHEMA_VERSIONS.has(receipt.schemaVersion) ||
        receipt.repository !== options.repo ||
        receipt.workflow !== options.workflow ||
        receipt.event !== 'pull_request' ||
        receipt.baseRef !== options.baseRef ||
        receipt.prHeadSha !== options.prHeadSha ||
        receipt.testedTreeSha !== options.treeSha ||
        receipt.nodeVersion !== options.nodeVersion ||
        receipt.runId !== runId ||
        receipt.runAttempt !== runAttempt ||
        receipt.wasmProducerRunId !== runId ||
        !isPositiveInteger(receipt.wasmProducerAttempt) ||
        Number(receipt.wasmProducerAttempt) > Number(runAttempt)
    ) {
        return {valid: false, reason: 'receipt_metadata_mismatch'};
    }
    if (options.expectedTestedCommitSha && receipt.testedCommitSha !== options.expectedTestedCommitSha) {
        return {valid: false, reason: 'receipt_commit_mismatch'};
    }
    if (options.expectedWasmProducerAttempt && receipt.wasmProducerAttempt !== options.expectedWasmProducerAttempt) {
        return {valid: false, reason: 'receipt_wasm_attempt_mismatch'};
    }

    const wasmArtifact = findUnexpiredArtifact(artifacts, BROWSER_WASM_ARTIFACT_NAME, receipt.wasmProducerRunId);
    if (!wasmArtifact) {
        return {valid: false, reason: 'missing_wasm_artifact'};
    }

    const jobs = listAttemptJobs(options.repo, runId, runAttempt, deps);
    const succeededJobs = new Set(jobs.filter((job) => job.conclusion === 'success').map((job) => job.name));
    const requiredJobs = [...REQUIRED_BASELINE_JOB_NAMES, receipt.gateMode];
    if (requiredJobs.some((name) => !succeededJobs.has(name))) {
        return {valid: false, reason: 'missing_required_baseline_jobs'};
    }
    if (receipt.wasmProducerAttempt !== runAttempt) {
        const wasmAttemptJobs = listAttemptJobs(options.repo, runId, receipt.wasmProducerAttempt, deps);
        const wasmSucceeded = wasmAttemptJobs.some((job) => job.name === 'Build Browser WASM' && job.conclusion === 'success');
        if (!wasmSucceeded) {
            return {valid: false, reason: 'missing_wasm_producer_job'};
        }
    }

    return {valid: true, receipt};
}

/**
 * @param {{
 *   repo: string,
 *   workflow: string,
 *   baseRef: string,
 *   prHeadSha: string,
 *   treeSha: string,
 *   nodeVersion: string,
 *   headRepoId: string,
 *   repoId: string,
 * }} options
 * @param {IReceiptDeps} [deps]
 */
export function findReusableBaseline(options, deps = {}) {
    try {
        if (!options.headRepoId || !options.repoId || String(options.headRepoId) !== String(options.repoId)) {
            return {reusable: false, reason: 'fork_or_missing_repo_id'};
        }
        if (
            !options.repo ||
            !options.workflow ||
            !options.baseRef ||
            !isSha(options.prHeadSha) ||
            !isSha(options.treeSha) ||
            !options.nodeVersion
        ) {
            return {reusable: false, reason: 'invalid_lookup_parameters'};
        }
        const ghJson = deps.ghJson ?? defaultGhJson;
        const payload = /** @type {{workflow_runs?: IGithubWorkflowRun[]}} */ (
            ghJson(
                `repos/${options.repo}/actions/workflows/${encodeURIComponent(options.workflow)}/runs` +
                    `?event=pull_request&head_sha=${options.prHeadSha}&status=completed&per_page=20`,
            )
        );
        const candidates = (Array.isArray(payload?.workflow_runs) ? payload.workflow_runs : [])
            .filter((run) => run.status === 'completed' && run.conclusion === 'success' && run.event === 'pull_request')
            .sort((left, right) => right.id - left.id);

        if (candidates.length === 0) {
            return {reusable: false, reason: 'no_completed_success_runs'};
        }
        let lastReason = 'no_matching_receipt';
        for (const run of candidates) {
            try {
                const verdict = verifyCandidateBaselineRun(run, options, deps);
                if (verdict.valid) {
                    const {receipt} = verdict;
                    return {
                        reusable: true,
                        runId: receipt.runId,
                        attempt: receipt.runAttempt,
                        testedCommitSha: receipt.testedCommitSha,
                        testedTreeSha: receipt.testedTreeSha,
                        wasmProducerRunId: receipt.wasmProducerRunId,
                        wasmProducerAttempt: receipt.wasmProducerAttempt,
                    };
                }
                lastReason = verdict.reason;
            } catch {
                lastReason = 'candidate_verification_error';
            }
        }
        return {reusable: false, reason: lastReason};
    } catch {
        return {reusable: false, reason: 'api_error'};
    }
}

/**
 * @param {{
 *   repo: string,
 *   workflow: string,
 *   baseRef: string,
 *   prHeadSha: string,
 *   treeSha: string,
 *   nodeVersion: string,
 *   runId: string,
 *   runAttempt: string,
 *   wasmProducerAttempt: string,
 *   testedCommitSha: string,
 *   headRepoId: string,
 *   repoId: string,
 * }} options
 * @param {IReceiptDeps} [deps]
 */
export function verifyReusedBaseline(options, deps = {}) {
    try {
        if (!options.headRepoId || !options.repoId || String(options.headRepoId) !== String(options.repoId)) {
            return {valid: false, reason: 'fork_or_missing_repo_id'};
        }
        if (
            !options.repo ||
            !options.workflow ||
            !options.baseRef ||
            !isSha(options.prHeadSha) ||
            !isSha(options.treeSha) ||
            !isSha(options.testedCommitSha) ||
            !options.nodeVersion ||
            !isPositiveInteger(options.runId) ||
            !isPositiveInteger(options.runAttempt) ||
            !isPositiveInteger(options.wasmProducerAttempt) ||
            Number(options.wasmProducerAttempt) > Number(options.runAttempt)
        ) {
            return {valid: false, reason: 'invalid_verification_parameters'};
        }
        const ghJson = deps.ghJson ?? defaultGhJson;
        const run = /** @type {IGithubWorkflowRun} */ (ghJson(`repos/${options.repo}/actions/runs/${options.runId}`));
        if (String(run?.id) !== options.runId || String(run?.run_attempt ?? '') !== options.runAttempt) {
            return {valid: false, reason: 'run_attempt_mismatch'};
        }
        return verifyCandidateBaselineRun(
            run,
            {
                repo: options.repo,
                workflow: options.workflow,
                baseRef: options.baseRef,
                prHeadSha: options.prHeadSha,
                treeSha: options.treeSha,
                nodeVersion: options.nodeVersion,
                repoId: options.repoId,
                expectedTestedCommitSha: options.testedCommitSha,
                expectedWasmProducerAttempt: options.wasmProducerAttempt,
            },
            deps,
        );
    } catch {
        return {valid: false, reason: 'api_error'};
    }
}

/**
 * @param {{
 *   repo: string,
 *   workflow: string,
 *   baseRef: string,
 *   prHeadSha: string,
 *   headSha: string,
 *   headTreeSha: string,
 *   runId: string,
 *   runAttempt?: string,
 * }} options
 * @param {IReceiptDeps} [deps]
 */
export function verifyMainMerge(options, deps = {}) {
    try {
        if (
            !options.repo ||
            !options.workflow ||
            !options.baseRef ||
            !isSha(options.prHeadSha) ||
            !isSha(options.headSha) ||
            !isSha(options.headTreeSha) ||
            !isPositiveInteger(options.runId) ||
            (options.runAttempt !== undefined && !isPositiveInteger(options.runAttempt))
        ) {
            return {valid: false, reason: 'invalid_verification_parameters'};
        }
        const ghJson = deps.ghJson ?? defaultGhJson;
        const run = /** @type {IGithubWorkflowRun} */ (ghJson(`repos/${options.repo}/actions/runs/${options.runId}`));
        if (
            !isSameRepoRun(run) ||
            String(run.id) !== options.runId ||
            run.status !== 'completed' ||
            run.conclusion !== 'success' ||
            run.event !== 'pull_request' ||
            run.head_sha !== options.prHeadSha
        ) {
            return {valid: false, reason: 'run_not_eligible'};
        }
        const runAttempt = String(run.run_attempt ?? '');
        if (!isPositiveInteger(runAttempt) || (options.runAttempt !== undefined && runAttempt !== options.runAttempt)) {
            return {valid: false, reason: 'run_attempt_mismatch'};
        }
        const artifacts = listRunArtifacts(options.repo, options.runId, deps);
        const receiptArtifact = findUnexpiredArtifact(artifacts, getReceiptArtifactName(runAttempt), options.runId);
        if (!receiptArtifact) {
            return {valid: false, reason: 'missing_receipt_artifact'};
        }
        const receipt = downloadReceiptArtifact(options.repo, receiptArtifact.id, deps);
        if (!receipt) {
            return {valid: false, reason: 'invalid_receipt_schema'};
        }
        if (
            !SUPPORTED_RECEIPT_SCHEMA_VERSIONS.has(receipt.schemaVersion) ||
            receipt.repository !== options.repo ||
            receipt.workflow !== options.workflow ||
            receipt.event !== 'pull_request' ||
            receipt.gateMode !== 'gates_ok' ||
            receipt.baseRef !== options.baseRef ||
            receipt.prHeadSha !== options.prHeadSha ||
            receipt.runId !== options.runId ||
            receipt.runAttempt !== runAttempt ||
            receipt.testedTreeSha !== options.headTreeSha
        ) {
            return {valid: false, reason: 'receipt_metadata_mismatch'};
        }
        const jobs = listAttemptJobs(options.repo, options.runId, runAttempt, deps);
        const succeededJobs = new Set(jobs.filter((job) => job.conclusion === 'success').map((job) => job.name));
        const expectedClassifierJob = `Changed Area Detection (base:${options.baseRef})`;
        if (!succeededJobs.has(expectedClassifierJob) || !succeededJobs.has('gates_ok')) {
            return {valid: false, reason: 'missing_required_merge_jobs'};
        }

        const mergeSelection = (deps.classifyMainMerge ?? defaultClassifyMainMerge)(options.headSha);
        const passedJobs = new Set(receipt.passedJobs);
        const receiptLanes = new Set(receipt.lanes);
        const receiptBrowserSpecs = new Set(receipt.browserSpecs);
        const requiredJobs = mergeSelection.selected.filter((job) => !MAIN_PUSH_RERUN_JOBS.has(job));
        if (
            requiredJobs.some((job) => !passedJobs.has(job)) ||
            mergeSelection.lanes.some((lane) => !receiptLanes.has(lane)) ||
            mergeSelection.browser_specs.some((spec) => !receiptBrowserSpecs.has(spec))
        ) {
            return {valid: false, reason: 'receipt_coverage_insufficient'};
        }
        return {valid: true, receipt};
    } catch {
        return {valid: false, reason: 'api_error'};
    }
}

/**
 * Reads the Rust shard and catastrophe oracle proof from a verified v2
 * pull_request gates_ok receipt, cross-checked against that attempt's job
 * conclusions. Never runs WASM baseline checks and always returns the empty
 * proof on missing, expired, v1, malformed, mismatched, fork-run, or API-error
 * evidence.
 * @param {{
 *   repo: string,
 *   workflow: string,
 *   baseRef: string,
 *   prHeadSha: string,
 *   headTreeSha: string,
 *   runId: string,
 *   runAttempt: string,
 * }} options
 * @param {IReceiptDeps} [deps]
 * @returns {{rustShards: IRustShardReceiptEntry[], catastrophe: boolean}}
 */
export function readRustProof(options, deps = {}) {
    /** @type {{rustShards: IRustShardReceiptEntry[], catastrophe: boolean}} */
    const emptyProof = {rustShards: [], catastrophe: false};
    try {
        if (
            !options.repo ||
            !options.workflow ||
            !options.baseRef ||
            !isSha(options.prHeadSha) ||
            !isSha(options.headTreeSha) ||
            !isPositiveInteger(options.runId) ||
            !isPositiveInteger(options.runAttempt)
        ) {
            return emptyProof;
        }
        const ghJson = deps.ghJson ?? defaultGhJson;
        const run = /** @type {IGithubWorkflowRun} */ (ghJson(`repos/${options.repo}/actions/runs/${options.runId}`));
        if (
            !isSameRepoRun(run) ||
            String(run.id) !== options.runId ||
            String(run.run_attempt ?? '') !== options.runAttempt ||
            run.status !== 'completed' ||
            run.conclusion !== 'success' ||
            run.event !== 'pull_request' ||
            run.head_sha !== options.prHeadSha
        ) {
            return emptyProof;
        }
        const artifacts = listRunArtifacts(options.repo, options.runId, deps);
        const receiptArtifact = findUnexpiredArtifact(artifacts, getReceiptArtifactName(options.runAttempt), options.runId);
        if (!receiptArtifact) {
            return emptyProof;
        }
        const receipt = downloadReceiptArtifact(options.repo, receiptArtifact.id, deps);
        if (!receipt || receipt.schemaVersion !== EXACT_HEAD_RECEIPT_SCHEMA_VERSION) {
            return emptyProof;
        }
        if (
            receipt.repository !== options.repo ||
            receipt.workflow !== options.workflow ||
            receipt.event !== 'pull_request' ||
            receipt.gateMode !== 'gates_ok' ||
            receipt.baseRef !== options.baseRef ||
            receipt.prHeadSha !== options.prHeadSha ||
            receipt.runId !== options.runId ||
            receipt.runAttempt !== options.runAttempt ||
            receipt.testedTreeSha !== options.headTreeSha ||
            !isValidRustShardsArray(receipt.rustShards)
        ) {
            return emptyProof;
        }
        const jobs = listAttemptJobs(options.repo, options.runId, options.runAttempt, deps);
        const succeededJobs = new Set(jobs.filter((job) => job.conclusion === 'success').map((job) => job.name));
        const expectedClassifierJob = `Changed Area Detection (base:${options.baseRef})`;
        if (!succeededJobs.has(expectedClassifierJob) || !succeededJobs.has('gates_ok')) {
            return emptyProof;
        }
        if (!receipt.rustShards.every((entry) => succeededJobs.has(`Rust (${entry.shard})`))) {
            return emptyProof;
        }
        return {
            rustShards: receipt.rustShards.map((entry) => ({
                ...entry,
                crates: [...entry.crates],
                exclude: [...entry.exclude],
            })),
            catastrophe: succeededJobs.has(CATASTROPHE_JOB_NAME),
        };
    } catch {
        return emptyProof;
    }
}

/** @param {string[]} argv */
function parseReceiptCliArgs(argv) {
    return parseArgs({
        args: argv,
        options: {
            write: {type: 'string'},
            'find-reusable-baseline': {type: 'boolean', default: false},
            'verify-reused-baseline': {type: 'boolean', default: false},
            'verify-main-merge': {type: 'boolean', default: false},
            'read-rust-proof': {type: 'boolean', default: false},
            repo: {type: 'string', default: process.env.GITHUB_REPOSITORY ?? ''},
            workflow: {type: 'string', default: 'ci.yml'},
            event: {type: 'string', default: process.env.EVENT_NAME ?? process.env.GITHUB_EVENT_NAME ?? ''},
            'base-ref': {type: 'string', default: process.env.GITHUB_BASE_REF ?? process.env.GITHUB_REF_NAME ?? ''},
            'base-sha': {type: 'string', default: ''},
            'pr-head-sha': {type: 'string', default: ''},
            'head-sha': {type: 'string', default: ''},
            'tree-sha': {type: 'string', default: ''},
            'head-tree-sha': {type: 'string', default: ''},
            'tested-commit-sha': {type: 'string', default: ''},
            'gate-mode': {type: 'string', default: ''},
            'run-id': {type: 'string', default: ''},
            'run-attempt': {type: 'string', default: ''},
            'node-version': {type: 'string', default: process.env.NODE_VERSION ?? ''},
            'selected-json': {type: 'string', default: '[]'},
            'passed-json': {type: 'string', default: '[]'},
            'lanes-json': {type: 'string', default: '[]'},
            'browser-specs-json': {type: 'string', default: '[]'},
            'rust-shards-json': {type: 'string', default: '[]'},
            'wasm-run-id': {type: 'string', default: ''},
            'wasm-attempt': {type: 'string', default: ''},
            'head-repo-id': {type: 'string', default: ''},
            'repo-id': {type: 'string', default: ''},
        },
        strict: true,
    });
}

/** @param {string[]} [argv] @param {IReceiptDeps} [deps] */
export function runExactHeadReceiptCli(argv = process.argv.slice(2), deps = {}) {
    /** @type {ReturnType<typeof parseReceiptCliArgs>['values']} */
    let values;
    try {
        ({values} = parseReceiptCliArgs(argv));
    } catch (error) {
        const optionEnd = argv.indexOf('--');
        const optionArgs = optionEnd === -1 ? argv : argv.slice(0, optionEnd);
        if (optionArgs.includes('--read-rust-proof')) {
            process.stdout.write(`${JSON.stringify({rustShards: [], catastrophe: false})}\n`);
            return 0;
        }
        throw error;
    }

    const gitRevParse = deps.gitRevParse ?? defaultGitRevParse;

    if (values.write) {
        const testedCommitSha = gitRevParse('HEAD^{commit}');
        const testedTreeSha = gitRevParse('HEAD^{tree}');
        const gateMode = values['gate-mode'];
        if (gateMode !== 'draft_gates' && gateMode !== 'gates_ok') {
            throw new Error(`Invalid --gate-mode: ${gateMode}`);
        }
        const receipt = createExactHeadReceipt({
            repository: values.repo,
            workflow: values.workflow,
            event: values.event,
            baseRef: values['base-ref'],
            baseSha: values['base-sha'],
            prHeadSha: values['pr-head-sha'],
            testedCommitSha,
            testedTreeSha,
            runId: values['run-id'] || (process.env.GITHUB_RUN_ID ?? ''),
            runAttempt: values['run-attempt'] || (process.env.GITHUB_RUN_ATTEMPT ?? ''),
            gateMode,
            nodeVersion: values['node-version'],
            selectedJobs: JSON.parse(values['selected-json']),
            passedJobs: JSON.parse(values['passed-json']),
            lanes: JSON.parse(values['lanes-json']),
            browserSpecs: JSON.parse(values['browser-specs-json']),
            rustShards: JSON.parse(values['rust-shards-json']),
            wasmProducerRunId: values['wasm-run-id'],
            wasmProducerAttempt: values['wasm-attempt'],
        });
        mkdirSync(path.dirname(path.resolve(values.write)), {recursive: true});
        writeFileSync(values.write, `${JSON.stringify(receipt)}\n`, 'utf8');
        process.stdout.write(`${JSON.stringify(receipt)}\n`);
        return 0;
    }

    if (values['find-reusable-baseline']) {
        const treeSha = values['tree-sha'] || gitRevParse('HEAD^{tree}');
        const result = findReusableBaseline(
            {
                repo: values.repo,
                workflow: values.workflow,
                baseRef: values['base-ref'],
                prHeadSha: values['pr-head-sha'],
                treeSha,
                nodeVersion: values['node-version'],
                headRepoId: values['head-repo-id'],
                repoId: values['repo-id'],
            },
            deps,
        );
        process.stdout.write(`${JSON.stringify(result)}\n`);
        return 0;
    }

    if (values['verify-reused-baseline']) {
        const treeSha = values['tree-sha'] || gitRevParse('HEAD^{tree}');
        const result = verifyReusedBaseline(
            {
                repo: values.repo,
                workflow: values.workflow,
                baseRef: values['base-ref'],
                prHeadSha: values['pr-head-sha'],
                treeSha,
                nodeVersion: values['node-version'],
                runId: values['run-id'],
                runAttempt: values['run-attempt'],
                wasmProducerAttempt: values['wasm-attempt'],
                testedCommitSha: values['tested-commit-sha'],
                headRepoId: values['head-repo-id'],
                repoId: values['repo-id'],
            },
            deps,
        );
        process.stdout.write(`${JSON.stringify(result)}\n`);
        return result.valid ? 0 : 1;
    }

    if (values['verify-main-merge']) {
        const result = verifyMainMerge(
            {
                repo: values.repo,
                workflow: values.workflow,
                baseRef: values['base-ref'],
                prHeadSha: values['pr-head-sha'],
                headSha: values['head-sha'],
                headTreeSha: values['head-tree-sha'],
                runId: values['run-id'],
                ...(values['run-attempt'] ? {runAttempt: values['run-attempt']} : {}),
            },
            deps,
        );
        process.stdout.write(`${JSON.stringify(result)}\n`);
        return result.valid ? 0 : 1;
    }

    if (values['read-rust-proof']) {
        const result = readRustProof(
            {
                repo: values.repo,
                workflow: values.workflow,
                baseRef: values['base-ref'],
                prHeadSha: values['pr-head-sha'],
                headTreeSha: values['head-tree-sha'],
                runId: values['run-id'],
                runAttempt: values['run-attempt'],
            },
            deps,
        );
        process.stdout.write(`${JSON.stringify(result)}\n`);
        return 0;
    }

    throw new Error(
        'Specify one of --write <path>, --find-reusable-baseline, --verify-reused-baseline, --verify-main-merge, or --read-rust-proof',
    );
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectRun) {
    process.exitCode = runExactHeadReceiptCli();
}
