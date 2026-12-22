/**
 * Planning, evaluation and reporting for the final M25 sweep
 * (docs/gpui-migration.md, sections 6, 14.2 M25 row, 18 and D27).
 *
 * Pure module: constructs the per-lane execution plan, evaluates frozen
 * G01–G10 targets and P01–P14 + P07E workload statuses from parsed artifacts,
 * and keeps hardware-gated section 18 items explicitly marked as
 * `section-18-hardware` rather than silently passing them.
 */
import { join } from 'node:path';
import { assertNever } from '@contracts/assertNever';

export const M25_SWEEP_MODES = ['full', 'dry-run'] as const;
export type TM25SweepMode = (typeof M25_SWEEP_MODES)[number];

export const M25_SWEEP_LANES = ['linux-x64', 'windows-x64', 'macos-arm64'] as const;
export type TM25SweepLane = (typeof M25_SWEEP_LANES)[number];

export const M25_WORKLOAD_IDS = [
    'P01',
    'P02',
    'P03',
    'P04',
    'P05',
    'P06',
    'P07',
    'P07E',
    'P08',
    'P09',
    'P10',
    'P11',
    'P12',
    'P13',
    'P14',
] as const;
export type TM25WorkloadId = (typeof M25_WORKLOAD_IDS)[number];

export const M25_TARGET_IDS = ['G01', 'G02', 'G03', 'G04', 'G05', 'G06', 'G07', 'G08', 'G09', 'G10'] as const;
export type TM25TargetId = (typeof M25_TARGET_IDS)[number];

export type TM25StepKind =
    | 'm01-paired'
    | 'm01-native'
    | 'm01-cycles'
    | 'm01-teardown'
    | 'm01-reader-teardown'
    | 'm01-installers'
    | 'native-view-check'
    | 'native-djvu-check'
    | 'native-job-check'
    | 'native-version-check'
    | 'native-p03-zoom'
    | 'linux-cgroup-pressure'
    | 'cargo-p07e-boundary';

export type TM25StepStatus = 'pass' | 'fail' | 'skipped' | 'planned';

export type TM25OutcomeStatus =
    'pass' | 'dry-run-pass' | 'investigate' | 'fail' | 'stage-verified' | 'external-lane' | 'section-18-hardware' | 'unrun';

export interface IM25PinnedFixture {
    readonly id: 'P02' | 'P03' | 'P04' | 'P05';
    readonly bytes: number;
    readonly sha256: string;
}

/** Appendix C pins: located by size and SHA-256 so no document names appear here. */
export const M25_PINNED_FIXTURES = {
    P02: {
        id: 'P02',
        bytes: 1_115_445,
        sha256: '9ff191ef66b863760e6fe95c45971cca20818b2da89175d32a415ed008d3017b',
    },
    P03: {
        id: 'P03',
        bytes: 229_887,
        sha256: '8b6d65afbe68aec282895976245311402fad92255e00092aa35bfec7403301df',
    },
    P04: {
        id: 'P04',
        bytes: 382_426,
        sha256: 'e5d9403113c708f88b97953ee39ceab8e74dea7ee5f874eb3226b42f81cb5ebc',
    },
    P05: {
        id: 'P05',
        bytes: 1_635_789,
        sha256: '3b6921b03219be852b4785beabf622bf37be2156c079e00351fdbf0e81bcd763',
    },
} as const satisfies Readonly<Record<'P02' | 'P03' | 'P04' | 'P05', IM25PinnedFixture>>;

export const G01_WINDOWS_X64_INSTALLER_LIMIT_BYTES = 50_000_000;
export const G02_WINDOWS_BLANK_IDLE_LIMIT_MIB = 80;
export const G03_CONSTRAINED_READING_LIMIT_MIB = 200;
export const G04_WINDOWS_HDD_COLD_LIMIT_MS = 3_000;
export const G10_SIGNAL_RATIO_HYPOTHESIS = 0.5;
export const G10_IDLE_RATIO_HYPOTHESIS = 0.5;
export const G10_PEAK_RATIO_HYPOTHESIS = 0.7;

export interface IM25WorkloadSpec {
    readonly id: TM25WorkloadId;
    readonly summary: string;
    readonly automatedBySteps: readonly string[];
    readonly stageClosure: string;
    readonly section18Note: string | null;
}

