import { mkdirSync, truncateSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import { scanLocalInstallers } from '@scripts/diagnostics/m25FinalSweep';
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

    it('matches installers strictly by target architecture so ARM64 never masks Windows x64 or Linux amd64 (G01)', async () => {
        const dir = await createTestTemporaryDirectory('evb-g01-');
        const makeSized = (name: string, size: number) => {
            const full = join(dir, name);
            writeFileSync(full, '');
            truncateSync(full, size);
        };
        makeSized('EVB-Viewer-Next-0.1.637-nightly.20261221.6-arm64-setup.exe', 29_585_559);
        makeSized('EVB-Viewer-Next-0.1.637-nightly.20261221.6-x64-setup.exe', 50_000_001);
        makeSized('EVB-Viewer-Next-0.1.637-nightly.20261221.6-arm64.deb', 28_000_000);
        makeSized('EVB-Viewer-Next-0.1.637-nightly.20261221.6-amd64.deb', 33_355_880);
        makeSized('EVB-Viewer-Next-0.1.637-nightly.20261221.6-arm64.dmg', 37_722_065);
        makeSized('evb-windows-job-launcher.exe', 400_000);

        const scanned = scanLocalInstallers(dir);
        expect(scanned).toEqual({
            nativeWindowsX64Bytes: 50_000_001,
            nativeMacosArm64Bytes: 37_722_065,
            nativeLinuxX64Bytes: 33_355_880,
        });

        const targets = evaluateM25Targets({
            lane: 'windows-x64',
            mode: 'full',
            steps: [],
            pairedCases: null,
            singleCases: null,
            softwareCases: null,
            g09: null,
            installers: {
                stableRelease: 'v0.1.637',
                stableWindowsX64Bytes: 137_560_711,
                ...scanned,
            },
            pressureScenarios: null,
        });
        expect(targets.find((t) => t.id === 'G01')?.status).toBe('fail');

        const armOnlyDir = join(dir, 'arm-only');
        mkdirSync(armOnlyDir);
        writeFileSync(join(armOnlyDir, 'EVB-Viewer-Next-0.1.637-nightly.20261221.6-arm64-setup.exe'), 'arm');
        writeFileSync(join(armOnlyDir, 'EVB-Viewer-Next-0.1.637-nightly.20261221.6-arm64.deb'), 'arm');
        expect(scanLocalInstallers(armOnlyDir)).toEqual({
            nativeWindowsX64Bytes: null,
            nativeMacosArm64Bytes: null,
            nativeLinuxX64Bytes: null,
        });
    });

    it('reports P10 and G09 pressure as unrun (not run) when no cgroup memory limit was applied', () => {
        const unconstrained = ['unconstrained_default', 'cgroup_180M_default', 'cgroup_80M_default', 'cgroup_80M_le2g'].map((scenario) => ({
            scenario,
            memoryHigh: null,
            zeroMissingRestMs: 12.5,
            visibilityProbeMs: null,
            hiddenReleasedCount: 0,
            maxTrimMs: null,
            cgroupHighEvents: 0,
            cgroupOomEvents: 0,
            stallsOrFailures: 0,
        }));
        const input: IM25EvaluationInput = {
            lane: 'linux-x64',
            mode: 'full',
            steps: [
                {
                    id: 'native-job-check',
                    kind: 'native-job-check',
                    title: 'M19 --job-check',
                    status: 'pass',
                    durationMs: 100,
                    outputPath: '/tmp/job-check.jsonl',
                    summary: 'ok',
                    error: null,
                },
                {
                    id: 'linux-cgroup-pressure',
                    kind: 'linux-cgroup-pressure',
                    title: 'P10 pressure',
                    status: 'pass',
                    durationMs: 100,
                    outputPath: '/tmp/p10.json',
                    summary: 'ok',
                    error: null,
                },
            ],
            pairedCases: null,
            singleCases: null,
            softwareCases: null,
            g09: null,
            installers: null,
            pressureScenarios: unconstrained,
        };
        const p10 = evaluateM25Workloads(input).find((w) => w.id === 'P10');
        expect(p10?.status).toBe('unrun');
        expect(p10?.evidence.toLowerCase()).toContain('not run');

        const g09 = evaluateM25Targets(input).find((t) => t.id === 'G09');
        expect(g09?.status).toBe('unrun');
    });

    it('never reports Windows G06 as WARP pass when P02 did not run or ran on a hardware GPU', () => {
        const base: IM25EvaluationInput = {
            lane: 'windows-x64',
            mode: 'full',
            steps: [],
            pairedCases: null,
            singleCases: null,
            softwareCases: null,
            g09: null,
            installers: null,
            pressureScenarios: null,
        };

        // Missing P02 must report unrun, never WARP pass.
        const missingP02 = evaluateM25Targets(base).find((t) => t.id === 'G06');
        expect(missingP02?.status).toBe('unrun');

        // Hardware GPU P02 must report unrun, never WARP pass.
        const hardwareP02 = evaluateM25Targets({
            ...base,
            pairedCases: [
                {
                    caseId: 'P02',
                    failureCount: 0,
                    nativeGraphics: [{ backend: 'd3d11', adapter: 'Intel UHD Graphics 630', software: false }],
                    metrics: [],
                },
            ],
        }).find((t) => t.id === 'G06');
        expect(hardwareP02?.status).toBe('unrun');
        expect(hardwareP02?.observed).not.toContain('D3D11 WARP software device');

        // Confirmed WARP software device with 0 failures passes G06.
        const warpP02 = evaluateM25Targets({
            ...base,
            pairedCases: [
                {
                    caseId: 'P02',
                    failureCount: 0,
                    nativeGraphics: [{ backend: 'd3d11', adapter: 'Microsoft Basic Render Driver', software: true }],
                    metrics: [],
                },
            ],
        }).find((t) => t.id === 'G06');
        expect(warpP02?.status).toBe('pass');
        expect(warpP02?.observed).toContain('Microsoft Basic Render Driver');
    });
});
