import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { afterAll, describe, expect, it } from 'vitest';

const receiptModule = (await import(pathToFileURL(path.resolve('scripts/ci/exact-head-receipt.mjs')).href)) as {
    BROWSER_WASM_ARTIFACT_NAME: string;
    EXACT_HEAD_RECEIPT_SCHEMA_VERSION: number;
    RECEIPT_ARTIFACT_NAME: string;
    RECEIPT_FILE_NAME: string;
    REQUIRED_BASELINE_JOB_NAMES: readonly string[];
    createExactHeadReceipt: (params: Record<string, unknown>) => Record<string, unknown>;
    extractSingleFileFromZip: (zipBuffer: Buffer, expectedFileName?: string) => Buffer;
    findReusableBaseline: (options: Record<string, unknown>, deps?: Record<string, unknown>) => Record<string, unknown>;
    getReceiptArtifactName: (attempt: string | number) => string;
    isValidExactHeadReceipt: (value: unknown) => boolean;
    readRustProof: (
        options: Record<string, unknown>,
        deps?: Record<string, unknown>,
    ) => {
        rustShards: Record<string, unknown>[];
        catastrophe: boolean;
    };
    runExactHeadReceiptCli: (argv: string[], deps?: Record<string, unknown>) => number;
    verifyMainMerge: (options: Record<string, unknown>, deps?: Record<string, unknown>) => Record<string, unknown>;
    verifyReusedBaseline: (options: Record<string, unknown>, deps?: Record<string, unknown>) => Record<string, unknown>;
};

const {
    BROWSER_WASM_ARTIFACT_NAME,
    EXACT_HEAD_RECEIPT_SCHEMA_VERSION,
    RECEIPT_FILE_NAME,
    REQUIRED_BASELINE_JOB_NAMES,
    createExactHeadReceipt,
    extractSingleFileFromZip,
    findReusableBaseline,
    getReceiptArtifactName,
    isValidExactHeadReceipt,
    readRustProof,
    runExactHeadReceiptCli,
    verifyMainMerge,
    verifyReusedBaseline,
} = receiptModule;

const REPO = 'evb0110/evb-viewer';
const WORKFLOW = 'ci.yml';
const BASE_SHA = '1'.repeat(40);
const PR_HEAD_SHA = '2'.repeat(40);
const TESTED_COMMIT_SHA = '3'.repeat(40);
const TESTED_TREE_SHA = '4'.repeat(40);
const MERGE_HEAD_SHA = '5'.repeat(40);
const NODE_VERSION = '26.13.0';
const REPO_ID = '987654';
const SAMPLE_RUST_SHARDS = [
    {
        shard: 'scan-cleanup-lib',
        cache_key: 'scan-cleanup',
        save_cache: true,
        crates: ['evb-scan-cleanup'],
        exclude: [],
        targets: 'lib-bins',
        clippy: true,
        workspace_checks: true,
        needs_pdf_tools: false,
    },
    {
        shard: 'scan-cleanup-suite',
        cache_key: 'scan-cleanup',
        save_cache: false,
        crates: ['evb-scan-cleanup'],
        exclude: [],
        targets: 'suite',
        clippy: false,
        workspace_checks: false,
        needs_pdf_tools: false,
    },
];
const scratch = mkdtempSync(path.join(tmpdir(), 'evb-exact-head-receipt-test-'));

afterAll(() => rmSync(scratch, { recursive: true, force: true }));

