import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
    buildRustCommandPlan,
    buildTsCommandPlan,
    classifyCargoMutantsOutcome,
    classifyStrykerMutantStatus,
    DEFAULT_CAPS,
    formatHumanSummary,
    HARD_CAPS,
    MUTANTS_CONFIG_PATH,
    parseCargoMutantsOutcomes,
    parseMutationCliArgs,
    parseStrykerJsonReport,
    PINNED_TOOL_VERSIONS,
    renderUnitCoreVitestConfig,
    sampleWithCap,
    STRYKER_CONFIG_PATH,
    summarizeMutationReport,
    validateTargetPath,
} from '../../../scripts/mutation/run.mjs';
import strykerConfig from '../../../scripts/mutation/stryker.config.mjs';

const repoRoot = process.cwd();

describe('on-demand mutation runner (PR-G, #2106)', () => {
    describe('CLI argument parsing and cap enforcement', () => {
        it('applies TS defaults for a single file and optional test file', () => {
            const parsed = parseMutationCliArgs([
                '--ts',
                'packages/document-store/documentDirectory.ts',
                '--test',
                'tests/unit/packages/documentStore.test.ts',
                '--dry-run',
            ]);

            expect(parsed).toEqual({
                mode: 'ts',
                targetFile: 'packages/document-store/documentDirectory.ts',
                testFile: 'tests/unit/packages/documentStore.test.ts',
                rustPackage: null,
                inDiff: null,
                maxMutants: DEFAULT_CAPS.ts.maxMutants,
                timeoutSec: DEFAULT_CAPS.ts.timeoutSec,
                seed: DEFAULT_CAPS.ts.seed,
                dryRun: true,
                jsonOut: null,
            });
        });

        it('applies Rust defaults for a single package and file', () => {
            const parsed = parseMutationCliArgs([
                '--rust',
                'evb-pdf-page-ops',
                '--file',
                'native/pdf-page-ops/src/content_parse.rs',
                '--in-diff',
                'origin/main',
            ]);

            expect(parsed).toEqual({
                mode: 'rust',
                targetFile: 'native/pdf-page-ops/src/content_parse.rs',
                testFile: null,
                rustPackage: 'evb-pdf-page-ops',
                inDiff: 'origin/main',
                maxMutants: DEFAULT_CAPS.rust.maxMutants,
                timeoutSec: DEFAULT_CAPS.rust.timeoutSec,
                seed: DEFAULT_CAPS.rust.seed,
                dryRun: false,
                jsonOut: null,
            });
        });

        it('enforces hard caps on --max-mutants and --timeout-sec for TS and Rust', () => {
            expect(() =>
                parseMutationCliArgs([
                    '--ts',
                    'packages/document-store/documentDirectory.ts',
                    '--max-mutants',
                    String(HARD_CAPS.ts.maxMutants + 1),
                ]),
            ).toThrow(/exceeds hard cap/u);

            expect(() =>
                parseMutationCliArgs([
                    '--ts',
                    'packages/document-store/documentDirectory.ts',
                    '--timeout-sec',
                    String(HARD_CAPS.ts.timeoutSec + 1),
                ]),
            ).toThrow(/exceeds hard cap/u);

            expect(() =>
                parseMutationCliArgs([
                    '--rust',
                    'evb-pdf-page-ops',
                    '--file',
                    'native/pdf-page-ops/src/content_parse.rs',
                    '--max-mutants',
                    String(HARD_CAPS.rust.maxMutants + 1),
                ]),
            ).toThrow(/exceeds hard cap/u);

            expect(() =>
                parseMutationCliArgs([
                    '--rust',
                    'evb-pdf-page-ops',
                    '--file',
                    'native/pdf-page-ops/src/content_parse.rs',
                    '--timeout-sec',
                    String(HARD_CAPS.rust.timeoutSec + 1),
                ]),
            ).toThrow(/exceeds hard cap/u);

            expect(() => parseMutationCliArgs(['--ts', 'packages/document-store/documentDirectory.ts', '--max-mutants', '0'])).toThrow(
                /greater than 0/u,
            );
            expect(() => parseMutationCliArgs(['--ts', 'packages/document-store/documentDirectory.ts', '--timeout-sec', '-5'])).toThrow(
                /positive integer/u,
            );
        });

        it('rejects broad/uncapped globs, path traversal, and invalid mode combinations', () => {
            for (const badPath of [
                'packages/**/*.ts',
                'packages/document-store/*.ts',
                'packages/document-store/{a,b}.ts',
                'packages/document-store/doc?.ts',
                'packages/document-store/',
                '../packages/document-store/documentDirectory.ts',
                '/abs/path/documentDirectory.ts',
                'tests/unit/packages/documentStore.test.ts',
            ]) {
                expect(() => validateTargetPath(badPath, 'ts-source')).toThrow();
            }

            expect(() => validateTargetPath('native/pdf-page-ops/src/*.rs', 'rust-source')).toThrow(/globbed/u);
            expect(() => validateTargetPath('native/pdf-page-ops/src/**/*.rs', 'rust-source')).toThrow(/globbed/u);
            expect(() => parseMutationCliArgs(['--rust', 'evb-pdf-page-ops'])).toThrow(/requires --file/u);
            expect(() =>
                parseMutationCliArgs([
                    '--ts',
                    'packages/document-store/documentDirectory.ts',
                    '--rust',
                    'evb-pdf-page-ops',
                    '--file',
                    'native/pdf-page-ops/src/content_parse.rs',
                ]),
            ).toThrow(/not both/u);
            expect(() => parseMutationCliArgs([])).toThrow(/Specify either/u);
        });
    });

    describe('command plans and G6 config isolation', () => {
        it('invokes cargo-mutants with --config scripts/mutation/mutants.toml and never touches .cargo/', () => {
            const options = parseMutationCliArgs([
                '--rust',
                'evb-pdf-page-ops',
                '--file',
                'native/pdf-page-ops/src/content_parse.rs',
                '--max-mutants',
                '15',
            ]);
            const plan = buildRustCommandPlan(options, '/tmp/evb-mutation-test');

            expect(plan.command).toBe('cargo');
            expect(plan.args).toContain('--config');
            expect(plan.args[plan.args.indexOf('--config') + 1]).toBe(MUTANTS_CONFIG_PATH);
            expect(plan.args).toContain('--manifest-path');
            expect(plan.args[plan.args.indexOf('--manifest-path') + 1]).toBe('native/Cargo.toml');
            expect(plan.args).toContain('--file');
            expect(plan.args[plan.args.indexOf('--file') + 1]).toBe('pdf-page-ops/src/content_parse.rs');
            expect(plan.args).toContain('--timeout');
            expect(plan.args).toContain('--build-timeout');
            expect(plan.args.join(' ')).not.toContain('.cargo/');
            expect(existsSync(path.join(repoRoot, '.cargo', 'mutants.toml'))).toBe(false);

            const tomlContent = readFileSync(path.join(repoRoot, MUTANTS_CONFIG_PATH), 'utf8');
            expect(tomlContent).toContain('Display');
            expect(tomlContent).toContain('Debug');
            expect(tomlContent).toContain('minimum_test_timeout =');
            expect(tomlContent).not.toMatch(/^\s*(?:build_)?timeout\s*=/mu);
        });

        it('pins StrykerJS 10.1.1 via pnpm dlx and isolates temp/report files in scratch dir', () => {
            const options = parseMutationCliArgs([
                '--ts',
                'packages/document-store/documentDirectory.ts',
                '--test',
                'tests/unit/packages/documentStore.test.ts',
                '--max-mutants',
                '10',
            ]);
            const scratchDir = '/tmp/evb-mutation-test';
            const plan = buildTsCommandPlan(options, scratchDir);

            expect(plan.command).toBe('pnpm');
            expect(plan.args).toContain('dlx');
            expect(plan.args).toContain(`--package=${PINNED_TOOL_VERSIONS.strykerCore}`);
            expect(plan.args).toContain(`--package=${PINNED_TOOL_VERSIONS.strykerVitestRunner}`);
            expect(plan.args).toContain(STRYKER_CONFIG_PATH);
            expect(plan.env.EVB_MUTATION_TEMP_DIR).toBe(path.join(scratchDir, 'stryker-tmp'));
            expect(plan.env.EVB_MUTATION_REPORT_JSON).toBe(path.join(scratchDir, 'stryker-report.json'));
            expect(plan.env.EVB_MUTATION_VITEST_CONFIG).toBe(path.join(scratchDir, 'vitest.mutation.config.mjs'));

            const vitestConfigSource = renderUnitCoreVitestConfig(options.testFile);
            expect(vitestConfigSource).toContain("name: 'unit-core'");
            expect(vitestConfigSource).toContain('isolate: false');
            expect(vitestConfigSource).toContain('tests/unit/packages/documentStore.test.ts');

            expect(strykerConfig.thresholds).toMatchObject({ break: null });
            expect(strykerConfig.testRunner).toBe('vitest');
        });
    });

    describe('report classification and advisory summary', () => {
        it('classifies StrykerJS and cargo-mutants outcomes into all required buckets', () => {
            expect(classifyStrykerMutantStatus('Killed')).toBe('killed');
            expect(classifyStrykerMutantStatus('Survived')).toBe('survived');
            expect(classifyStrykerMutantStatus('Ignored')).toBe('equivalent');
            expect(classifyStrykerMutantStatus('CompileError')).toBe('uncompilable');
            expect(classifyStrykerMutantStatus('NoCoverage')).toBe('uncovered');
            expect(classifyStrykerMutantStatus('Timeout')).toBe('timeout');
            expect(classifyStrykerMutantStatus('RuntimeError')).toBe('toolError');

            expect(classifyCargoMutantsOutcome('CaughtMutant')).toBe('killed');
            expect(classifyCargoMutantsOutcome('MissedMutant')).toBe('survived');
            expect(classifyCargoMutantsOutcome('Equivalent')).toBe('equivalent');
            expect(classifyCargoMutantsOutcome('Unviable')).toBe('uncompilable');
            expect(classifyCargoMutantsOutcome('Uncovered')).toBe('uncovered');
            expect(classifyCargoMutantsOutcome('Timeout')).toBe('timeout');
            expect(classifyCargoMutantsOutcome('Failure')).toBe('toolError');
        });

        it('parses Stryker and cargo-mutants payloads and summarizes timings, buckets, and unexaminedTail', () => {
            const strykerEntries = parseStrykerJsonReport({
                files: {
                    'packages/document-store/documentDirectory.ts': {
                        mutants: [
                            {
                                id: '1',
                                status: 'Killed',
                                mutatorName: 'ConditionalExpression',
                                replacement: 'true',
                                location: { start: { line: 10 } },
                            },
                            {
                                id: '2',
                                status: 'Survived',
                                mutatorName: 'BooleanLiteral',
                                replacement: 'false',
                                location: { start: { line: 22 } },
                            },
                            {
                                id: '3',
                                status: 'Ignored',
                                mutatorName: 'StringLiteral',
                                replacement: '""',
                                location: { start: { line: 30 } },
                            },
                            {
                                id: '4',
                                status: 'CompileError',
                                mutatorName: 'BlockStatement',
                                replacement: '{}',
                                location: { start: { line: 40 } },
                            },
                            {
                                id: '5',
                                status: 'NoCoverage',
                                mutatorName: 'ArithmeticOperator',
                                replacement: '-',
                                location: { start: { line: 50 } },
                            },
                            {
                                id: '6',
                                status: 'Timeout',
                                mutatorName: 'ConditionalExpression',
                                replacement: 'true',
                                location: { start: { line: 60 } },
                            },
                            {
                                id: '7',
                                status: 'RuntimeError',
                                mutatorName: 'MethodExpression',
                                replacement: 'x',
                                location: { start: { line: 70 } },
                            },
                        ],
                    },
                },
            });

            const report = summarizeMutationReport({
                mode: 'ts',
                targetFile: 'packages/document-store/documentDirectory.ts',
                testFile: 'tests/unit/packages/documentStore.test.ts',
                caps: { maxMutants: 7, timeoutSec: 300, seed: 2106 },
                dryRun: false,
                entries: strykerEntries,
                unexaminedTail: 13,
                timings: { setupMs: 12.4, baselineMs: 850.6, executionMs: 4210.2 },
            });

            expect(report.advisoryOnly).toBe(true);
            expect(report.thresholdEnforced).toBe(false);
            expect(report.counts).toEqual({
                killed: 1,
                survived: 1,
                equivalent: 1,
                uncompilable: 1,
                uncovered: 1,
                timeout: 1,
                toolError: 1,
                unexaminedTail: 13,
            });
            expect(report.examinedTotal).toBe(7);
            expect(report.discoveredTotal).toBe(20);
            expect(report.timings).toEqual({ setupMs: 12, baselineMs: 851, executionMs: 4210 });
            expect(report.survivors).toHaveLength(1);
            expect(report.survivors[0]).toMatchObject({ id: '2', line: 22, mutator: 'BooleanLiteral' });

            const human = formatHumanSummary(report);
            expect(human).toContain('advisory only');
            expect(human).toContain('unexaminedTail=13');
            expect(human).toContain('setupMs=12 baselineMs=851 executionMs=4210');

            const rustParsed = parseCargoMutantsOutcomes({
                outcomes: [
                    { scenario: 'Baseline', summary: 'Success', phase_results: [{ duration: 1.5 }] },
                    {
                        scenario: {
                            Mutant: {
                                file: 'native/pdf-page-ops/src/content_parse.rs',
                                span: { start: { line: 90 } },
                                replacement: 'Ok(())',
                            },
                        },
                        summary: 'MissedMutant',
                    },
                ],
            });
            expect(rustParsed.baselineMs).toBe(1500);
            expect(rustParsed.entries).toEqual([
                expect.objectContaining({
                    bucket: 'survived',
                    file: 'native/pdf-page-ops/src/content_parse.rs',
                    line: 90,
                    replacement: 'Ok(())',
                }),
            ]);
        });

        it('deterministically samples with cap and reports unexaminedTail', () => {
            const items = Array.from({ length: 100 }, (_, index) => index + 1);
            const first = sampleWithCap(items, 10, 2106);
            const second = sampleWithCap(items, 10, 2106);

            expect(first.selected).toHaveLength(10);
            expect(first.unexaminedTail).toBe(90);
            expect(first.selected).toEqual(second.selected);
        });
    });
});
