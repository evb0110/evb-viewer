#!/usr/bin/env node
// Compact eval history record wrapper and comparator:
// - Wraps raw suite reports (e.g. stroke-weight/report.json) into canonical v1 eval records.
// - Compares a current eval record against both a rolling 7-run median (with MAD floor)
//   and a pinned Git reference ceiling so slow drift cannot creep past reference.
// - Supports bounded GitHub Actions artifact lookup (`--compare-github-artifacts`) with
//   graceful `no-samples` reporting on day 1.

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual, parseArgs } from 'node:util';

export const EVAL_SCHEMA_VERSION = 1;
export const DEFAULT_HISTORY_WINDOW = 7;
export const DEFAULT_MIN_SAMPLES = 3;
export const DEFAULT_ARTIFACT_LIMIT = 30;
export const DEFAULT_ARTIFACT_NAME = 'stroke-weight-eval';

/**
 * @typedef {{os: string, image: string, arch: string}} IRunnerClass
 * @typedef {{
 *   schemaVersion: 1,
 *   suite: string,
 *   recordedAt: string,
 *   commitSha: string | null,
 *   treeHash: string | null,
 *   runId: string | null,
 *   runAttempt: string | null,
 *   runnerClass: IRunnerClass,
 *   identity: Record<string, unknown>,
 *   provenance: Record<string, unknown>,
 *   status: 'pass' | 'fail',
 *   metrics: Record<string, number>,
 * }} IEvalRecord
 * @typedef {{
 *   metric: string,
 *   kind: 'hard' | 'reference' | 'rolling',
 *   severity: 'fail' | 'advisory',
 *   actual: unknown,
 *   expected: unknown,
 *   threshold: unknown,
 *   message: string,
 * }} IEvalBreach
 */