export const M25_WORKLOAD_CATALOG = [
    {
        id: 'P01',
        summary: 'Clean blank start, offline shell readiness and 45 s idle memory',
        automatedBySteps: ['m01-paired', 'm01-native-smoke'],
        stageClosure: 'M01/M07/M10/M25 harness',
        section18Note: null,
    },
    {
        id: 'P02',
        summary: 'First correct page, forward/reverse scroll, zoom 100->210->fit and 45 s settled memory',
        automatedBySteps: ['m01-paired', 'm01-native-smoke', 'm01-lavapipe', 'm01-llvmpipe', 'native-view-check'],
        stageClosure: 'M01/M04/M05/M07/M15/M25',
        section18Note: 'True OS-cold HDD launch (G04) requires section 18 item 1 hardware',
    },
    {
        id: 'P03',
        summary: 'Dim scanned spread whole page and high-zoom thin-stroke legibility',
        automatedBySteps: ['native-p03-zoom'],
        stageClosure: 'M05 G08 pixel oracle + M25 high-zoom rest control',
        section18Note: null,
    },
    {
        id: 'P04',
        summary: 'Mixed vector and photograph, DPI/zoom steps, wheel zoom and horizontal pan',
        automatedBySteps: ['m01-paired', 'm01-native-smoke'],
        stageClosure: 'M01/M05/M07/M25',
        section18Note: null,
    },
    {
        id: 'P05',
        summary: '80-page DjVu jumps 1->17->80->1, rotation, spread and thumbnails',
        automatedBySteps: ['m01-paired', 'm01-native-smoke', 'm01-lavapipe', 'm01-llvmpipe', 'native-djvu-check'],
        stageClosure: 'M06/M07/M25',
        section18Note: null,
    },
    {
        id: 'P06',
        summary: 'Bundled, indirect, bookmarked and missing-sibling DjVu controls plus derived search',
        automatedBySteps: ['native-djvu-check'],
        stageClosure: 'M06 `--djvu-check` + M16 derived-book search',
        section18Note: null,
    },
    {
        id: 'P07',
        summary: '1,000/2,500-page deep jump, rare/absent/common search and cancellation',
        automatedBySteps: [],
        stageClosure: 'M15 deep navigation + M16 2,500-page search lane + M25 search payload optimization (#2613)',
        section18Note: null,
    },
    {
        id: 'P07E',
        summary: 'Live edits (pasted image, pointed Syriac, dense ink), 65,535/65,536/65,537 byte key boundary',
        automatedBySteps: ['cargo-p07e-boundary'],
        stageClosure: 'M04 key-boundary control + M17 real-input P07E lane',
        section18Note: null,
    },
    {
        id: 'P08',
        summary: 'Two linked windows and unrelated book, tab transfer, edit/save/undo isolation',
        automatedBySteps: ['g09-reader-teardown'],
        stageClosure: 'M14 linked-window lane + M17 ED09 + M25 dual-reader teardown',
        section18Note: null,
    },
    {
        id: 'P09',
        summary: 'Mixed-script pointed/unpointed search, copy, markup, rotation, save and structured DOCX',
        automatedBySteps: [],
        stageClosure: 'M16 P09/A24 + M17/M18 markup/rotation + M20 R15 DOCX',
        section18Note: null,
    },
    {
        id: 'P10',
        summary: 'Multi-tab workload under memory pressure, job cancel and return to reserve',
        automatedBySteps: ['native-job-check', 'linux-cgroup-pressure'],
        stageClosure: 'M19 `--job-check` + M25 Linux cgroup `memory.high` 3-tab pressure retest',
        section18Note: null,
    },
    {
        id: 'P11',
        summary: 'Crash recovery with focused draft and pending publication plus file-association launch',
        automatedBySteps: [],
        stageClosure: 'M12 S0-S6 interruption table + M14 P11 lane',
        section18Note: null,
    },
    {
        id: 'P12',
        summary: 'Dirty PDF and selected-page print preview, cancel and output verification',
        automatedBySteps: [],
        stageClosure: 'M09/M22 print-to-PDF and CUPS/GTK/GDI/PDFKit lanes',
        section18Note: 'Physical printer verification on each OS remains section 18 item 4',
    },
    {
        id: 'P13',
        summary: 'Software device fallback (lavapipe/llvmpipe/WARP), resize and RDP recovery',
        automatedBySteps: ['m01-lavapipe', 'm01-llvmpipe'],
        stageClosure: 'M03 adapter/RDP recovery + M25 Linux software lanes',
        section18Note: 'Old integrated Windows GPU device-loss drill remains section 18 item 2',
    },
    {
        id: 'P14',
        summary: 'Installed profile upgrade, opt-in isolation and compatible update continuity',
        automatedBySteps: ['native-version-check', 'm01-installers'],
        stageClosure: 'M09 profile inspector + M23 opt-in matrix + M26 U2/U3 private rehearsals',
        section18Note: 'Windows Store submission remains section 18 item 6',
    },
] as const satisfies readonly IM25WorkloadSpec[];

export interface IM25TargetSpec {
    readonly id: TM25TargetId;
    readonly rule: string;
    readonly section18Item: number | null;
}

export const M25_TARGET_CATALOG = [
    { id: 'G01', rule: '<= 50,000,000 decimal bytes Windows x64 direct installer', section18Item: null },
    { id: 'G02', rule: '<= 80 MiB Windows blank idle private working set at 45 s', section18Item: null },
    {
        id: 'G03',
        rule: '<= 200 MiB settled ordinary reading on constrained 2-4 GiB Windows PC',
        section18Item: 1,
    },
    { id: 'G04', rule: '<= 3 s median OS-cold P02 first page on physical Windows 10 HDD', section18Item: 1 },
    { id: 'G05', rule: '60 Hz interactive goal (>= 95% fresh advances) on fixed 60 Hz hardware', section18Item: 2 },
    { id: 'G06', rule: 'Usable software fallback (lavapipe/llvmpipe/WARP) with zero stalls', section18Item: null },
    { id: 'G07', rule: '120 Hz exploratory cadence on verified 120 Hz hardware', section18Item: 2 },
    { id: 'G08', rule: 'Zero user-visible loss (wrong-page frame, paint failure, stall or thin-ink loss)', section18Item: null },
    { id: 'G09', rule: 'No pressure collapse (<= 10% growth across cycles 2-4 -> 8-10, 0 retained leases)', section18Item: null },
    { id: 'G10', rule: 'Earlier stretch ratios (signal <= 0.5, idle <= 0.5, peak <= 0.7), evaluated independently', section18Item: null },
] as const satisfies readonly IM25TargetSpec[];

export interface IM25Section18Item {
    readonly item: number;
    readonly targetOrWorkload: string;
    readonly reason: string;
    readonly waiver: string;
}

export const M25_SECTION_18_ITEMS = [
    {
        item: 1,
        targetOrWorkload: 'G03, G04, P02 cold HDD',
        reason: 'Physical Windows 10 PC with rotating HDD and 2-4 GiB RAM is outside the compute fleet',
        waiver: 'Waived for Nightly (D24); required before M29 unless waived',
    },
    {
        item: 2,
        targetOrWorkload: 'G05, G07, P13 old iGPU',
        reason: 'Fixed 60 Hz / 120 Hz physical displays and old integrated Windows GPU are outside the fleet',
        waiver: 'Waived for Nightly (D24); required before M29 unless waived',
    },
    {
        item: 3,
        targetOrWorkload: 'Windows ARM64 interactive',
        reason: 'Physical Windows ARM64 device with display, touchpad and printer driver is outside the fleet',
        waiver: 'Waived for Nightly (D24); hosted ARM64 builds gate CI',
    },
    {
        item: 4,
        targetOrWorkload: 'P12 physical printer',
        reason: 'Physical printer queues on Windows, macOS and Linux require owner hardware',
        waiver: 'Waived for Nightly (D24); controlled PDF/spool print covered in M09/M22',
    },
    {
        item: 5,
        targetOrWorkload: 'Live screen readers (AT)',
        reason: 'Narrator/NVDA, VoiceOver and Orca interactive sessions require owner sign-off',
        waiver: 'Waived for Nightly (D24); programmatic AT-SPI/AX/UIA checks run in M03/M16/M24',
    },
    {
        item: 12,
        targetOrWorkload: 'Physical Mac pilot & 50-close teardown',
        reason: 'Owner Mac stays window-free (item 11); hosted macOS runner is a shared virtual GPU',
        waiver: 'Hosted macOS paired/teardown run stands for Nightly with VM caveat; recheck before M29',
    },
] as const satisfies readonly IM25Section18Item[];

export interface IM25PlannedStep {
    readonly id: string;
    readonly kind: TM25StepKind;
    readonly title: string;
    readonly workloads: readonly TM25WorkloadId[];
    readonly targets: readonly TM25TargetId[];
    readonly windowed: boolean;
    readonly runnableNow: boolean;
    readonly skipReason: string | null;
    readonly commandDisplay: string;
    readonly outputPath: string;
}

