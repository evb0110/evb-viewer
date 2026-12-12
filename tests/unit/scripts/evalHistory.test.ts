import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { describe, expect, it } from 'vitest';
import {
    compareEvalAgainstHistory,
    compareGithubArtifacts,
    EVAL_SCHEMA_VERSION,
    median,
    medianAbsoluteDeviation,
    wrapStrokeWeightReport,
    type IEvalRecord,
} from '../../../scripts/ci/eval-history.mjs';

const repoRoot = process.cwd();
const evalHistoryCliPath = resolve(repoRoot, 'scripts/ci/eval-history.mjs');
const referenceReportPath = resolve(repoRoot, 'scripts/diagnostics/stroke-weight-oracle/calibration/s5-line-stroke-budget-green.json');

function loadReferenceRawReport() {
    return JSON.parse(readFileSync(referenceReportPath, 'utf8'));
}

function makeRecord(overrides: Partial<IEvalRecord> = {}): IEvalRecord {
    const base = wrapStrokeWeightReport(loadReferenceRawReport(), {
        recordedAt: '2026-12-08T02:30:00.000Z',
        commitSha: '1111111111111111111111111111111111111111',
        treeHash: '2222222222222222222222222222222222222222',
        runId: '100',
        runAttempt: '1',
        runnerClass: { os: 'Linux', image: 'ubuntu-26.04', arch: 'X64' },
        provenance: { wasmBuildIds: { scan: 'abc' }, workerSha256: 'def' },
    });
    return {
        ...base,
        ...overrides,
        runnerClass: { ...base.runnerClass, ...(overrides.runnerClass ?? {}) },
        identity: { ...base.identity, ...(overrides.identity ?? {}) },
        provenance: { ...base.provenance, ...(overrides.provenance ?? {}) },
        metrics: { ...base.metrics, ...(overrides.metrics ?? {}) },
    };
}