/** @param {unknown} value @returns {string} */
function canonicalJson(value) {
    if (value === null || typeof value !== 'object') {
        return JSON.stringify(value);
    }
    if (Array.isArray(value)) {
        return `[${value.map((item) => canonicalJson(item)).join(',')}]`;
    }
    const entries = Object.entries(/** @type {Record<string, unknown>} */ (value))
        .filter(([, entryValue]) => entryValue !== undefined)
        .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${entries.map(([key, entryValue]) => `${JSON.stringify(key)}:${canonicalJson(entryValue)}`).join(',')}}`;
}

/** @param {unknown} value @returns {string} */
export function hashCanonical(value) {
    return createHash('sha256').update(canonicalJson(value)).digest('hex');
}

/** @param {number[]} values @returns {number} */
export function median(values) {
    if (values.length === 0) {
        throw new Error('median requires at least one value');
    }
    const sorted = [...values].sort((a, b) => a - b);
    const mid = Math.floor(sorted.length / 2);
    const upper = sorted[mid] ?? 0;
    const lower = sorted[mid - 1] ?? upper;
    return sorted.length % 2 === 1 ? upper : (lower + upper) / 2;
}

/** @param {number[]} values @param {number} [center] @returns {number} */
export function medianAbsoluteDeviation(values, center = median(values)) {
    return median(values.map((value) => Math.abs(value - center)));
}

/**
 * Wraps a raw stroke-weight oracle v3 report (`stroke-weight/report.json`) into a
 * canonical schemaVersion 1 eval record.
 * @param {Record<string, any>} rawReport
 * @param {{
 *   recordedAt?: string,
 *   commitSha?: string | null,
 *   treeHash?: string | null,
 *   runId?: string | number | null,
 *   runAttempt?: string | number | null,
 *   runnerClass?: Partial<IRunnerClass>,
 *   identity?: Record<string, unknown>,
 *   provenance?: Record<string, unknown>,
 * }} [meta]
 * @returns {IEvalRecord}
 */
export function wrapStrokeWeightReport(rawReport, meta = {}) {
    if (!rawReport || rawReport.schemaVersion !== 3 || !rawReport.summary || !Array.isArray(rawReport.pages)) {
        throw new Error('wrapStrokeWeightReport requires a schemaVersion 3 stroke-weight report');
    }

    const sortedPages = [...rawReport.pages].sort((a, b) => String(a.imageName ?? '').localeCompare(String(b.imageName ?? '')));
    const pageIdentity = sortedPages.map((page) => ({
        imageName: page.imageName,
        raster: page.raster ?? null,
    }));

    /** @type {Record<string, number>} */
    const metrics = {
        'summary.corpusMaxP95P50Ratio': Number(rawReport.summary.corpusMaxP95P50Ratio ?? 0),
        'summary.offenderCount': Number(rawReport.summary.offenderCount ?? 0),
        'summary.subFloorComponentCount': Number(rawReport.summary.subFloorComponentCount ?? 0),
    };
    for (const page of sortedPages) {
        const name = String(page.imageName);
        metrics[`page.${name}.maxLineP95P50Ratio`] = Number(page.maxLineP95P50Ratio ?? 0);
        metrics[`page.${name}.offenderCount`] = Number(page.offenderCount ?? 0);
        metrics[`page.${name}.subFloorComponentCount`] = Number(page.subFloorComponentCount ?? 0);
    }

    const gatePass = rawReport.summary.gatePass === true && Number(rawReport.summary.offenderCount) === 0;

    return {
        schemaVersion: EVAL_SCHEMA_VERSION,
        suite: 'stroke-weight',
        recordedAt: meta.recordedAt ?? new Date().toISOString(),
        commitSha: meta.commitSha ?? null,
        treeHash: meta.treeHash ?? null,
        runId: meta.runId != null ? String(meta.runId) : null,
        runAttempt: meta.runAttempt != null ? String(meta.runAttempt) : null,
        runnerClass: {
            os: meta.runnerClass?.os ?? 'unknown',
            image: meta.runnerClass?.image ?? 'unknown',
            arch: meta.runnerClass?.arch ?? 'unknown',
        },
        identity: {
            reportSchemaVersion: rawReport.schemaVersion,
            oracle: rawReport.oracle ?? null,
            dpi: rawReport.inputs?.dpi ?? null,
            calibrationHash: hashCanonical(rawReport.calibration ?? null),
            pagesHash: hashCanonical(pageIdentity),
            ...(meta.identity ?? {}),
        },
        provenance: {
            wasmBuildIds: meta.provenance?.wasmBuildIds ?? null,
            workerSha256: meta.provenance?.workerSha256 ?? null,
            ...(meta.provenance ?? {}),
        },
        status: gatePass ? 'pass' : 'fail',
        metrics,
    };
}

/** @param {string} metric @returns {{absFloor: number, relFloor: number, referenceTolerance: number, hardMax?: number}} */
function resolveStrokeWeightMetricRule(metric) {
    if (metric.endsWith('.offenderCount')) {
        return {
            hardMax: 0,
            absFloor: 0,
            relFloor: 0,
            referenceTolerance: 0,
        };
    }
    if (metric.endsWith('.subFloorComponentCount')) {
        return {
            absFloor: 1,
            relFloor: 0.1,
            referenceTolerance: 0,
        };
    }
    return {
        absFloor: 0.05,
        relFloor: 0.03,
        referenceTolerance: 1e-6,
    };
}

/** @param {IEvalRecord} current @param {IEvalRecord | null | undefined} record @returns {boolean} */
function isComparableHistoryRecord(current, record) {
    if (!record || record.schemaVersion !== EVAL_SCHEMA_VERSION) {
        return false;
    }
    if (record.status !== 'pass') {
        return false;
    }
    if (record.suite !== current.suite) {
        return false;
    }
    if (!isDeepStrictEqual(record.runnerClass, current.runnerClass)) {
        return false;
    }
    if (!isDeepStrictEqual(record.identity ?? {}, current.identity ?? {})) {
        return false;
    }
    if (
        current.runId != null &&
        record.runId === current.runId &&
        (current.runAttempt == null || record.runAttempt === current.runAttempt)
    ) {
        return false;
    }
    return true;
}

/** @param {IEvalRecord} record @returns {number} */
function recordSortTime(record) {
    const parsed = Date.parse(record.recordedAt ?? '');
    return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * Compares a current stroke-weight eval record against accepted comparable history
 * (rolling 7-run median) and an optional pinned reference record ceiling.
 * @param {IEvalRecord} current
 * @param {IEvalRecord[]} historyRecords
 * @param {IEvalRecord | null} [referenceRecord]
 * @param {{
 *   windowSize?: number,
 *   minSamples?: number,
 *   rollingSeverity?: 'fail' | 'advisory',
 * }} [rules]
 */
export function compareEvalAgainstHistory(current, historyRecords = [], referenceRecord = null, rules = {}) {
    if (!current || current.schemaVersion !== EVAL_SCHEMA_VERSION || typeof current.suite !== 'string' || !current.metrics) {
        throw new Error('compareEvalAgainstHistory requires a schemaVersion 1 eval record');
    }

    const windowSize = rules.windowSize ?? DEFAULT_HISTORY_WINDOW;
    const minSamples = rules.minSamples ?? DEFAULT_MIN_SAMPLES;
    const rollingSeverity = rules.rollingSeverity ?? 'fail';

    const comparable = (historyRecords ?? [])
        .filter((record) => isComparableHistoryRecord(current, record))
        .sort((a, b) => {
            const timeDiff = recordSortTime(b) - recordSortTime(a);
            if (timeDiff !== 0) {
                return timeDiff;
            }
            return (Number(b.runId) || 0) - (Number(a.runId) || 0);
        })
        .slice(0, windowSize);

    /** @type {IEvalBreach[]} */
    const breaches = [];

    // 1. Deterministic hard assertions first.
    if (current.status !== 'pass') {
        breaches.push({
            metric: 'status',
            kind: 'hard',
            severity: 'fail',
            actual: current.status,
            expected: 'pass',
            threshold: 'pass',
            message: `Eval record status is ${current.status}`,
        });
    }

    if (referenceRecord) {
        if (referenceRecord.suite !== current.suite || !isDeepStrictEqual(referenceRecord.identity ?? {}, current.identity ?? {})) {
            breaches.push({
                metric: 'identity',
                kind: 'hard',
                severity: 'fail',
                actual: current.identity,
                expected: referenceRecord.identity,
                threshold: null,
                message: 'Eval identity does not match pinned reference record',
            });
        }
    }

    const metricKeys = new Set(Object.keys(current.metrics));
    if (referenceRecord?.metrics) {
        for (const key of Object.keys(referenceRecord.metrics)) {
            if (!metricKeys.has(key)) {
                breaches.push({
                    metric: key,
                    kind: 'hard',
                    severity: 'fail',
                    actual: undefined,
                    expected: referenceRecord.metrics[key],
                    threshold: null,
                    message: `Missing required reference metric ${key}`,
                });
            }
        }
    }

    /** @type {Record<string, {actual: number, sampleCount: number, median: number | null, mad: number | null, delta: number | null, rollingLimit: number | null, reference: number | null}>} */
    const metricSummaries = {};

    for (const key of [...metricKeys].sort()) {
        const actual = current.metrics[key];
        if (typeof actual !== 'number' || !Number.isFinite(actual)) {
            breaches.push({
                metric: key,
                kind: 'hard',
                severity: 'fail',
                actual,
                expected: 'finite number',
                threshold: null,
                message: `Metric ${key} is not a finite number`,
            });
            continue;
        }

        const rule = resolveStrokeWeightMetricRule(key);

        if (rule.hardMax !== undefined && actual > rule.hardMax) {
            breaches.push({
                metric: key,
                kind: 'hard',
                severity: 'fail',
                actual,
                expected: `<= ${rule.hardMax}`,
                threshold: rule.hardMax,
                message: `${key} exceeded hard ceiling: ${actual} > ${rule.hardMax}`,
            });
        }

        const samples = comparable
            .map((record) => record.metrics?.[key])
            .filter(/** @returns {value is number} */ (value) => typeof value === 'number' && Number.isFinite(value));

        let med = null;
        let mad = null;
        let delta = null;
        let rollingLimit = null;

        // 2a. Rolling 7-run median comparison when >= minSamples comparable samples exist.
        if (samples.length >= minSamples) {
            med = median(samples);
            mad = medianAbsoluteDeviation(samples, med);
            delta = Math.max(rule.absFloor, rule.relFloor * Math.abs(med), 3 * mad);
            rollingLimit = med + delta;
            if (actual > rollingLimit + 1e-12) {
                breaches.push({
                    metric: key,
                    kind: 'rolling',
                    severity: rollingSeverity,
                    actual,
                    expected: med,
                    threshold: rollingLimit,
                    message: `${key} regressed vs rolling ${samples.length}-run median: ${actual} > ${rollingLimit.toFixed(6)} (median=${med}, MAD=${mad})`,
                });
            }
        }

        // 2b. Pinned reference ceiling comparison so slow drift cannot creep past reference.
        const refVal = referenceRecord?.metrics && typeof referenceRecord.metrics[key] === 'number' ? referenceRecord.metrics[key] : null;
        if (refVal !== null) {
            const refLimit = refVal + rule.referenceTolerance;
            if (actual > refLimit) {
                breaches.push({
                    metric: key,
                    kind: 'reference',
                    severity: 'fail',
                    actual,
                    expected: refVal,
                    threshold: refLimit,
                    message: `${key} exceeded pinned reference ceiling: ${actual} > ${refLimit} (reference=${refVal})`,
                });
            }
        }

        metricSummaries[key] = {
            actual,
            sampleCount: samples.length,
            median: med,
            mad,
            delta,
            rollingLimit,
            reference: refVal,
        };
    }

    const hasFail = breaches.some((breach) => breach.severity === 'fail');
    const hasAdvisory = breaches.some((breach) => breach.severity === 'advisory');
    const verdict = hasFail ? 'fail' : hasAdvisory ? 'advisory' : 'pass';
    const historyStatus = comparable.length === 0 ? 'no-samples' : comparable.length < minSamples ? 'insufficient-samples' : 'ready';

    return {
        verdict,
        breaches,
        comparableSamples: comparable.length,
        baselineSummary: {
            windowSize,
            minSamples,
            comparableSamples: comparable.length,
            historyStatus,
            metrics: metricSummaries,
        },
    };
}

/** @param {string} filePath @returns {IEvalRecord} */
function loadRecordOrRawStrokeWeight(filePath) {
    const raw = JSON.parse(readFileSync(filePath, 'utf8'));
    if (raw?.schemaVersion === EVAL_SCHEMA_VERSION) {
        return raw;
    }
    if (raw?.schemaVersion === 3 && raw?.oracle) {
        return wrapStrokeWeightReport(raw, { recordedAt: '1970-01-01T00:00:00.000Z' });
    }
    throw new Error(`Unsupported eval record format in ${filePath}`);
}

/**
 * Formats a concise Markdown summary suitable for `$GITHUB_STEP_SUMMARY`.
 * @param {ReturnType<typeof compareEvalAgainstHistory> | null} comparison
 * @param {IEvalRecord | null} current
 * @param {{artifactName?: string, status?: string, inspectedArtifacts?: number}} [context]
 * @returns {string}
 */
export function formatComparisonMarkdown(comparison, current, context = {}) {
    const title = context.artifactName ? `Eval History (${context.artifactName})` : 'Eval History';
    if (!comparison || !current) {
        const status = context.status ?? 'no-samples';
        return [
            `### ${title}`,
            '',
            `- Status: \`${status}\` (${context.inspectedArtifacts ?? 0} matching trusted \`main\` artifacts found)`,
            '',
        ].join('\n');
    }

    const lines = [
        `### ${title}`,
        '',
        `- Verdict: \`${comparison.verdict}\``,
        `- Suite: \`${current.suite}\` (commit \`${current.commitSha ?? 'unknown'}\`, run \`${current.runId ?? 'local'}\`)`,
        `- Comparable accepted history samples: \`${comparison.comparableSamples}\` (${comparison.baselineSummary.historyStatus})`,
        `- Breaches: \`${comparison.breaches.length}\``,
    ];

    if (comparison.breaches.length > 0) {
        lines.push('', '#### Breaches', '');
        for (const breach of comparison.breaches) {
            lines.push(`- [${breach.severity}/${breach.kind}] ${breach.message}`);
        }
    }

    lines.push('', '| Metric | Actual | 7-run Median | Rolling Limit | Reference |', '| --- | ---: | ---: | ---: | ---: |');
    for (const [metric, summary] of Object.entries(comparison.baselineSummary.metrics)) {
        const fmt = (/** @type {number | null} */ value) => (value === null ? '-' : Number(value.toFixed(6)).toString());
        lines.push(
            `| \`${metric}\` | ${fmt(summary.actual)} | ${fmt(summary.median)} | ${fmt(summary.rollingLimit)} | ${fmt(summary.reference)} |`,
        );
    }
    lines.push('');
    return lines.join('\n');
}