export interface IM25PlanOptions {
    readonly lane: TM25SweepLane;
    readonly mode: TM25SweepMode;
    readonly binaryPath: string;
    readonly outDir: string;
    readonly gitSha: string;
    readonly skipPaired: boolean;
    readonly skipCargo: boolean;
    readonly includeG09InDryRun: boolean;
    readonly installerDir: string | null;
}

export interface IM25CrossLaneCommands {
    readonly linuxFull: string;
    readonly windowsBatch: string;
    readonly macosHostedM10Paired: string;
    readonly macosHostedM24: string;
}

export interface IM25SweepPlan {
    readonly lane: TM25SweepLane;
    readonly mode: TM25SweepMode;
    readonly gitSha: string;
    readonly binaryPath: string;
    readonly outDir: string;
    readonly installerDir: string | null;
    readonly steps: readonly IM25PlannedStep[];
    readonly crossLaneCommands: IM25CrossLaneCommands;
}

export function detectSweepLane(platform: NodeJS.Platform = process.platform, cpuArch: string = process.arch): TM25SweepLane {
    if (platform === 'linux' && cpuArch === 'x64') {
        return 'linux-x64';
    }
    if (platform === 'win32' && cpuArch === 'x64') {
        return 'windows-x64';
    }
    if (platform === 'darwin' && cpuArch === 'arm64') {
        return 'macos-arm64';
    }
    throw new Error(`Unsupported M25 sweep host: ${platform}/${cpuArch}`);
}

export function buildCrossLaneCommands(gitSha: string): IM25CrossLaneCommands {
    return {
        linuxFull: 'bgk-visible-run -- pnpm diag:m25-sweep --mode full --lane linux-x64 --binary <PATH_TO_EVB_VIEWER_NEXT> --out <OUT_DIR>',
        windowsBatch:
            'pnpm diag:m25-sweep --mode full --lane windows-x64 --binary <PATH_TO_EVB_VIEWER_NEXT_EXE> --installer-dir <INSTALLERS_DIR> --out <OUT_DIR>',
        macosHostedM10Paired: `gh workflow run process-safety-platform.yml -f acceptance=gpui-m10 -f paired=true -f source_branch=main -f source_sha=${gitSha}`,
        macosHostedM24: `gh workflow run process-safety-platform.yml -f acceptance=gpui-m24 -f source_branch=main -f source_sha=${gitSha}`,
    };
}