function makeZip(entries: Record<string, string>, stored = false): Buffer {
    const dir = mkdtempSync(path.join(scratch, 'zip-'));
    try {
        const entryPaths: string[] = [];
        for (const [name, content] of Object.entries(entries)) {
            const entryPath = path.join(dir, name);
            writeFileSync(entryPath, content, 'utf8');
            entryPaths.push(entryPath);
        }
        const zipPath = path.join(dir, 'artifact.zip');
        execFileSync('zip', stored ? ['-0', '-q', '-j', zipPath, ...entryPaths] : ['-q', '-j', zipPath, ...entryPaths]);
        return readFileSync(zipPath);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

function makeReceipt(overrides: Record<string, unknown> = {}) {
    return createExactHeadReceipt({
        repository: REPO,
        workflow: WORKFLOW,
        event: 'pull_request',
        baseRef: 'main',
        baseSha: BASE_SHA,
        prHeadSha: PR_HEAD_SHA,
        testedCommitSha: TESTED_COMMIT_SHA,
        testedTreeSha: TESTED_TREE_SHA,
        runId: '42001',
        runAttempt: '1',
        gateMode: 'gates_ok',
        nodeVersion: NODE_VERSION,
        selectedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm'],
        passedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm'],
        lanes: [],
        browserSpecs: [],
        rustShards: [],
        wasmProducerRunId: '42001',
        wasmProducerAttempt: '1',
        createdAt: '2026-12-08T12:00:00.000Z',
        ...overrides,
    });
}

function makeV1Receipt(overrides: Record<string, unknown> = {}) {
    const v2 = makeReceipt(overrides);
    const { rustShards: _omitted, ...rest } = v2;
    return { ...rest, schemaVersion: 1 };
}

function makeBaselineDeps({
    runOverrides = {},
    receiptOverrides = {},
    rawReceipt,
    artifacts,
    jobs,
    jobsByAttempt,
    classifyMainMerge,
}: {
    runOverrides?: Record<string, unknown>;
    receiptOverrides?: Record<string, unknown>;
    rawReceipt?: Record<string, unknown>;
    artifacts?: Record<string, unknown>[];
    jobs?: Record<string, unknown>[];
    jobsByAttempt?: Record<string, Record<string, unknown>[]>;
    classifyMainMerge?: (headSha: string) => { selected: string[]; lanes: string[]; browser_specs: string[] };
} = {}) {
    const receipt = rawReceipt ?? makeReceipt(receiptOverrides);
    const runId = Number(receipt.runId);
    const runAttempt = Number(receipt.runAttempt);
    const run = {
        id: runId,
        run_attempt: runAttempt,
        status: 'completed',
        conclusion: 'success',
        event: 'pull_request',
        head_sha: PR_HEAD_SHA,
        repository: { id: Number(REPO_ID) },
        head_repository: { id: Number(REPO_ID) },
        ...runOverrides,
    };
    const hasWasmProducer = receipt.wasmProducerRunId !== '';
    const defaultArtifacts = [
        { id: 1001, name: getReceiptArtifactName(runAttempt), expired: false, workflow_run: { id: runId } },
        ...(hasWasmProducer ? [{ id: 1002, name: BROWSER_WASM_ARTIFACT_NAME, expired: false, workflow_run: { id: runId } }] : []),
    ];
    const defaultJobs = [
        'Changed Area Detection (base:main)',
        ...REQUIRED_BASELINE_JOB_NAMES,
        ...(hasWasmProducer && receipt.wasmProducerAttempt === String(runAttempt) ? ['Build Browser WASM'] : []),
        String(receipt.gateMode),
    ].map((name) => ({
        name,
        conclusion: 'success',
    }));

    return {
        ghJson: (endpoint: string) => {
            if (endpoint.includes('/actions/workflows/')) {
                return { workflow_runs: [run] };
            }
            if (endpoint === `repos/${REPO}/actions/runs/${runId}`) {
                return run;
            }
            if (endpoint === `repos/${REPO}/actions/runs/${runId}/artifacts?per_page=100`) {
                return { artifacts: artifacts ?? defaultArtifacts };
            }
            const attemptJobsMatch = endpoint.match(
                new RegExp(`^repos/${REPO}/actions/runs/${runId}/attempts/([0-9]+)/jobs\\?per_page=100$`),
            );
            if (attemptJobsMatch) {
                const attempt = attemptJobsMatch[1]!;
                if (jobsByAttempt?.[attempt]) {
                    return { jobs: jobsByAttempt[attempt] };
                }
                if (attempt === String(runAttempt)) {
                    return { jobs: jobs ?? defaultJobs };
                }
                return { jobs: [] };
            }
            throw new Error(`Unexpected ghJson endpoint: ${endpoint}`);
        },
        ghBuffer: (endpoint: string) => {
            if (endpoint === `repos/${REPO}/actions/artifacts/1001/zip`) {
                return makeZip({ [RECEIPT_FILE_NAME]: JSON.stringify(receipt) });
            }
            throw new Error(`Unexpected ghBuffer endpoint: ${endpoint}`);
        },
        classifyMainMerge:
            classifyMainMerge ??
            (() => ({
                selected: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm'],
                lanes: [],
                browser_specs: [],
            })),
    };
}

describe('exact-head CI receipt module', () => {
    it('creates and validates schema v2 receipts and accepts schema v1 receipts', () => {
        const receipt = makeReceipt({ rustShards: SAMPLE_RUST_SHARDS });
        expect(EXACT_HEAD_RECEIPT_SCHEMA_VERSION).toBe(2);
        expect(receipt.schemaVersion).toBe(2);
        expect(isValidExactHeadReceipt(receipt)).toBe(true);
        expect(isValidExactHeadReceipt(makeV1Receipt())).toBe(true);
        expect(isValidExactHeadReceipt({ ...receipt, schemaVersion: 3 })).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, schemaVersion: 0 })).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, rustShards: undefined })).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, rustShards: 'scan-cleanup-lib' })).toBe(false);
        expect(
            isValidExactHeadReceipt({
                ...receipt,
                rustShards: [{ ...SAMPLE_RUST_SHARDS[0], targets: 'invalid' }],
            }),
        ).toBe(false);
        expect(
            isValidExactHeadReceipt({
                ...receipt,
                rustShards: [SAMPLE_RUST_SHARDS[0], SAMPLE_RUST_SHARDS[0]],
            }),
        ).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, gateMode: 'other' })).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, lanes: 'e2e-save' })).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, browserSpecs: null })).toBe(false);
        expect(isValidExactHeadReceipt({ ...receipt, wasmProducerRunId: '', wasmProducerAttempt: '' })).toBe(true);
        expect(isValidExactHeadReceipt({ ...receipt, wasmProducerRunId: '42001', wasmProducerAttempt: '' })).toBe(false);
    });

    it('extracts stored and deflated single-file zip payloads and rejects corrupt or unexpected archives', () => {
        const payload = JSON.stringify(makeReceipt());
        expect(extractSingleFileFromZip(makeZip({ [RECEIPT_FILE_NAME]: payload }, true)).toString('utf8')).toBe(payload);
        expect(extractSingleFileFromZip(makeZip({ [RECEIPT_FILE_NAME]: payload }, false)).toString('utf8')).toBe(payload);
        expect(() => extractSingleFileFromZip(makeZip({ 'other.json': payload }))).toThrow(/Expected single receipt file/u);
        expect(() => extractSingleFileFromZip(makeZip({ [RECEIPT_FILE_NAME]: payload, 'extra.txt': 'x' }))).toThrow(
            /Expected single receipt file/u,
        );
        expect(() => extractSingleFileFromZip(makeZip({ [RECEIPT_FILE_NAME]: payload, ' ': 'whitespace-entry' }))).toThrow(
            /Expected single receipt file/u,
        );
        expect(() => extractSingleFileFromZip(Buffer.from('not-a-zip'))).toThrow();
    });

    it('writes a compact receipt including lanes and browserSpecs in --write CLI mode', () => {
        const outputPath = path.join(scratch, 'nested', 'receipt.json');
        const code = runExactHeadReceiptCli(
            [
                '--write',
                outputPath,
                '--repo',
                REPO,
                '--workflow',
                WORKFLOW,
                '--event',
                'pull_request',
                '--base-ref',
                'main',
                '--base-sha',
                BASE_SHA,
                '--pr-head-sha',
                PR_HEAD_SHA,
                '--gate-mode',
                'gates_ok',
                '--run-id',
                '42001',
                '--run-attempt',
                '2',
                '--node-version',
                NODE_VERSION,
                '--selected-json',
                '["strict_build","browser_integration","electron_e2e"]',
                '--passed-json',
                '["lint","typecheck","unit_app","unit","build_wasm","strict_build","browser_integration","electron_e2e"]',
                '--lanes-json',
                '["e2e-save"]',
                '--browser-specs-json',
                '["tests/integration/browser/documentOptimizeSaveUi.test.ts"]',
                '--rust-shards-json',
                JSON.stringify(SAMPLE_RUST_SHARDS),
                '--wasm-run-id',
                '42001',
                '--wasm-attempt',
                '1',
            ],
            {
                gitRevParse: (rev: string) => (rev === 'HEAD^{commit}' ? TESTED_COMMIT_SHA : TESTED_TREE_SHA),
            },
        );
        expect(code).toBe(0);
        const written = JSON.parse(readFileSync(outputPath, 'utf8')) as Record<string, unknown>;
        expect(isValidExactHeadReceipt(written)).toBe(true);
        expect(written.schemaVersion).toBe(2);
        expect(written.testedCommitSha).toBe(TESTED_COMMIT_SHA);
        expect(written.testedTreeSha).toBe(TESTED_TREE_SHA);
        expect(written.lanes).toEqual(['e2e-save']);
        expect(written.browserSpecs).toEqual(['tests/integration/browser/documentOptimizeSaveUi.test.ts']);
        expect(written.rustShards).toEqual(SAMPLE_RUST_SHARDS);
        expect(written.wasmProducerAttempt).toBe('1');
    });

    it('reuses a verified same-repo gates_ok baseline including partial-rerun WASM attempts', () => {
        const baseOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            treeSha: TESTED_TREE_SHA,
            nodeVersion: NODE_VERSION,
            headRepoId: REPO_ID,
            repoId: REPO_ID,
        };
        expect(findReusableBaseline(baseOptions, makeBaselineDeps())).toEqual({
            reusable: true,
            runId: '42001',
            attempt: '1',
            testedCommitSha: TESTED_COMMIT_SHA,
            testedTreeSha: TESTED_TREE_SHA,
            wasmProducerRunId: '42001',
            wasmProducerAttempt: '1',
        });

        // Partial rerun: attempt 2 succeeded while Build Browser WASM ran on attempt 1.
        const partialRerunDeps = makeBaselineDeps({
            receiptOverrides: { runAttempt: '2', wasmProducerAttempt: '1' },
            jobsByAttempt: {
                '1': [{ name: 'Build Browser WASM', conclusion: 'success' }],
                '2': [...REQUIRED_BASELINE_JOB_NAMES, 'gates_ok'].map((name) => ({ name, conclusion: 'success' })),
            },
        });
        expect(findReusableBaseline(baseOptions, partialRerunDeps)).toEqual({
            reusable: true,
            runId: '42001',
            attempt: '2',
            testedCommitSha: TESTED_COMMIT_SHA,
            testedTreeSha: TESTED_TREE_SHA,
            wasmProducerRunId: '42001',
            wasmProducerAttempt: '1',
        });

        // Reject if Build Browser WASM did not succeed on the claimed producer attempt.
        expect(
            findReusableBaseline(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: { runAttempt: '2', wasmProducerAttempt: '1' },
                    jobsByAttempt: {
                        '1': [{ name: 'Build Browser WASM', conclusion: 'failure' }],
                        '2': [...REQUIRED_BASELINE_JOB_NAMES, 'gates_ok'].map((name) => ({ name, conclusion: 'success' })),
                    },
                }),
            ),
        ).toEqual({
            reusable: false,
            reason: 'missing_wasm_producer_job',
        });

        // Reject stale attempt-1 receipt artifact when run is at attempt 2.
        expect(
            findReusableBaseline(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: { runAttempt: '2', wasmProducerAttempt: '1' },
                    artifacts: [
                        { id: 1001, name: getReceiptArtifactName(1), expired: false, workflow_run: { id: 42001 } },
                        { id: 1002, name: BROWSER_WASM_ARTIFACT_NAME, expired: false, workflow_run: { id: 42001 } },
                    ],
                }),
            ),
        ).toEqual({
            reusable: false,
            reason: 'missing_receipt_artifact',
        });

        // Cache-backed gates_ok baseline (build_wasm skipped on wasm-v6 cache hit).
        const cacheBackedDeps = makeBaselineDeps({
            receiptOverrides: {
                selectedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit'],
                passedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit'],
                wasmProducerRunId: '',
                wasmProducerAttempt: '',
            },
        });
        expect(findReusableBaseline(baseOptions, cacheBackedDeps)).toEqual({
            reusable: true,
            runId: '42001',
            attempt: '1',
            testedCommitSha: TESTED_COMMIT_SHA,
            testedTreeSha: TESTED_TREE_SHA,
            wasmProducerRunId: '',
            wasmProducerAttempt: '',
        });
        expect(
            verifyReusedBaseline(
                {
                    ...baseOptions,
                    runId: '42001',
                    runAttempt: '1',
                    testedCommitSha: TESTED_COMMIT_SHA,
                    wasmProducerAttempt: '',
                },
                cacheBackedDeps,
            ).valid,
        ).toBe(true);
        expect(
            verifyReusedBaseline(
                {
                    ...baseOptions,
                    runId: '42001',
                    runAttempt: '1',
                    testedCommitSha: TESTED_COMMIT_SHA,
                    wasmProducerAttempt: '1',
                },
                cacheBackedDeps,
            ),
        ).toEqual({
            valid: false,
            reason: 'receipt_wasm_attempt_mismatch',
        });
    });

    it('fails closed on fork PRs, tree mismatch, node version drift, missing baseline jobs, expired artifacts, or API errors', () => {
        const baseOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            treeSha: TESTED_TREE_SHA,
            nodeVersion: NODE_VERSION,
            headRepoId: REPO_ID,
            repoId: REPO_ID,
        };

        expect(findReusableBaseline({ ...baseOptions, headRepoId: '111111' }, makeBaselineDeps())).toEqual({
            reusable: false,
            reason: 'fork_or_missing_repo_id',
        });

        expect(findReusableBaseline({ ...baseOptions, treeSha: '9'.repeat(40) }, makeBaselineDeps())).toEqual({
            reusable: false,
            reason: 'receipt_metadata_mismatch',
        });

        expect(findReusableBaseline({ ...baseOptions, nodeVersion: '26.12.0' }, makeBaselineDeps())).toEqual({
            reusable: false,
            reason: 'receipt_metadata_mismatch',
        });

        expect(
            findReusableBaseline(
                baseOptions,
                makeBaselineDeps({
                    jobs: REQUIRED_BASELINE_JOB_NAMES.filter((name) => name !== 'Unit App & Core (2/2)').map((name) => ({
                        name,
                        conclusion: 'success',
                    })),
                }),
            ),
        ).toEqual({
            reusable: false,
            reason: 'missing_required_baseline_jobs',
        });

        expect(
            findReusableBaseline(
                baseOptions,
                makeBaselineDeps({
                    artifacts: [
                        { id: 1001, name: getReceiptArtifactName(1), expired: false, workflow_run: { id: 42001 } },
                        { id: 1002, name: BROWSER_WASM_ARTIFACT_NAME, expired: true, workflow_run: { id: 42001 } },
                    ],
                }),
            ),
        ).toEqual({
            reusable: false,
            reason: 'missing_wasm_artifact',
        });

        expect(
            findReusableBaseline(baseOptions, {
                ghJson: () => {
                    throw new Error('GitHub API 503');
                },
            }),
        ).toEqual({
            reusable: false,
            reason: 'api_error',
        });
    });

    it('re-verifies a specific reused baseline run and WASM producer attempt in verifyReusedBaseline', () => {
        const baseOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            treeSha: TESTED_TREE_SHA,
            nodeVersion: NODE_VERSION,
            runId: '42001',
            runAttempt: '2',
            wasmProducerAttempt: '1',
            testedCommitSha: TESTED_COMMIT_SHA,
            headRepoId: REPO_ID,
            repoId: REPO_ID,
        };
        const partialRerunDeps = makeBaselineDeps({
            receiptOverrides: { runAttempt: '2', wasmProducerAttempt: '1' },
            jobsByAttempt: {
                '1': [{ name: 'Build Browser WASM', conclusion: 'success' }],
                '2': [...REQUIRED_BASELINE_JOB_NAMES, 'gates_ok'].map((name) => ({ name, conclusion: 'success' })),
            },
        });
        expect(verifyReusedBaseline(baseOptions, partialRerunDeps).valid).toBe(true);
        expect(verifyReusedBaseline({ ...baseOptions, testedCommitSha: 'f'.repeat(40) }, partialRerunDeps)).toEqual({
            valid: false,
            reason: 'receipt_commit_mismatch',
        });
        expect(verifyReusedBaseline({ ...baseOptions, wasmProducerAttempt: '2' }, partialRerunDeps)).toEqual({
            valid: false,
            reason: 'receipt_wasm_attempt_mismatch',
        });
        expect(verifyReusedBaseline({ ...baseOptions, wasmProducerAttempt: '3' }, partialRerunDeps)).toEqual({
            valid: false,
            reason: 'invalid_verification_parameters',
        });
        expect(verifyReusedBaseline({ ...baseOptions, runAttempt: '1' }, partialRerunDeps)).toEqual({
            valid: false,
            reason: 'run_attempt_mismatch',
        });
    });

    it('verifies gates_ok merge proofs including attempt jobs and merge-diff coverage in verifyMainMerge', () => {
        const baseOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            headSha: MERGE_HEAD_SHA,
            headTreeSha: TESTED_TREE_SHA,
            runId: '42001',
            runAttempt: '1',
        };
        const fullGatesReceipt = {
            gateMode: 'gates_ok',
            passedJobs: [
                'publication_policy',
                'lint',
                'typecheck',
                'unit_app',
                'unit',
                'build_wasm',
                'strict_build',
                'browser_integration',
                'electron_e2e',
            ],
            lanes: ['e2e-save'],
            browserSpecs: ['tests/integration/browser/documentOptimizeSaveUi.test.ts'],
        };
        const matchingSelection = () => ({
            selected: [
                'publication_policy',
                'lint',
                'typecheck',
                'unit_app',
                'unit',
                'build_wasm',
                'rust',
                'scan_cleanup_catastrophe',
                'strict_build',
                'browser_integration',
                'electron_e2e',
            ],
            lanes: ['e2e-save'],
            browser_specs: ['tests/integration/browser/documentOptimizeSaveUi.test.ts'],
        });

        expect(
            verifyMainMerge(baseOptions, makeBaselineDeps({ receiptOverrides: fullGatesReceipt, classifyMainMerge: matchingSelection }))
                .valid,
        ).toBe(true);

        // Rejects legacy draft_gates receipts.
        expect(verifyMainMerge(baseOptions, makeBaselineDeps({ rawReceipt: { ...makeReceipt(), gateMode: 'draft_gates' } }))).toEqual({
            valid: false,
            reason: 'invalid_receipt_schema',
        });

        // Rejects tree mismatch.
        expect(
            verifyMainMerge(
                { ...baseOptions, headTreeSha: 'e'.repeat(40) },
                makeBaselineDeps({ receiptOverrides: fullGatesReceipt, classifyMainMerge: matchingSelection }),
            ),
        ).toEqual({
            valid: false,
            reason: 'receipt_metadata_mismatch',
        });

        // Rejects fork PR runs.
        expect(
            verifyMainMerge(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: fullGatesReceipt,
                    runOverrides: { head_repository: { id: 111111 } },
                    classifyMainMerge: matchingSelection,
                }),
            ),
        ).toEqual({
            valid: false,
            reason: 'run_not_eligible',
        });

        // Rejects when attempt jobs are missing Changed Area Detection (base:main) or gates_ok.
        expect(
            verifyMainMerge(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: fullGatesReceipt,
                    jobs: [{ name: 'gates_ok', conclusion: 'success' }],
                    classifyMainMerge: matchingSelection,
                }),
            ),
        ).toEqual({
            valid: false,
            reason: 'missing_required_merge_jobs',
        });

        // Rejects merge-rename coverage gaps (required job, lane, or browser spec not proven by receipt).
        expect(
            verifyMainMerge(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: {
                        ...fullGatesReceipt,
                        passedJobs: fullGatesReceipt.passedJobs.filter((job) => job !== 'browser_integration'),
                        browserSpecs: [],
                    },
                    classifyMainMerge: matchingSelection,
                }),
            ),
        ).toEqual({
            valid: false,
            reason: 'receipt_coverage_insufficient',
        });

        expect(
            verifyMainMerge(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: { ...fullGatesReceipt, lanes: [] },
                    classifyMainMerge: matchingSelection,
                }),
            ),
        ).toEqual({
            valid: false,
            reason: 'receipt_coverage_insufficient',
        });

        expect(
            verifyMainMerge(
                baseOptions,
                makeBaselineDeps({
                    receiptOverrides: { ...fullGatesReceipt, browserSpecs: [] },
                    classifyMainMerge: matchingSelection,
                }),
            ),
        ).toEqual({
            valid: false,
            reason: 'receipt_coverage_insufficient',
        });
    });

    it('accepts both schema v1 and v2 receipts in findReusableBaseline, verifyReusedBaseline, and verifyMainMerge', () => {
        const baselineOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            treeSha: TESTED_TREE_SHA,
            nodeVersion: NODE_VERSION,
            headRepoId: REPO_ID,
            repoId: REPO_ID,
        };
        const v1Deps = makeBaselineDeps({ rawReceipt: makeV1Receipt() });
        expect(findReusableBaseline(baselineOptions, v1Deps).reusable).toBe(true);
        expect(
            verifyReusedBaseline(
                {
                    ...baselineOptions,
                    runId: '42001',
                    runAttempt: '1',
                    wasmProducerAttempt: '1',
                    testedCommitSha: TESTED_COMMIT_SHA,
                },
                v1Deps,
            ).valid,
        ).toBe(true);

        const v1GatesReceipt = makeV1Receipt({ gateMode: 'gates_ok' });
        const v2GatesReceipt = makeReceipt({ gateMode: 'gates_ok', rustShards: SAMPLE_RUST_SHARDS });
        const mergeOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            headSha: MERGE_HEAD_SHA,
            headTreeSha: TESTED_TREE_SHA,
            runId: '42001',
            runAttempt: '1',
        };
        expect(verifyMainMerge(mergeOptions, makeBaselineDeps({ rawReceipt: v1GatesReceipt })).valid).toBe(true);
        expect(verifyMainMerge(mergeOptions, makeBaselineDeps({ rawReceipt: v2GatesReceipt })).valid).toBe(true);
    });

    it('reads verified v2 Rust proofs in readRustProof and CLI mode and fails closed to empty proof on invalid evidence', () => {
        const proofOptions = {
            repo: REPO,
            workflow: WORKFLOW,
            baseRef: 'main',
            prHeadSha: PR_HEAD_SHA,
            headTreeSha: TESTED_TREE_SHA,
            runId: '42001',
            runAttempt: '1',
        };
        const emptyProof = { rustShards: [], catastrophe: false };
        const v2RustReceipt = {
            gateMode: 'gates_ok',
            rustShards: SAMPLE_RUST_SHARDS,
        };
        const rustJobsWithCatastrophe = [
            { name: 'Changed Area Detection (base:main)', conclusion: 'success' },
            { name: 'gates_ok', conclusion: 'success' },
            { name: 'Rust (scan-cleanup-lib)', conclusion: 'success' },
            { name: 'Rust (scan-cleanup-suite)', conclusion: 'success' },
            { name: 'Scan Cleanup Catastrophe Oracle', conclusion: 'success' },
        ];

        // Happy path with catastrophe and reused PR WASM (no browser-wasm artifact in this run).
        const reusedWasmDeps = makeBaselineDeps({
            receiptOverrides: {
                ...v2RustReceipt,
                wasmProducerRunId: '99999',
                wasmProducerAttempt: '1',
            },
            artifacts: [{ id: 1001, name: getReceiptArtifactName(1), expired: false, workflow_run: { id: 42001 } }],
            jobs: rustJobsWithCatastrophe,
        });
        expect(readRustProof(proofOptions, reusedWasmDeps)).toEqual({
            rustShards: SAMPLE_RUST_SHARDS,
            catastrophe: true,
        });

        // Happy path without catastrophe oracle.
        expect(
            readRustProof(
                proofOptions,
                makeBaselineDeps({
                    receiptOverrides: v2RustReceipt,
                    jobs: rustJobsWithCatastrophe.filter((job) => job.name !== 'Scan Cleanup Catastrophe Oracle'),
                }),
            ),
        ).toEqual({
            rustShards: SAMPLE_RUST_SHARDS,
            catastrophe: false,
        });

        // Non-Rust v2 PR receipt returns empty proof cleanly.
        expect(
            readRustProof(
                proofOptions,
                makeBaselineDeps({
                    receiptOverrides: { gateMode: 'gates_ok', rustShards: [] },
                    jobs: [
                        { name: 'Changed Area Detection (base:main)', conclusion: 'success' },
                        { name: 'gates_ok', conclusion: 'success' },
                    ],
                }),
            ),
        ).toEqual(emptyProof);

        // CLI mode prints JSON and always exits 0, even on missing/v1/API error evidence.
        const chunks: string[] = [];
        const originalWrite = process.stdout.write.bind(process.stdout);
        process.stdout.write = ((chunk: string | Uint8Array) => {
            chunks.push(typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString('utf8'));
            return true;
        }) as typeof process.stdout.write;
        try {
            const okCode = runExactHeadReceiptCli(
                [
                    '--read-rust-proof',
                    '--repo',
                    REPO,
                    '--workflow',
                    WORKFLOW,
                    '--base-ref',
                    'main',
                    '--pr-head-sha',
                    PR_HEAD_SHA,
                    '--head-tree-sha',
                    TESTED_TREE_SHA,
                    '--run-id',
                    '42001',
                    '--run-attempt',
                    '1',
                ],
                reusedWasmDeps,
            );
            expect(okCode).toBe(0);
            expect(JSON.parse(chunks.join(''))).toEqual({
                rustShards: SAMPLE_RUST_SHARDS,
                catastrophe: true,
            });
            chunks.length = 0;
            const errCode = runExactHeadReceiptCli(
                [
                    '--read-rust-proof',
                    '--repo',
                    REPO,
                    '--workflow',
                    WORKFLOW,
                    '--base-ref',
                    'main',
                    '--pr-head-sha',
                    PR_HEAD_SHA,
                    '--head-tree-sha',
                    TESTED_TREE_SHA,
                    '--run-id',
                    '42001',
                    '--run-attempt',
                    '1',
                ],
                {
                    ghJson: () => {
                        throw new Error('GitHub API 503');
                    },
                },
            );
            expect(errCode).toBe(0);
            expect(JSON.parse(chunks.join(''))).toEqual(emptyProof);
            chunks.length = 0;
            const parseErrCode = runExactHeadReceiptCli(['--read-rust-proof', '--run-id']);
            expect(parseErrCode).toBe(0);
            expect(JSON.parse(chunks.join(''))).toEqual(emptyProof);
            expect(() => runExactHeadReceiptCli(['--verify-main-merge', '--', '--read-rust-proof'])).toThrow();
        } finally {
            process.stdout.write = originalWrite;
        }

        // Schema v1 receipt returns empty proof.
        expect(
            readRustProof(
                proofOptions,
                makeBaselineDeps({
                    rawReceipt: makeV1Receipt({ gateMode: 'gates_ok' }),
                    jobs: rustJobsWithCatastrophe,
                }),
            ),
        ).toEqual(emptyProof);

        // Wrong tree SHA returns empty proof.
        expect(
            readRustProof(
                { ...proofOptions, headTreeSha: 'e'.repeat(40) },
                makeBaselineDeps({ receiptOverrides: v2RustReceipt, jobs: rustJobsWithCatastrophe }),
            ),
        ).toEqual(emptyProof);

        // Wrong run attempt returns empty proof.
        expect(
            readRustProof(
                { ...proofOptions, runAttempt: '2' },
                makeBaselineDeps({ receiptOverrides: v2RustReceipt, jobs: rustJobsWithCatastrophe }),
            ),
        ).toEqual(emptyProof);

        // Legacy draft_gates receipt returns empty proof.
        expect(
            readRustProof(
                proofOptions,
                makeBaselineDeps({
                    rawReceipt: { ...makeReceipt(v2RustReceipt), gateMode: 'draft_gates' },
                    jobs: rustJobsWithCatastrophe,
                }),
            ),
        ).toEqual(emptyProof);

        // Failed Rust shard job returns empty proof.
        expect(
            readRustProof(
                proofOptions,
                makeBaselineDeps({
                    receiptOverrides: v2RustReceipt,
                    jobs: rustJobsWithCatastrophe.map((job) =>
                        job.name === 'Rust (scan-cleanup-suite)' ? { ...job, conclusion: 'failure' } : job,
                    ),
                }),
            ),
        ).toEqual(emptyProof);

        // Fork PR run returns empty proof.
        expect(
            readRustProof(
                proofOptions,
                makeBaselineDeps({
                    receiptOverrides: v2RustReceipt,
                    runOverrides: { head_repository: { id: 111111 } },
                    jobs: rustJobsWithCatastrophe,
                }),
            ),
        ).toEqual(emptyProof);

        // API error returns empty proof.
        expect(
            readRustProof(proofOptions, {
                ghJson: () => {
                    throw new Error('GitHub API 503');
                },
            }),
        ).toEqual(emptyProof);
    });
});