/** @typedef {{id: number, expired?: boolean, created_at?: string, workflow_run?: {id?: number, head_branch?: string, head_sha?: string, repository_id?: number, head_repository_id?: number}}} IGithubArtifact */

/** @param {string} repo @param {string} artifactName @param {number} limit @param {(args: string[], opts?: {encoding?: BufferEncoding | null}) => string | Buffer} runGh @returns {IGithubArtifact[]} */
function listMainArtifacts(repo, artifactName, limit, runGh) {
    const raw = String(
        runGh([
            'api',
            `repos/${repo}/actions/artifacts?name=${encodeURIComponent(artifactName)}&per_page=${Math.min(Math.max(limit, 1), 100)}`,
        ]),
    );
    const payload = JSON.parse(raw);
    /** @type {IGithubArtifact[]} */
    const artifacts = Array.isArray(payload?.artifacts) ? payload.artifacts : [];
    return artifacts
        .filter(
            (artifact) =>
                !artifact.expired &&
                artifact.workflow_run?.head_branch === 'main' &&
                artifact.workflow_run?.repository_id != null &&
                artifact.workflow_run?.head_repository_id === artifact.workflow_run.repository_id,
        )
        .sort((a, b) => Date.parse(b.created_at ?? '') - Date.parse(a.created_at ?? ''))
        .slice(0, limit);
}