export function buildM25SweepPlan(options: IM25PlanOptions): IM25SweepPlan {
    const isDryRun = options.mode === 'dry-run';
    const isMac = options.lane === 'macos-arm64';
    const isLinux = options.lane === 'linux-x64';
    const steps: IM25PlannedStep[] = [];

    const addStep = (step: IM25PlannedStep) => {
        steps.push(step);
    };

    // 1. Package metadata and version sanity (always windowless).
    addStep({
        id: 'native-version-check',
        kind: 'native-version-check',
        title: 'Binary --version and --build-info check',
        workloads: ['P14'],
        targets: ['G01'],
        windowed: false,
        runnableNow: true,
        skipReason: null,
        commandDisplay: `${options.binaryPath} --version && ${options.binaryPath} --build-info`,
        outputPath: join(options.outDir, 'checks', 'build-info.json'),
    });

    // 2. M01 harness core cases (P01, P02, P04, P05).
    if (isMac) {
        addStep({
            id: 'm01-paired',
            kind: 'm01-paired',
            title: 'M01 paired Electron vs native (5 warm runs + 1 warmup) via hosted macOS workflow',
            workloads: ['P01', 'P02', 'P04', 'P05'],
            targets: ['G08', 'G10'],
            windowed: true,
            runnableNow: false,
            skipReason:
                'Local macOS stays window-free (section 18 item 11); dispatch process-safety-platform.yml (acceptance=gpui-m10, paired=true)',
            commandDisplay: `gh workflow run process-safety-platform.yml -f acceptance=gpui-m10 -f paired=true -f source_branch=main -f source_sha=${options.gitSha}`,
            outputPath: join(options.outDir, 'm01-paired'),
        });
    } else if (!isDryRun && !options.skipPaired) {
        addStep({
            id: 'm01-paired',
            kind: 'm01-paired',
            title: `M01 paired Electron vs native (${options.lane}, 5 warm runs + 1 warmup)`,
            workloads: ['P01', 'P02', 'P04', 'P05'],
            targets: options.lane === 'windows-x64' ? ['G02', 'G08', 'G10'] : ['G08', 'G10'],
            windowed: true,
            runnableNow: true,
            skipReason: null,
            commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --paired --cases P01,P02,P04,P05 --out ${join(options.outDir, 'm01-paired')}`,
            outputPath: join(options.outDir, 'm01-paired'),
        });
    } else {
        addStep({
            id: 'm01-native-smoke',
            kind: 'm01-native',
            title: `M01 native single-run smoke (${options.lane}, 1 run, 0 warmup)`,
            workloads: ['P01', 'P02', 'P04', 'P05'],
            targets: options.lane === 'windows-x64' ? ['G02', 'G08'] : ['G08'],
            windowed: true,
            runnableNow: true,
            skipReason: null,
            commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --cases P01,P02,P04,P05 --runs 1 --warmup 0 --out ${join(options.outDir, 'm01-native-smoke')}`,
            outputPath: join(options.outDir, 'm01-native-smoke'),
        });
    }

    // 3. Linux software renderer fallback checks (P13 / G06, D27 indicative 1 run each).
    if (isLinux) {
        addStep({
            id: 'm01-lavapipe',
            kind: 'm01-native',
            title: 'Linux software Vulkan fallback (lavapipe, P02 + P05, 1 run)',
            workloads: ['P02', 'P05', 'P13'],
            targets: ['G06', 'G08'],
            windowed: true,
            runnableNow: !isDryRun,
            skipReason: isDryRun ? 'Deferred in dry-run mode (runs in --mode full)' : null,
            commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --renderer lavapipe --cases P02,P05 --runs 1 --warmup 0 --out ${join(options.outDir, 'm01-lavapipe')}`,
            outputPath: join(options.outDir, 'm01-lavapipe'),
        });
        addStep({
            id: 'm01-llvmpipe',
            kind: 'm01-native',
            title: 'Linux software GL fallback (llvmpipe, P02 + P05, 1 run)',
            workloads: ['P02', 'P05', 'P13'],
            targets: ['G06', 'G08'],
            windowed: true,
            runnableNow: !isDryRun,
            skipReason: isDryRun ? 'Deferred in dry-run mode (runs in --mode full)' : null,
            commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --renderer llvmpipe --cases P02,P05 --runs 1 --warmup 0 --out ${join(options.outDir, 'm01-llvmpipe')}`,
            outputPath: join(options.outDir, 'm01-llvmpipe'),
        });
    }

    // 4. G09 leak and second-window teardown checks.
    const runG09 = !isMac && (!isDryRun || options.includeG09InDryRun);
    const g09SkipReason = isMac
        ? 'Local macOS stays window-free; covered by hosted process-safety-platform.yml (acceptance=gpui-m10)'
        : runG09
          ? null
          : 'Deferred in dry-run mode (pass --with-g09 or --mode full)';
    addStep({
        id: 'g09-cycles',
        kind: 'm01-cycles',
        title: 'G09 ten open/jump/close cycles',
        workloads: ['P02'],
        targets: ['G09'],
        windowed: true,
        runnableNow: runG09,
        skipReason: g09SkipReason,
        commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --cycles --out ${join(options.outDir, 'g09')}`,
        outputPath: join(options.outDir, 'g09'),
    });
    addStep({
        id: 'g09-teardown',
        kind: 'm01-teardown',
        title: 'G09 empty second-window teardown (10 cycles)',
        workloads: ['P01'],
        targets: ['G09'],
        windowed: true,
        runnableNow: runG09,
        skipReason: g09SkipReason,
        commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --teardown --out ${join(options.outDir, 'g09')}`,
        outputPath: join(options.outDir, 'g09'),
    });
    addStep({
        id: 'g09-reader-teardown',
        kind: 'm01-reader-teardown',
        title: 'G09 dual-reader second-window teardown (10 cycles)',
        workloads: ['P02', 'P08'],
        targets: ['G09'],
        windowed: true,
        runnableNow: runG09,
        skipReason: g09SkipReason,
        commandDisplay: `pnpm diag:desktop-baseline --app evb-viewer-next --binary ${options.binaryPath} --reader-teardown --out ${join(options.outDir, 'g09')}`,
        outputPath: join(options.outDir, 'g09'),
    });

    // 5. Windowless native lifecycle & codec probes (safe on every lane including local macOS).
    addStep({
        id: 'native-view-check',
        kind: 'native-view-check',
        title: 'M04 --view-check (stale generation, kill during render, clean exit)',
        workloads: ['P02'],
        targets: ['G08', 'G09'],
        windowed: false,
        runnableNow: true,
        skipReason: null,
        commandDisplay: `${options.binaryPath} --view-check <P02_FIXTURE> ${join(options.outDir, 'checks', 'view-check.jsonl')}`,
        outputPath: join(options.outDir, 'checks', 'view-check.jsonl'),
    });
    addStep({
        id: 'native-djvu-check',
        kind: 'native-djvu-check',
        title: 'M06 --djvu-check (P05 + P06 oracle parity, indirect components, missing sibling)',
        workloads: ['P05', 'P06'],
        targets: ['G08', 'G09'],
        windowed: false,
        runnableNow: true,
        skipReason: null,
        commandDisplay: `${options.binaryPath} --djvu-check tests/fixtures ${join(options.outDir, 'checks', 'djvu-check.jsonl')}`,
        outputPath: join(options.outDir, 'checks', 'djvu-check.jsonl'),
    });
    addStep({
        id: 'native-job-check',
        kind: 'native-job-check',
        title: 'M19 --job-check (cancel, crash-resume checkpoint, shutdown clocks)',
        workloads: ['P10'],
        targets: ['G09'],
        windowed: false,
        runnableNow: true,
        skipReason: null,
        commandDisplay: `${options.binaryPath} --job-check <P02_FIXTURE> ${join(options.outDir, 'checks', 'job-check.jsonl')}`,
        outputPath: join(options.outDir, 'checks', 'job-check.jsonl'),
    });

    // 6. P03 high-zoom thin-stroke viewport control (windowed).
    addStep({
        id: 'native-p03-zoom',
        kind: 'native-p03-zoom',
        title: 'P03 high-zoom scanned spread rest control (100% -> 150% -> 210% -> fit)',
        workloads: ['P03'],
        targets: ['G08'],
        windowed: true,
        runnableNow: !isMac,
        skipReason: isMac ? 'Local macOS stays window-free; covered by hosted macOS reader lane' : null,
        commandDisplay: `${options.binaryPath} --log ${join(options.outDir, 'checks', 'p03-zoom.jsonl')} --script zoom:1.5,zoom:2.1,fit <P03_FIXTURE>`,
        outputPath: join(options.outDir, 'checks', 'p03-zoom.jsonl'),
    });

    // 7. P10 Linux cgroup v2 memory.high 3-tab wide pressure test.
    if (isLinux) {
        addStep({
            id: 'linux-cgroup-pressure',
            kind: 'linux-cgroup-pressure',
            title: isDryRun
                ? 'P10 Linux cgroup memory.high 3-tab 1900x1050 check (MemoryHigh=180M)'
                : 'P10 Linux cgroup memory.high 3-tab 1900x1050 suite (unconstrained, 180M, 80M, 80M+le2g)',
            workloads: ['P10'],
            targets: ['G08', 'G09'],
            windowed: true,
            runnableNow: true,
            skipReason: null,
            commandDisplay: `systemd-run --user --scope -p MemoryHigh=180M ${options.binaryPath} --size 1900x1050 --log <LOG> <3_TABS>`,
            outputPath: join(options.outDir, 'checks', 'p10-pressure.json'),
        });
    }

    // 8. P07E 65,535/65,536/65,537 byte prepared-page key boundary + interned live edit control.
    addStep({
        id: 'cargo-p07e-boundary',
        kind: 'cargo-p07e-boundary',
        title: 'P07E 65,535/65,536/65,537 byte key boundary and interned FreeText appearance test',
        workloads: ['P07E'],
        targets: ['G08'],
        windowed: false,
        runnableNow: !options.skipCargo,
        skipReason: options.skipCargo ? 'Skipped via --skip-cargo (binary-only host)' : null,
        commandDisplay:
            'cargo test --locked --manifest-path native/Cargo.toml -p evb-engine --test view the_prepared_page_key_boundary_and_interned_appearances',
        outputPath: join(options.outDir, 'checks', 'p07e-boundary.log'),
    });

    // 9. G01 Stable reference installer bytes (+ optional local native installer directory scan).
    addStep({
        id: 'm01-installers',
        kind: 'm01-installers',
        title: 'G01 Stable release installer baseline and optional native installer size check',
        workloads: ['P14'],
        targets: ['G01'],
        windowed: false,
        runnableNow: true,
        skipReason: null,
        commandDisplay: `pnpm diag:desktop-baseline --installers --out ${join(options.outDir, 'installers')}`,
        outputPath: join(options.outDir, 'installers', 'installers.json'),
    });

    return {
        lane: options.lane,
        mode: options.mode,
        gitSha: options.gitSha,
        binaryPath: options.binaryPath,
        outDir: options.outDir,
        installerDir: options.installerDir,
        steps,
        crossLaneCommands: buildCrossLaneCommands(options.gitSha),
    };
}

