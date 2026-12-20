import { describe, expect, it } from 'vitest';
import {
    buildM25SweepPlan,
    evaluateM25Targets,
    evaluateM25Workloads,
    formatM25SweepMarkdown,
    M25_SECTION_18_ITEMS,
    M25_TARGET_IDS,
    M25_WORKLOAD_IDS,
    type IM25EvaluationInput,
    type IM25StepExecution,
} from '@scripts/diagnostics/m25FinalSweepPlan';

const basePlanOptions = {
    binaryPath: '/opt/evb/evb-viewer-next',
    outDir: '/tmp/m25-out',
    gitSha: '478e239411abcdef1234567890abcdef12345678',
    skipPaired: false,
    skipCargo: false,
    includeG09InDryRun: false,
    installerDir: null,
} as const;

describe('M25 final sweep plan and evaluation', () => {
    it('builds the complete Linux full plan with paired M01, software fallbacks, G09, pressure and checks', () => {
        const plan = buildM25SweepPlan({ ...basePlanOptions, lane: 'linux-x64', mode: 'full' });
        const ids = plan.steps.map((step) => step.id);
        expect(ids).toEqual([
            'native-version-check',
            'm01-paired',
            'm01-lavapipe',
            'm01-llvmpipe',
            'g09-cycles',
            'g09-teardown',
            'g09-reader-teardown',
            'native-view-check',
            'native-djvu-check',
            'native-job-check',
            'native-p03-zoom',
            'linux-cgroup-pressure',
            'cargo-p07e-boundary',
            'm01-installers',
        ]);
        expect(plan.steps.every((step) => step.runnableNow)).toBe(true);
    });

    it('keeps local macOS strictly window-free and emits hosted workflow dispatch commands', () => {
        const plan = buildM25SweepPlan({ ...basePlanOptions, lane: 'macos-arm64', mode: 'full' });
        const runnableWindowed = plan.steps.filter((step) => step.windowed && step.runnableNow);
        expect(runnableWindowed).toEqual([]);
        expect(plan.steps.find((step) => step.id === 'native-djvu-check')?.runnableNow).toBe(true);
        expect(plan.steps.find((step) => step.id === 'native-view-check')?.runnableNow).toBe(true);
        expect(plan.steps.find((step) => step.id === 'native-job-check')?.runnableNow).toBe(true);
        expect(plan.crossLaneCommands.macosHostedM10Paired).toContain('process-safety-platform.yml');
        expect(plan.crossLaneCommands.macosHostedM10Paired).toContain(`source_sha=${basePlanOptions.gitSha}`);
    });

    it('defers paired runs, software renderers and G09 in dry-run mode unless requested', () => {
        const dryRun = buildM25SweepPlan({ ...basePlanOptions, lane: 'linux-x64', mode: 'dry-run' });
        expect(dryRun.steps.some((step) => step.id === 'm01-native-smoke' && step.runnableNow)).toBe(true);
        expect(dryRun.steps.some((step) => step.id === 'm01-paired')).toBe(false);
        expect(dryRun.steps.find((step) => step.id === 'g09-cycles')?.runnableNow).toBe(false);
        expect(dryRun.steps.find((step) => step.id === 'm01-lavapipe')?.runnableNow).toBe(false);
        expect(dryRun.steps.find((step) => step.id === 'linux-cgroup-pressure')?.runnableNow).toBe(true);

        const withG09 = buildM25SweepPlan({ ...basePlanOptions, lane: 'linux-x64', mode: 'dry-run', includeG09InDryRun: true });
        expect(withG09.steps.find((step) => step.id === 'g09-cycles')?.runnableNow).toBe(true);
    });

    it('never silently passes section 18 hardware targets and evaluates G01-G10 deterministically', () => {
        const passingSteps: IM25StepExecution[] = [
            {
                id: 'm01-paired',
                kind: 'm01-paired',
                title: 'M01 paired',
                status: 'pass',
                durationMs: 1000,
                outputPath: '/tmp/m01-paired',
                summary: 'ok',
                error: null,
            },
            {
                id: 'm01-lavapipe',
                kind: 'm01-native',
                title: 'lavapipe',
                status: 'pass',
                durationMs: 500,
                outputPath: '/tmp/m01-lavapipe',
                summary: 'ok',
                error: null,
            },
            {
                id: 'm01-llvmpipe',
                kind: 'm01-native',
                title: 'llvmpipe',
                status: 'pass',
                durationMs: 500,
                outputPath: '/tmp/m01-llvmpipe',
                summary: 'ok',
                error: null,
            },
            {
                id: 'g09-cycles',
                kind: 'm01-cycles',
                title: 'G09 cycles',
                status: 'pass',
                durationMs: 500,
                outputPath: '/tmp/g09',
                summary: 'ok',
                error: null,
            },
        ];
        const input: IM25EvaluationInput = {
            lane: 'linux-x64',
            mode: 'full',
            steps: passingSteps,
            pairedCases: [
                {
                    caseId: 'P01',
                    failureCount: 0,
                    metrics: [{ key: 'settled45sMiB', aMedian: 380, eMedian: 80, pairedRatio: 0.21, status: 'within-screen' }],
                },
                {
                    caseId: 'P02',
                    failureCount: 0,
                    metrics: [
                        { key: 'firstSignalMs', aMedian: 1300, eMedian: 210, pairedRatio: 0.16, status: 'within-screen' },
                        { key: 'busyPeakMiB', aMedian: 440, eMedian: 175, pairedRatio: 0.4, status: 'within-screen' },
                        { key: 'settled45sMiB', aMedian: 430, eMedian: 155, pairedRatio: 0.36, status: 'within-screen' },
                    ],
                },
            ],
            singleCases: null,
            softwareCases: [{ caseId: 'P02', runs: 1, failureCount: 0, pageMatchFailureCount: 0, metrics: { firstSignalMs: 420 } }],
            g09: {
                cyclesInvestigate: false,
                cyclesGrowthPercent: 0.12,
                cyclesRetainedCount: 0,
                teardownInvestigate: false,
                teardownGrowthPercent: 0.08,
                readerTeardownInvestigate: false,
                readerTeardownGrowthPercent: -2.67,
                readerTeardownRetainedCount: 0,
            },
            installers: {
                stableRelease: 'v0.1.629',
                stableWindowsX64Bytes: 137_560_711,
                nativeWindowsX64Bytes: 25_426_316,
                nativeMacosArm64Bytes: 22_385_751,
                nativeLinuxX64Bytes: 25_595_772,
            },
            pressureScenarios: [
                {
                    scenario: 'cgroup_80M_default',
                    memoryHigh: '80M',
                    zeroMissingRestMs: 701,
                    visibilityProbeMs: 466,
                    hiddenReleasedCount: 1,
                    maxTrimMs: 0.92,
                    cgroupHighEvents: 39,
                    cgroupOomEvents: 0,
                    stallsOrFailures: 0,
                },
            ],
        };

        const targets = evaluateM25Targets(input);
        expect(targets.map((t) => t.id)).toEqual([...M25_TARGET_IDS]);
        const byId = new Map(targets.map((t) => [t.id, t]));
        expect(byId.get('G01')?.status).toBe('pass');
        expect(byId.get('G02')?.status).toBe('external-lane');
        expect(byId.get('G03')?.status).toBe('section-18-hardware');
        expect(byId.get('G04')?.status).toBe('section-18-hardware');
        expect(byId.get('G05')?.status).toBe('section-18-hardware');
        expect(byId.get('G06')?.status).toBe('pass');
        expect(byId.get('G07')?.status).toBe('section-18-hardware');
        expect(byId.get('G08')?.status).toBe('pass');
        expect(byId.get('G09')?.status).toBe('pass');
        expect(byId.get('G10')?.status).toBe('pass');

        const overLimit = evaluateM25Targets({
            ...input,
            installers: { ...input.installers!, nativeWindowsX64Bytes: 50_000_001 },
        });
        expect(overLimit.find((t) => t.id === 'G01')?.status).toBe('fail');

        const nonG08Fail = evaluateM25Targets({
            ...input,
            steps: [
                ...passingSteps,
                {
                    id: 'm01-installers',
                    kind: 'm01-installers',
                    title: 'installers',
                    status: 'fail',
                    durationMs: 100,
                    outputPath: '/tmp/installers.json',
                    summary: 'Failed',
                    error: 'offline',
                },
            ],
        });
        expect(nonG08Fail.find((t) => t.id === 'G08')?.status).toBe('pass');
    });

    it('evaluates G02 directly on windows-x64 and renders every P01-P14/P07E and G01-G10 row in Markdown', () => {
        const plan = buildM25SweepPlan({ ...basePlanOptions, lane: 'windows-x64', mode: 'full' });
        const input: IM25EvaluationInput = {
            lane: 'windows-x64',
            mode: 'full',
            steps: [],
            pairedCases: [
                {
                    caseId: 'P01',
                    failureCount: 0,
                    metrics: [{ key: 'settled45sMiB', aMedian: 125.9, eMedian: 11.8, pairedRatio: 0.094, status: 'within-screen' }],
                },
            ],
            singleCases: null,
            softwareCases: null,
            g09: null,
            installers: null,
            pressureScenarios: null,
        };
        const targets = evaluateM25Targets(input);
        expect(targets.find((t) => t.id === 'G02')?.status).toBe('pass');
        expect(targets.find((t) => t.id === 'G03')?.status).toBe('section-18-hardware');
        expect(targets.find((t) => t.id === 'G04')?.status).toBe('section-18-hardware');

        const workloads = evaluateM25Workloads(input);
        expect(workloads.map((w) => w.id)).toEqual([...M25_WORKLOAD_IDS]);

        const md = formatM25SweepMarkdown({
            generatedAt: '2026-12-21T00:00:00.000Z',
            lane: 'windows-x64',
            mode: 'full',
            gitSha: basePlanOptions.gitSha,
            binaryPath: basePlanOptions.binaryPath,
            binarySha256: 'abc',
            enginePath: '/opt/evb/evb-engine.exe',
            engineSha256: 'def',
            steps: [],
            workloads,
            targets,
            section18: M25_SECTION_18_ITEMS,
            crossLaneCommands: plan.crossLaneCommands,
            passed: true,
        });
        for (const id of [...M25_WORKLOAD_IDS, ...M25_TARGET_IDS]) {
            expect(md).toContain(`**${id}**`);
        }
        expect(md).toContain('Section 18 Hardware & Owner Gates');
        expect(md).toContain('process-safety-platform.yml');
    });
});