/** @param {string} repo @param {IGithubArtifact} artifact @param {(args: string[], opts?: {encoding?: BufferEncoding | null}) => string | Buffer} runGh @returns {IEvalRecord | null} */
function downloadEvalArtifactRecord(repo, artifact, runGh) {
    const scratch = mkdtempSync(path.join(tmpdir(), 'evb-eval-artifact-'));
    try {
        const zipPath = path.join(scratch, 'artifact.zip');
        const bytes = runGh(['api', `repos/${repo}/actions/artifacts/${artifact.id}/zip`], { encoding: null });
        writeFileSync(zipPath, bytes);
        const listing = execFileSync('unzip', ['-Z1', zipPath], { encoding: 'utf8' })
            .split(/\r?\n/u)
            .map((entry) => entry.trim())
            .filter((entry) => entry.endsWith('.json'));
        const target = listing.find((entry) => entry.endsWith('eval-record.json')) ?? listing[0];
        if (!target) {
            return null;
        }
        const rawJson = execFileSync('unzip', ['-p', zipPath, target], { encoding: 'utf8' });
        const parsed = JSON.parse(rawJson);
        if (parsed?.schemaVersion === EVAL_SCHEMA_VERSION) {
            if (!parsed.recordedAt && artifact.created_at) {
                return { ...parsed, recordedAt: artifact.created_at };
            }
            return parsed;
        }
        if (parsed?.schemaVersion === 3 && parsed?.oracle) {
            return wrapStrokeWeightReport(parsed, {
                recordedAt: artifact.created_at ?? '1970-01-01T00:00:00.000Z',
                commitSha: artifact.workflow_run?.head_sha ?? null,
                runId: artifact.workflow_run?.id ?? null,
            });
        }
        return null;
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}

/**
 * Fetches up to `limit` (default 30) trusted `main` GitHub Actions artifacts and compares
 * the latest record against prior accepted runs plus an optional pinned reference.
 * @param {{
 *   repo: string,
 *   artifactName?: string | undefined,
 *   limit?: number | undefined,
 *   currentPath?: string | undefined,
 *   referencePath?: string | undefined,
 *   rollingSeverity?: 'fail' | 'advisory' | undefined,
 *   runGh?: ((args: string[], opts?: {encoding?: BufferEncoding | null}) => string | Buffer) | undefined,
 *   readArtifactRecord?: ((artifact: IGithubArtifact) => IEvalRecord | null) | undefined,
 * }} options
 */
export function compareGithubArtifacts(options) {
    const artifactName = options.artifactName ?? DEFAULT_ARTIFACT_NAME;
    const limit = Math.min(options.limit ?? DEFAULT_ARTIFACT_LIMIT, DEFAULT_ARTIFACT_LIMIT);
    const runGh =
        options.runGh ??
        ((args, opts = {}) =>
            execFileSync('gh', args, {
                encoding: opts.encoding === undefined ? 'utf8' : opts.encoding,
                maxBuffer: 32 * 1024 * 1024,
            }));

    const referenceRecord = options.referencePath ? loadRecordOrRawStrokeWeight(options.referencePath) : null;
    const explicitCurrent = options.currentPath ? loadRecordOrRawStrokeWeight(options.currentPath) : null;
    const artifacts = listMainArtifacts(options.repo, artifactName, limit, runGh);

    if (!explicitCurrent && artifacts.length === 0) {
        return {
            status: 'no-samples',
            verdict: 'pass',
            current: null,
            comparison: null,
            inspectedArtifacts: 0,
            markdown: formatComparisonMarkdown(null, null, {
                artifactName,
                status: 'no-samples',
                inspectedArtifacts: 0,
            }),
        };
    }

    const readRecord = options.readArtifactRecord ?? ((artifact) => downloadEvalArtifactRecord(options.repo, artifact, runGh));

    let current = explicitCurrent;
    /** @type {IEvalRecord[]} */
    const history = [];
    let comparableCount = 0;
    // Stop once we have collected a full 7-run accepted comparable history window
    // or exhausted the bounded artifact list.
    for (const artifact of artifacts) {
        const record = readRecord(artifact);
        if (!record) {
            continue;
        }
        if (!current) {
            current = record;
            continue;
        }
        history.push(record);
        if (isComparableHistoryRecord(current, record)) {
            comparableCount += 1;
            if (comparableCount >= DEFAULT_HISTORY_WINDOW) {
                break;
            }
        }
    }

    if (!current) {
        return {
            status: 'no-samples',
            verdict: 'pass',
            current: null,
            comparison: null,
            inspectedArtifacts: artifacts.length,
            markdown: formatComparisonMarkdown(null, null, {
                artifactName,
                status: 'no-samples',
                inspectedArtifacts: artifacts.length,
            }),
        };
    }

    const comparison = compareEvalAgainstHistory(current, history, referenceRecord, {
        rollingSeverity: options.rollingSeverity ?? 'fail',
    });
    return {
        status: comparison.baselineSummary.historyStatus,
        verdict: comparison.verdict,
        current,
        comparison,
        inspectedArtifacts: artifacts.length,
        markdown: formatComparisonMarkdown(comparison, current, {
            artifactName,
            inspectedArtifacts: artifacts.length,
        }),
    };
}

/** @param {string[]} argv */
function runCli(argv) {
    const { values } = parseArgs({
        args: argv,
        options: {
            'wrap-stroke-weight': { type: 'boolean', default: false },
            compare: { type: 'boolean', default: false },
            'compare-github-artifacts': { type: 'boolean', default: false },
            report: { type: 'string' },
            current: { type: 'string' },
            history: { type: 'string', multiple: true },
            reference: { type: 'string' },
            out: { type: 'string' },
            'summary-file': { type: 'string' },
            repo: { type: 'string' },
            'artifact-name': { type: 'string', default: DEFAULT_ARTIFACT_NAME },
            limit: { type: 'string', default: String(DEFAULT_ARTIFACT_LIMIT) },
            commit: { type: 'string' },
            tree: { type: 'string' },
            'run-id': { type: 'string' },
            'run-attempt': { type: 'string' },
            'runner-os': { type: 'string' },
            'runner-image': { type: 'string' },
            'runner-arch': { type: 'string' },
            'rolling-severity': { type: 'string', default: 'fail' },
            json: { type: 'boolean', default: false },
        },
    });

    if (values['wrap-stroke-weight']) {
        if (!values.report) {
            throw new Error('--wrap-stroke-weight requires --report <path>');
        }
        const rawReport = JSON.parse(readFileSync(values.report, 'utf8'));
        const record = wrapStrokeWeightReport(rawReport, {
            commitSha: values.commit ?? process.env.GITHUB_SHA ?? null,
            treeHash: values.tree ?? null,
            runId: values['run-id'] ?? process.env.GITHUB_RUN_ID ?? null,
            runAttempt: values['run-attempt'] ?? process.env.GITHUB_RUN_ATTEMPT ?? null,
            runnerClass: {
                os: values['runner-os'] ?? process.env.RUNNER_OS ?? process.platform,
                image: values['runner-image'] ?? process.env.ImageVersion ?? 'unknown',
                arch: values['runner-arch'] ?? process.env.RUNNER_ARCH ?? process.arch,
            },
        });
        const output = `${JSON.stringify(record, null, 2)}\n`;
        if (values.out) {
            writeFileSync(values.out, output);
        } else {
            process.stdout.write(output);
        }
        return;
    }

    const rollingSeverity = values['rolling-severity'] === 'advisory' ? 'advisory' : 'fail';

    if (values.compare) {
        if (!values.current) {
            throw new Error('--compare requires --current <path>');
        }
        const current = loadRecordOrRawStrokeWeight(values.current);
        const history = (values.history ?? []).map((entry) => loadRecordOrRawStrokeWeight(entry));
        const reference = values.reference ? loadRecordOrRawStrokeWeight(values.reference) : null;
        const result = compareEvalAgainstHistory(current, history, reference, { rollingSeverity });
        const markdown = formatComparisonMarkdown(result, current);
        if (values['summary-file']) {
            writeFileSync(values['summary-file'], markdown, { flag: 'a' });
        }
        process.stdout.write(values.json ? `${JSON.stringify(result, null, 2)}\n` : markdown);
        if (result.verdict === 'fail') {
            process.exitCode = 1;
        }
        return;
    }

    if (values['compare-github-artifacts']) {
        const repo = values.repo ?? process.env.GH_REPO ?? process.env.GITHUB_REPOSITORY ?? '';
        if (!repo) {
            throw new Error('--compare-github-artifacts requires --repo or GH_REPO/GITHUB_REPOSITORY');
        }
        const result = compareGithubArtifacts({
            repo,
            artifactName: values['artifact-name'],
            limit: Number(values.limit) || DEFAULT_ARTIFACT_LIMIT,
            currentPath: values.current,
            referencePath: values.reference,
            rollingSeverity,
        });
        if (values['summary-file']) {
            writeFileSync(values['summary-file'], result.markdown, { flag: 'a' });
        }
        process.stdout.write(
            values.json
                ? `${JSON.stringify({ status: result.status, verdict: result.verdict, comparison: result.comparison }, null, 2)}\n`
                : result.markdown,
        );
        if (result.verdict === 'fail') {
            process.exitCode = 1;
        }
        return;
    }

    throw new Error('Specify one of --wrap-stroke-weight, --compare, or --compare-github-artifacts');
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
    runCli(process.argv.slice(2));
}