export interface IM25StepExecution {
    readonly id: string;
    readonly kind: TM25StepKind;
    readonly title: string;
    readonly status: TM25StepStatus;
    readonly durationMs: number;
    readonly outputPath: string;
    readonly summary: string;
    readonly error: string | null;
}

export interface IM25PairedMetricSummary {
    readonly key: string;
    readonly aMedian: number | null;
    readonly eMedian: number | null;
    readonly pairedRatio: number | null;
    readonly status: string;
}

export interface IM25GraphicsObservation {
    readonly backend: string | null;
    readonly adapter: string | null;
    readonly software: boolean | null;
}

export interface IM25PairedCaseSummary {
    readonly caseId: 'P01' | 'P02' | 'P04' | 'P05';
    readonly failureCount: number;
    readonly nativeGraphics?: readonly IM25GraphicsObservation[];
    readonly metrics: readonly IM25PairedMetricSummary[];
}

export interface IM25SingleCaseSummary {
    readonly caseId: 'P01' | 'P02' | 'P04' | 'P05';
    readonly runs: number;
    readonly failureCount: number;
    readonly pageMatchFailureCount: number;
    readonly nativeGraphics?: readonly IM25GraphicsObservation[];
    readonly metrics: Readonly<Record<string, number | null>>;
}

export function isConfirmedWindowsSoftwareRenderer(observation: IM25GraphicsObservation): boolean {
    return (
        observation.software === true &&
        typeof observation.adapter === 'string' &&
        /microsoft basic render driver|\bwarp\b/iu.test(observation.adapter)
    );
}

export function hasAppliedMemoryLimit(scenarios: readonly IM25PressureScenarioSummary[] | null): boolean {
    return Boolean(scenarios?.some((item) => item.memoryHigh !== null));
}

export interface IM25G09Summary {
    readonly cyclesInvestigate: boolean | null;
    readonly cyclesGrowthPercent: number | null;
    readonly cyclesRetainedCount: number | null;
    readonly teardownInvestigate: boolean | null;
    readonly teardownGrowthPercent: number | null;
    readonly readerTeardownInvestigate: boolean | null;
    readonly readerTeardownGrowthPercent: number | null;
    readonly readerTeardownRetainedCount: number | null;
}

export interface IM25InstallerSummary {
    readonly stableRelease: string | null;
    readonly stableWindowsX64Bytes: number | null;
    readonly nativeWindowsX64Bytes: number | null;
    readonly nativeMacosArm64Bytes: number | null;
    readonly nativeLinuxX64Bytes: number | null;
}

export interface IM25PressureScenarioSummary {
    readonly scenario: string;
    readonly memoryHigh: string | null;
    readonly zeroMissingRestMs: number | null;
    readonly visibilityProbeMs: number | null;
    readonly hiddenReleasedCount: number;
    readonly maxTrimMs: number | null;
    readonly cgroupHighEvents: number;
    readonly cgroupOomEvents: number;
    readonly stallsOrFailures: number;
}

export interface IM25EvaluationInput {
    readonly lane: TM25SweepLane;
    readonly mode: TM25SweepMode;
    readonly steps: readonly IM25StepExecution[];
    readonly pairedCases: readonly IM25PairedCaseSummary[] | null;
    readonly singleCases: readonly IM25SingleCaseSummary[] | null;
    readonly softwareCases: readonly IM25SingleCaseSummary[] | null;
    readonly g09: IM25G09Summary | null;
    readonly installers: IM25InstallerSummary | null;
    readonly pressureScenarios: readonly IM25PressureScenarioSummary[] | null;
}

export interface IM25TargetResult {
    readonly id: TM25TargetId;
    readonly rule: string;
    readonly status: TM25OutcomeStatus;
    readonly observed: string;
    readonly note: string;
}

export interface IM25WorkloadResult {
    readonly id: TM25WorkloadId;
    readonly summary: string;
    readonly status: TM25OutcomeStatus;
    readonly evidence: string;
}

export interface IM25SweepReport {
    readonly generatedAt: string;
    readonly lane: TM25SweepLane;
    readonly mode: TM25SweepMode;
    readonly gitSha: string;
    readonly binaryPath: string;
    readonly binarySha256: string | null;
    readonly enginePath: string | null;
    readonly engineSha256: string | null;
    readonly steps: readonly IM25StepExecution[];
    readonly workloads: readonly IM25WorkloadResult[];
    readonly targets: readonly IM25TargetResult[];
    readonly section18: readonly IM25Section18Item[];
    readonly crossLaneCommands: IM25CrossLaneCommands;
    readonly passed: boolean;
}

function findMetric(cases: readonly IM25PairedCaseSummary[] | null, caseId: 'P01' | 'P02' | 'P04' | 'P05', key: string) {
    return cases?.find((entry) => entry.caseId === caseId)?.metrics.find((metric) => metric.key === key) ?? null;
}

function findSingleMetric(cases: readonly IM25SingleCaseSummary[] | null, caseId: 'P01' | 'P02' | 'P04' | 'P05', key: string) {
    return cases?.find((entry) => entry.caseId === caseId)?.metrics[key] ?? null;
}