describe('eval-history library and CLI', () => {
    it('wraps stroke-weight v3 reports into canonical v1 eval records', () => {
        const raw = loadReferenceRawReport();
        const record = wrapStrokeWeightReport(raw, {
            recordedAt: '2026-12-08T03:00:00.000Z',
            commitSha: 'aaaa',
            treeHash: 'bbbb',
            runId: 42,
            runAttempt: 1,
            runnerClass: { os: 'Linux', image: 'ubuntu-26.04', arch: 'X64' },
            provenance: { wasmBuildIds: { foo: 'bar' }, workerSha256: 'deadbeef' },
        });

        expect(record.schemaVersion).toBe(EVAL_SCHEMA_VERSION);
        expect(record.suite).toBe('stroke-weight');
        expect(record.status).toBe('pass');
        expect(record.runId).toBe('42');
        expect(record.identity.oracle).toBe('component-ridge-width-local-line-median');
        expect(record.identity.dpi).toBe(600);
        expect(typeof record.identity.calibrationHash).toBe('string');
        expect(typeof record.identity.pagesHash).toBe('string');
        expect(record.provenance.workerSha256).toBe('deadbeef');
        expect(record.metrics['summary.offenderCount']).toBe(0);
        expect(record.metrics['summary.subFloorComponentCount']).toBe(0);
        expect(record.metrics['summary.corpusMaxP95P50Ratio']).toBe(1.4);
        expect(record.metrics['page.diyarbakir-clean.png.maxLineP95P50Ratio']).toBe(1.4);
        expect(record.metrics['page.handschrift-clean.png.maxLineP95P50Ratio']).toBe(1.25);

        const failedRaw = structuredClone(raw);
        failedRaw.summary.offenderCount = 2;
        failedRaw.summary.gatePass = false;
        expect(wrapStrokeWeightReport(failedRaw).status).toBe('fail');
    });

    it('computes median and MAD accurately', () => {
        expect(median([10, 2, 6])).toBe(6);
        expect(median([1, 2, 3, 4])).toBe(2.5);
        expect(medianAbsoluteDeviation([1, 1, 2, 2, 4, 6, 9])).toBe(1);
    });

    it('filters history to newest 7 accepted comparable records and enforces rolling median + reference ceiling', () => {
        const reference = makeRecord({ runId: null, runAttempt: null });
        const history: IEvalRecord[] = [];
        // 9 accepted comparable records: oldest 2 have inflated values that must be dropped by the 7-run window.
        for (let i = 1; i <= 9; i += 1) {
            history.push(
                makeRecord({
                    runId: String(i),
                    recordedAt: `2026-12-0${i}T02:30:00.000Z`,
                    metrics: {
                        'page.handschrift-clean.png.maxLineP95P50Ratio': i <= 2 ? 1.9 : 1.15,
                    },
                }),
            );
        }
        // Add non-comparable and failed records that must be ignored.
        history.push(
            makeRecord({
                runId: '50',
                recordedAt: '2026-12-10T02:30:00.000Z',
                status: 'fail',
                metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 2.5 },
            }),
            makeRecord({
                runId: '51',
                recordedAt: '2026-12-10T02:30:00.000Z',
                runnerClass: { os: 'macOS', image: 'macos-15', arch: 'ARM64' },
                metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 2.5 },
            }),
            makeRecord({
                runId: '52',
                recordedAt: '2026-12-10T02:30:00.000Z',
                identity: { dpi: 300 },
                metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 2.5 },
            }),
        );

        // Current matches median (1.15) and is under reference (1.25) -> pass.
        const greenCurrent = makeRecord({
            runId: '100',
            metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.16 },
        });
        const passResult = compareEvalAgainstHistory(greenCurrent, history, reference);
        expect(passResult.verdict).toBe('pass');
        expect(passResult.comparableSamples).toBe(7);
        expect(passResult.breaches).toEqual([]);
        expect(passResult.baselineSummary.metrics['page.handschrift-clean.png.maxLineP95P50Ratio']?.median).toBe(1.15);

        // Current jumps from rolling median 1.15 to 1.24 (still below reference 1.25,
        // but above 1.15 + max(0.05, 0.03*1.15, 0) = 1.20) -> rolling breach!
        const rollingRegression = makeRecord({
            runId: '101',
            metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.24 },
        });
        const rollingFail = compareEvalAgainstHistory(rollingRegression, history, reference);
        expect(rollingFail.verdict).toBe('fail');
        expect(rollingFail.breaches.some((b) => b.kind === 'rolling')).toBe(true);

        // Same rolling regression in advisory mode -> advisory verdict.
        const rollingAdvisory = compareEvalAgainstHistory(rollingRegression, history, reference, {
            rollingSeverity: 'advisory',
        });
        expect(rollingAdvisory.verdict).toBe('advisory');
        expect(rollingAdvisory.breaches[0]?.severity).toBe('advisory');
    });

    it('catches slow drift past the pinned reference ceiling even when rolling median drifted upward', () => {
        const reference = makeRecord({
            runId: null,
            metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.25 },
        });
        const driftedHistory = [1, 2, 3, 4].map((i) =>
            makeRecord({
                runId: String(i),
                recordedAt: `2026-12-0${i}T02:30:00.000Z`,
                metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.26 },
            }),
        );
        const current = makeRecord({
            runId: '10',
            metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.265 },
        });

        const result = compareEvalAgainstHistory(current, driftedHistory, reference);
        expect(result.verdict).toBe('fail');
        expect(result.breaches.some((b) => b.kind === 'reference')).toBe(true);
        expect(result.breaches.some((b) => b.kind === 'rolling')).toBe(false);
    });

    it('fails on deterministic hard assertions (offenders or identity mismatch) regardless of history', () => {
        const reference = makeRecord({ runId: null });
        const badOffender = makeRecord({
            runId: '200',
            metrics: { 'summary.offenderCount': 1 },
        });
        const offenderResult = compareEvalAgainstHistory(badOffender, [], reference);
        expect(offenderResult.verdict).toBe('fail');
        expect(offenderResult.breaches.some((b) => b.kind === 'hard' && b.metric === 'summary.offenderCount')).toBe(true);

        const wrongIdentity = makeRecord({
            runId: '201',
            identity: { dpi: 300 },
        });
        const identityResult = compareEvalAgainstHistory(wrongIdentity, [], reference);
        expect(identityResult.verdict).toBe('fail');
        expect(identityResult.breaches.some((b) => b.kind === 'hard' && b.metric === 'identity')).toBe(true);
    });

    it('gracefully reports no-samples when --compare-github-artifacts finds no prior main artifacts', () => {
        const result = compareGithubArtifacts({
            repo: 'evb0110/evb-viewer',
            artifactName: 'stroke-weight-eval',
            referencePath: referenceReportPath,
            runGh: () => JSON.stringify({ artifacts: [] }),
        });
        expect(result.status).toBe('no-samples');
        expect(result.verdict).toBe('pass');
        expect(result.markdown).toContain('no-samples');
    });

    it('filters GitHub artifacts to unexpired trusted main runs and compares latest against prior runs', () => {
        const recordsById = new Map<number, IEvalRecord>([
            [
                97,
                makeRecord({
                    runId: '97',
                    recordedAt: '2026-12-08T03:00:00.000Z',
                    metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 2.9 },
                }),
            ],
            [10, makeRecord({ runId: '10', recordedAt: '2026-12-08T02:30:00.000Z' })],
            [9, makeRecord({ runId: '9', recordedAt: '2026-12-07T02:30:00.000Z' })],
            [8, makeRecord({ runId: '8', recordedAt: '2026-12-06T02:30:00.000Z' })],
            [7, makeRecord({ runId: '7', recordedAt: '2026-12-05T02:30:00.000Z' })],
        ]);
        const result = compareGithubArtifacts({
            repo: 'evb0110/evb-viewer',
            artifactName: 'stroke-weight-eval',
            referencePath: referenceReportPath,
            runGh: () =>
                JSON.stringify({
                    artifacts: [
                        {
                            id: 99,
                            expired: false,
                            created_at: '2026-12-08T03:00:00Z',
                            workflow_run: { head_branch: 'feature-branch', repository_id: 1, head_repository_id: 1 },
                        },
                        {
                            id: 98,
                            expired: true,
                            created_at: '2026-12-08T03:00:00Z',
                            workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
                        },
                        {
                            id: 97,
                            expired: false,
                            created_at: '2026-12-08T03:00:00Z',
                            workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 999 },
                        },
                        {
                            id: 10,
                            expired: false,
                            created_at: '2026-12-08T02:30:00Z',
                            workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
                        },
                        {
                            id: 9,
                            expired: false,
                            created_at: '2026-12-07T02:30:00Z',
                            workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
                        },
                        {
                            id: 8,
                            expired: false,
                            created_at: '2026-12-06T02:30:00Z',
                            workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
                        },
                        {
                            id: 7,
                            expired: false,
                            created_at: '2026-12-05T02:30:00Z',
                            workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
                        },
                    ],
                }),
            readArtifactRecord: (artifact) => recordsById.get(Number(artifact.id)) ?? null,
        });
        expect(result.verdict).toBe('pass');
        expect(result.comparison?.comparableSamples).toBe(3);
        expect(result.markdown).toContain('Verdict: `pass`');
    });

    it('keeps scanning past rejected records until 7 comparable history runs are collected', () => {
        const artifacts = [
            {
                id: 200,
                expired: false,
                created_at: '2026-12-20T02:30:00Z',
                workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
            },
            ...Array.from({ length: 10 }, (_, index) => ({
                id: 150 - index,
                expired: false,
                created_at: `2026-12-${String(19 - index).padStart(2, '0')}T02:30:00Z`,
                workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
            })),
            ...Array.from({ length: 7 }, (_, index) => ({
                id: 100 - index,
                expired: false,
                created_at: `2026-12-${String(9 - index).padStart(2, '0')}T02:30:00Z`,
                workflow_run: { head_branch: 'main', repository_id: 1, head_repository_id: 1 },
            })),
        ];
        const recordsById = new Map<number, IEvalRecord>([
            [
                200,
                makeRecord({
                    runId: '200',
                    recordedAt: '2026-12-20T02:30:00.000Z',
                    metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.24 },
                }),
            ],
        ]);
        for (let index = 0; index < 10; index += 1) {
            recordsById.set(
                150 - index,
                makeRecord({
                    runId: String(150 - index),
                    recordedAt: `2026-12-${String(19 - index).padStart(2, '0')}T02:30:00.000Z`,
                    status: 'fail',
                }),
            );
        }
        for (let index = 0; index < 7; index += 1) {
            recordsById.set(
                100 - index,
                makeRecord({
                    runId: String(100 - index),
                    recordedAt: `2026-12-${String(9 - index).padStart(2, '0')}T02:30:00.000Z`,
                    metrics: { 'page.handschrift-clean.png.maxLineP95P50Ratio': 1.15 },
                }),
            );
        }

        const result = compareGithubArtifacts({
            repo: 'evb0110/evb-viewer',
            artifactName: 'stroke-weight-eval',
            referencePath: referenceReportPath,
            runGh: () => JSON.stringify({ artifacts }),
            readArtifactRecord: (artifact) => recordsById.get(Number(artifact.id)) ?? null,
        });
        expect(result.status).toBe('ready');
        expect(result.comparison?.comparableSamples).toBe(7);
        expect(result.verdict).toBe('fail');
        expect(result.comparison?.breaches.some((b) => b.kind === 'rolling')).toBe(true);
    });

    it('supports CLI --wrap-stroke-weight and --compare end to end', () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-eval-history-cli-'));
        try {
            const wrappedPath = join(root, 'eval-record.json');
            const summaryPath = join(root, 'summary.md');

            const wrapRun = spawnSync(
                process.execPath,
                [
                    evalHistoryCliPath,
                    '--wrap-stroke-weight',
                    '--report',
                    referenceReportPath,
                    '--out',
                    wrappedPath,
                    '--commit',
                    'deadbeef',
                    '--run-id',
                    '123',
                    '--runner-os',
                    'Linux',
                    '--runner-image',
                    'ubuntu-26.04',
                    '--runner-arch',
                    'X64',
                ],
                { cwd: repoRoot, encoding: 'utf8' },
            );
            expect(wrapRun.status, wrapRun.stderr).toBe(0);

            const compareRun = spawnSync(
                process.execPath,
                [
                    evalHistoryCliPath,
                    '--compare',
                    '--current',
                    wrappedPath,
                    '--reference',
                    referenceReportPath,
                    '--summary-file',
                    summaryPath,
                ],
                { cwd: repoRoot, encoding: 'utf8' },
            );
            expect(compareRun.status, compareRun.stderr).toBe(0);
            expect(readFileSync(summaryPath, 'utf8')).toContain('Verdict: `pass`');

            // Tamper with a metric above reference -> CLI exits 1.
            const regressed = JSON.parse(readFileSync(wrappedPath, 'utf8')) as IEvalRecord;
            regressed.metrics['page.diyarbakir-clean.png.maxLineP95P50Ratio'] = 1.9;
            writeFileSync(wrappedPath, JSON.stringify(regressed, null, 2));

            const failRun = spawnSync(
                process.execPath,
                [evalHistoryCliPath, '--compare', '--current', wrappedPath, '--reference', referenceReportPath],
                { cwd: repoRoot, encoding: 'utf8' },
            );
            expect(failRun.status).toBe(1);
            expect(failRun.stdout).toContain('Verdict: `fail`');
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });
});