export function evaluateM25Targets(input: IM25EvaluationInput): IM25TargetResult[] {
    const stepById = new Map(input.steps.map((step) => [step.id, step]));

    return M25_TARGET_CATALOG.map((spec): IM25TargetResult => {
        const targetId: TM25TargetId = spec.id;
        switch (targetId) {
            case 'G01': {
                const bytes = input.installers?.nativeWindowsX64Bytes ?? null;
                const stableBytes = input.installers?.stableWindowsX64Bytes ?? null;
                if (bytes === null) {
                    const stableNote =
                        stableBytes !== null
                            ? `Stable ${input.installers?.stableRelease ?? ''} x64 = ${stableBytes.toLocaleString('en-US')} bytes; pass --installer-dir with M26 packages`
                            : 'Pass --installer-dir with M26 packages to evaluate G01';
                    return {
                        id: 'G01',
                        rule: spec.rule,
                        status: 'external-lane',
                        observed: 'Native Windows x64 installer not supplied',
                        note: stableNote,
                    };
                }
                const pass = bytes <= G01_WINDOWS_X64_INSTALLER_LIMIT_BYTES;
                const ratio = stableBytes && stableBytes > 0 ? ` (${(bytes / stableBytes).toFixed(3)}x Stable)` : '';
                return {
                    id: 'G01',
                    rule: spec.rule,
                    status: pass ? 'pass' : 'fail',
                    observed: `${bytes.toLocaleString('en-US')} bytes${ratio}`,
                    note: pass ? 'Within 50,000,000 decimal byte ceiling' : 'Exceeds 50,000,000 decimal byte ceiling',
                };
            }
            case 'G02': {
                if (input.lane !== 'windows-x64') {
                    const p01 =
                        findMetric(input.pairedCases, 'P01', 'settled45sMiB')?.eMedian ??
                        findSingleMetric(input.singleCases, 'P01', 'settled45sMiB');
                    return {
                        id: 'G02',
                        rule: spec.rule,
                        status: 'external-lane',
                        observed: p01 !== null ? `${input.lane} P01 idle = ${p01} MiB` : 'Requires windows-x64 lane',
                        note: 'G02 binds Windows blank idle private working set; run windows-x64 batch on bgk-win11',
                    };
                }
                const idleMiB =
                    findMetric(input.pairedCases, 'P01', 'settled45sMiB')?.eMedian ??
                    findSingleMetric(input.singleCases, 'P01', 'settled45sMiB');
                if (idleMiB === null) {
                    return {
                        id: 'G02',
                        rule: spec.rule,
                        status: 'unrun',
                        observed: 'Missing P01 settled45sMiB',
                        note: 'Run M01 P01 on windows-x64',
                    };
                }
                const pass = idleMiB <= G02_WINDOWS_BLANK_IDLE_LIMIT_MIB;
                return {
                    id: 'G02',
                    rule: spec.rule,
                    status: pass ? (input.mode === 'dry-run' ? 'dry-run-pass' : 'pass') : 'fail',
                    observed: `${idleMiB} MiB`,
                    note: pass ? 'Within <= 80 MiB limit' : 'Exceeds 80 MiB Windows blank idle limit',
                };
            }
            case 'G03': {
                const p02MiB =
                    findMetric(input.pairedCases, 'P02', 'settled45sMiB')?.eMedian ??
                    findSingleMetric(input.singleCases, 'P02', 'settled45sMiB');
                return {
                    id: 'G03',
                    rule: spec.rule,
                    status: 'section-18-hardware',
                    observed:
                        p02MiB !== null
                            ? `${input.lane} P02 settled = ${p02MiB} MiB (fleet host)`
                            : 'Requires constrained 2-4 GiB Win10 PC',
                    note: `Section 18 item 1: fleet host cannot certify constrained 2-4 GiB PC with Word coexistence (<= ${G03_CONSTRAINED_READING_LIMIT_MIB} MiB)`,
                };
            }
            case 'G04': {
                const p02Ms =
                    findMetric(input.pairedCases, 'P02', 'firstSignalMs')?.eMedian ??
                    findSingleMetric(input.singleCases, 'P02', 'firstSignalMs');
                return {
                    id: 'G04',
                    rule: spec.rule,
                    status: 'section-18-hardware',
                    observed: p02Ms !== null ? `${input.lane} warm P02 = ${p02Ms} ms` : 'Requires physical Windows 10 HDD',
                    note: `Section 18 item 1: OS-cold HDD launch (<= ${G04_WINDOWS_HDD_COLD_LIMIT_MS} ms) cannot be inferred from SSD/VM guests`,
                };
            }
            case 'G05': {
                return {
                    id: 'G05',
                    rule: spec.rule,
                    status: 'section-18-hardware',
                    observed: 'Requires physical 60 Hz display and old integrated Windows GPU',
                    note: 'Section 18 item 2: physical refresh pacing is hardware-gated',
                };
            }
            case 'G06': {
                const lava = stepById.get('m01-lavapipe');
                const llvm = stepById.get('m01-llvmpipe');
                if (input.lane === 'windows-x64') {
                    const pairedP02 = input.pairedCases?.find((c) => c.caseId === 'P02');
                    const singleP02 = input.singleCases?.find((c) => c.caseId === 'P02');
                    if (!pairedP02 && !singleP02) {
                        return {
                            id: 'G06',
                            rule: spec.rule,
                            status: 'unrun',
                            observed: 'P02 not run',
                            note: 'Windows G06 requires a P02 run confirmed on D3D11 WARP (Microsoft Basic Render Driver)',
                        };
                    }
                    const p02Fail =
                        (pairedP02?.failureCount ?? 0) + (singleP02?.failureCount ?? 0) + (singleP02?.pageMatchFailureCount ?? 0);
                    if (p02Fail > 0) {
                        return {
                            id: 'G06',
                            rule: spec.rule,
                            status: 'fail',
                            observed: `Windows P02 failures=${p02Fail}`,
                            note: 'Windows P02 software-fallback check reported failures',
                        };
                    }
                    const graphics = [...(pairedP02?.nativeGraphics ?? []), ...(singleP02?.nativeGraphics ?? [])];
                    if (graphics.length === 0) {
                        return {
                            id: 'G06',
                            rule: spec.rule,
                            status: 'unrun',
                            observed: 'P02 graphics adapter not recorded',
                            note: 'Cannot confirm D3D11 WARP software device without adapter telemetry',
                        };
                    }
                    if (!graphics.every(isConfirmedWindowsSoftwareRenderer)) {
                        const described = graphics
                            .map((entry) => `${entry.adapter ?? 'unknown'} (software=${String(entry.software)})`)
                            .join(', ');
                        return {
                            id: 'G06',
                            rule: spec.rule,
                            status: 'unrun',
                            observed: `Non-WARP adapter: ${described}`,
                            note: 'Windows P02 ran without a confirmed D3D11 WARP software device',
                        };
                    }
                    const described = graphics.map((entry) => `${entry.backend ?? 'd3d11'} ${entry.adapter ?? 'WARP'}`).join(', ');
                    return {
                        id: 'G06',
                        rule: spec.rule,
                        status: input.mode === 'dry-run' ? 'dry-run-pass' : 'pass',
                        observed: `${described} (software=true), failures=0`,
                        note: 'Confirmed Windows software fallback (WARP) with zero failures',
                    };
                }
                if (!lava && !llvm) {
                    return {
                        id: 'G06',
                        rule: spec.rule,
                        status: 'external-lane',
                        observed: 'Linux lavapipe/llvmpipe or Windows WARP lane required',
                        note: 'Run on linux-x64 (--mode full) or windows-x64',
                    };
                }
                const swSteps = [lava, llvm].filter((step) => step !== undefined);
                if (swSteps.some((step) => step.status === 'fail')) {
                    return {
                        id: 'G06',
                        rule: spec.rule,
                        status: 'fail',
                        observed: swSteps.map((step) => `${step.id}=${step.status}`).join(', '),
                        note: 'Software renderer fallback reported a failure',
                    };
                }
                if (swSteps.every((step) => step.status === 'pass')) {
                    const p02Ms = findSingleMetric(input.softwareCases, 'P02', 'firstSignalMs');
                    return {
                        id: 'G06',
                        rule: spec.rule,
                        status: 'pass',
                        observed: `lavapipe + llvmpipe passed${p02Ms !== null ? ` (P02=${p02Ms} ms)` : ''}`,
                        note: 'Software Vulkan and GL renderers completed with zero stalls',
                    };
                }
                return {
                    id: 'G06',
                    rule: spec.rule,
                    status: 'unrun',
                    observed: swSteps.map((step) => `${step.id}=${step.status}`).join(', '),
                    note: 'Deferred in dry-run; runs in --mode full on linux-x64',
                };
            }
            case 'G07': {
                return {
                    id: 'G07',
                    rule: spec.rule,
                    status: 'section-18-hardware',
                    observed: 'Requires verified 120 Hz physical hardware',
                    note: 'Section 18 item 2: exploratory only, never blocks old office PCs',
                };
            }
            case 'G08': {
                const g08StepIds = new Set([
                    'm01-paired',
                    'm01-native-smoke',
                    'm01-lavapipe',
                    'm01-llvmpipe',
                    'native-view-check',
                    'native-djvu-check',
                    'native-p03-zoom',
                    'linux-cgroup-pressure',
                    'cargo-p07e-boundary',
                ]);
                const g08Steps = input.steps.filter((step) => g08StepIds.has(step.id));
                const failedSteps = g08Steps.filter((step) => step.status === 'fail');
                const m01Failures =
                    (input.pairedCases?.reduce((sum, item) => sum + item.failureCount, 0) ?? 0) +
                    (input.singleCases?.reduce((sum, item) => sum + item.failureCount + item.pageMatchFailureCount, 0) ?? 0);
                const pressureStalls = input.pressureScenarios?.reduce((sum, item) => sum + item.stallsOrFailures, 0) ?? 0;
                if (failedSteps.length > 0 || m01Failures > 0 || pressureStalls > 0) {
                    return {
                        id: 'G08',
                        rule: spec.rule,
                        status: 'fail',
                        observed: `failedSteps=${failedSteps.length}, m01Failures=${m01Failures}, pressureStalls=${pressureStalls}`,
                        note: failedSteps.map((step) => step.id).join(', ') || 'See M01 or pressure failure logs',
                    };
                }
                const ranAny = g08Steps.some((step) => step.status === 'pass');
                return {
                    id: 'G08',
                    rule: spec.rule,
                    status: !ranAny ? 'unrun' : input.mode === 'dry-run' ? 'dry-run-pass' : 'pass',
                    observed: '0 page-match failures, 0 paint failures, 0 stalls',
                    note: 'All executed oracle, capture-match, high-zoom and pressure checks clean',
                };
            }
            case 'G09': {
                const pressureOoms = input.pressureScenarios?.reduce((sum, item) => sum + item.cgroupOomEvents, 0) ?? 0;
                const pressureStalls = input.pressureScenarios?.reduce((sum, item) => sum + item.stallsOrFailures, 0) ?? 0;
                if (pressureOoms > 0 || pressureStalls > 0) {
                    return {
                        id: 'G09',
                        rule: spec.rule,
                        status: 'fail',
                        observed: `cgroupOom=${pressureOoms}, stalls=${pressureStalls}`,
                        note: 'Memory-pressure run experienced OOM or stall',
                    };
                }
                const g09 = input.g09;
                const pressureApplied = hasAppliedMemoryLimit(input.pressureScenarios);
                if (!g09 || g09.cyclesInvestigate === null) {
                    const limitedCount = input.pressureScenarios?.filter((item) => item.memoryHigh !== null).length ?? 0;
                    const pressureNote = pressureApplied
                        ? `Pressure runs clean (${limitedCount} memory-limited scenarios, 0 OOM/stalls); run --with-g09 or --mode full for 10-cycle checks`
                        : input.pressureScenarios?.length
                          ? 'No cgroup memory limit applied; run --with-g09 or --mode full on a host with user systemd scopes'
                          : 'Deferred in dry-run; run --with-g09 or --mode full';
                    return {
                        id: 'G09',
                        rule: spec.rule,
                        status: pressureApplied ? 'dry-run-pass' : 'unrun',
                        observed: pressureApplied ? 'Pressure check 0 OOM / 0 stalls' : 'Cycles and memory-limited pressure not run',
                        note: pressureNote,
                    };
                }
                const investigate = Boolean(g09.cyclesInvestigate || g09.teardownInvestigate || g09.readerTeardownInvestigate);
                const details = [
                    `cycles=${g09.cyclesGrowthPercent?.toFixed(2) ?? 'n/a'}% (retained=${g09.cyclesRetainedCount ?? 'n/a'})`,
                    g09.teardownGrowthPercent !== null ? `teardown=${g09.teardownGrowthPercent.toFixed(2)}%` : null,
                    g09.readerTeardownGrowthPercent !== null
                        ? `reader-teardown=${g09.readerTeardownGrowthPercent.toFixed(2)}% (retained=${g09.readerTeardownRetainedCount ?? 0})`
                        : null,
                ]
                    .filter(Boolean)
                    .join(', ');
                return {
                    id: 'G09',
                    rule: spec.rule,
                    status: investigate ? 'investigate' : 'pass',
                    observed: details,
                    note: investigate
                        ? 'Exceeds 10% growth or retained leases; inspect raw G09 JSON'
                        : 'Zero retained leases and bounded growth',
                };
            }
            case 'G10': {
                if (!input.pairedCases) {
                    return {
                        id: 'G10',
                        rule: spec.rule,
                        status: input.mode === 'dry-run' ? 'unrun' : 'external-lane',
                        observed: 'Requires 5-run paired Electron vs native comparison',
                        note: 'Evaluated automatically in --mode full with paired M01 runs',
                    };
                }
                const signalRatio = findMetric(input.pairedCases, 'P02', 'firstSignalMs')?.pairedRatio ?? null;
                const idleRatio = findMetric(input.pairedCases, 'P01', 'settled45sMiB')?.pairedRatio ?? null;
                const peakRatio = findMetric(input.pairedCases, 'P02', 'busyPeakMiB')?.pairedRatio ?? null;
                const checks = [
                    { label: 'P02 signal', ratio: signalRatio, limit: G10_SIGNAL_RATIO_HYPOTHESIS },
                    { label: 'P01 idle', ratio: idleRatio, limit: G10_IDLE_RATIO_HYPOTHESIS },
                    { label: 'P02 peak', ratio: peakRatio, limit: G10_PEAK_RATIO_HYPOTHESIS },
                ];
                const observed = checks
                    .map(({ label, ratio, limit }) => `${label}=${ratio !== null ? `${ratio.toFixed(3)}x` : 'n/a'} (<= ${limit}x)`)
                    .join('; ');
                const anyIncomplete = checks.some(({ ratio }) => ratio === null);
                const allMet = checks.every(({ ratio, limit }) => ratio !== null && ratio <= limit);
                return {
                    id: 'G10',
                    rule: spec.rule,
                    status: anyIncomplete ? 'investigate' : allMet ? 'pass' : 'investigate',
                    observed,
                    note: allMet
                        ? 'All three stretch hypotheses met'
                        : 'Independent stretch hypotheses; review alongside absolute targets G01-G09',
                };
            }
            default:
                return assertNever(targetId);
        }
    });
}

export function evaluateM25Workloads(input: IM25EvaluationInput): IM25WorkloadResult[] {
    const stepById = new Map(input.steps.map((step) => [step.id, step]));

    return M25_WORKLOAD_CATALOG.map((spec): IM25WorkloadResult => {
        const linkedSteps = spec.automatedBySteps.map((id) => stepById.get(id)).filter((step) => step !== undefined);
        if (linkedSteps.length === 0) {
            return {
                id: spec.id,
                summary: spec.summary,
                status: 'stage-verified',
                evidence: spec.section18Note ? `${spec.stageClosure}; ${spec.section18Note}` : spec.stageClosure,
            };
        }
        if (linkedSteps.some((step) => step.status === 'fail')) {
            const failing = linkedSteps.filter((step) => step.status === 'fail').map((step) => step.id);
            return {
                id: spec.id,
                summary: spec.summary,
                status: 'fail',
                evidence: `Failed steps: ${failing.join(', ')}`,
            };
        }
        if (
            spec.id === 'P10' &&
            linkedSteps.some((step) => step.id === 'linux-cgroup-pressure') &&
            !hasAppliedMemoryLimit(input.pressureScenarios)
        ) {
            const jobCheck = linkedSteps.find((step) => step.id === 'native-job-check');
            const detail = jobCheck?.status === 'pass' ? ' (native-job-check passed)' : '';
            return {
                id: spec.id,
                summary: spec.summary,
                status: 'unrun',
                evidence: `not run: no cgroup memory limit applied${detail}`,
            };
        }
        const passed = linkedSteps.filter((step) => step.status === 'pass');
        if (passed.length === 0) {
            const status: TM25OutcomeStatus = input.lane === 'macos-arm64' ? 'external-lane' : 'unrun';
            return {
                id: spec.id,
                summary: spec.summary,
                status,
                evidence: linkedSteps.map((step) => `${step.id}: ${step.summary}`).join('; '),
            };
        }
        const partial = passed.length < linkedSteps.length || input.mode === 'dry-run';
        return {
            id: spec.id,
            summary: spec.summary,
            status: partial ? 'dry-run-pass' : 'pass',
            evidence: passed.map((step) => `${step.id} (${step.summary})`).join('; '),
        };
    });
}

export function formatM25SweepMarkdown(report: IM25SweepReport): string {
    const lines: string[] = [
        `# M25 Final Sweep Report (${report.mode} · ${report.lane})`,
        '',
        `- **Generated:** ${report.generatedAt}`,
        `- **Git SHA:** \`${report.gitSha}\``,
        `- **Binary:** \`${report.binaryPath}\` (SHA-256: \`${report.binarySha256 ?? 'n/a'}\`)`,
        `- **Pinned Engine:** \`${report.enginePath ?? 'n/a'}\` (SHA-256: \`${report.engineSha256 ?? 'n/a'}\`)`,
        `- **Overall:** ${report.passed ? 'PASS' : 'NEEDS ATTENTION'}`,
        '',
        '## Executed Steps',
        '',
        '| Step | Status | Duration | Summary | Artifact |',
        '|---|---|---:|---|---|',
    ];
    for (const step of report.steps) {
        const dur = step.status === 'pass' || step.status === 'fail' ? `${(step.durationMs / 1000).toFixed(1)} s` : '-';
        const note = step.error ? `${step.summary} (${step.error})` : step.summary;
        lines.push(`| \`${step.id}\` | ${step.status} | ${dur} | ${note} | \`${step.outputPath}\` |`);
    }

    lines.push('', '## Targets (G01–G10)', '', '| Target | Rule | Status | Observed | Note |', '|---|---|---|---|---|');
    for (const target of report.targets) {
        lines.push(`| **${target.id}** | ${target.rule} | \`${target.status}\` | ${target.observed} | ${target.note} |`);
    }

    lines.push('', '## Workloads (P01–P14, P07E)', '', '| Workload | Scope | Status | Evidence / Stage Closure |', '|---|---|---|---|');
    for (const workload of report.workloads) {
        lines.push(`| **${workload.id}** | ${workload.summary} | \`${workload.status}\` | ${workload.evidence} |`);
    }

    lines.push(
        '',
        '## Section 18 Hardware & Owner Gates (Never Silently Passed)',
        '',
        '| Item | Target / Workload | Reason | Nightly / M29 Policy |',
        '|---:|---|---|---|',
    );
    for (const item of report.section18) {
        lines.push(`| ${item.item} | ${item.targetOrWorkload} | ${item.reason} | ${item.waiver} |`);
    }

    lines.push(
        '',
        '## Cross-Lane Dispatch Commands (Complete M25 Close)',
        '',
        '```bash',
        '# 1. Linux x64 (BGK X11: paired 5x M01, lavapipe, llvmpipe, G09, teardown, cgroup pressure, checks)',
        report.crossLaneCommands.linuxFull,
        '',
        '# 2. Windows 11 x64 (bgk-win11: single batched D27 run + installer G01 check)',
        report.crossLaneCommands.windowsBatch,
        '',
        '# 3. macOS arm64 (hosted GitHub Actions only; owner Mac stays window-free)',
        report.crossLaneCommands.macosHostedM10Paired,
        report.crossLaneCommands.macosHostedM24,
        '```',
        '',
    );
    return lines.join('\n');
}
