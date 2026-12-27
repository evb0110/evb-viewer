#!/usr/bin/env node
/**
 * Single declarative source of truth for EVB Viewer CI lane policy (D45).
 *
 * Every job in `ci.yml`, `platform-breakpoint.yml`, and `ci-nightly.yml` is
 * declared here with its tier, triggering inputs, platform, and reason.
 * `classify-changed-areas.mjs`, `platform-breakpoint.yml`, `cut-next.mjs`,
 * and `release.yml` / `cut-release.yml` all read from this table.
 *
 * Pure erasable TypeScript with zero `node_modules` imports so sparse-checkout
 * CI jobs (`changed_areas`, `gates_ok`, `platform-breakpoint`, `release` gate)
 * can import and execute it directly on Node 24/26 without `pnpm install`.
 */
import { appendFileSync } from 'node:fs';
import { shellInputs } from '../../desktop-shell-inputs.ts';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export type TCiPolicyMode = 'desktop-focus' | 'full';
export type TCiTier = 'push' | 'breakpoint' | 'daily' | 'release';
export type TCiPlatform = 'linux-x64' | 'linux-arm64' | 'macos-arm64' | 'windows-x64' | 'windows-arm64';
export type TCiWorkflowFile = 'ci.yml' | 'platform-breakpoint.yml' | 'ci-nightly.yml';
export type TReleaseGateChannel = 'stable' | 'nightly-electron' | 'android' | 'nightly-next';

export interface ICiWorkflowJobRef {
    readonly file: TCiWorkflowFile;
    readonly jobId: string;
}

export interface IDesktopMatrixSpec {
    readonly os: string;
    readonly target: string;
    readonly mode: 'full' | 'check' | 'tests' | 'clippy';
    readonly label: string;
}

export interface ICiLaneDefinition {
    readonly id: string;
    readonly workflows: readonly ICiWorkflowJobRef[];
    readonly tier: Readonly<Record<TCiPolicyMode, TCiTier>>;
    readonly inputs: readonly string[];
    readonly platform: TCiPlatform;
    readonly reason: string;
    readonly matrix?: IDesktopMatrixSpec;
    /** Skipped on pull requests while merges are gated by the small set; every push to main runs it. */
    readonly afterMerge?: true;
}

/**
 * One-line policy switch for the EVB Viewer Next (GPUI) desktop parity programme (D45).
 *
 * - `'desktop-focus'`: a pull request runs the merge gate, which is the complete
 *   set for its changed paths without the `afterMerge` lanes (and only the Rust
 *   lanes for `native/**`). The `full-ci` label asks for the complete set.
 *   Pushes to `main` always run the complete set for every path changed since
 *   the last green push run.
 * - `'full'`: pull requests run the complete set as well.
 */
export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';

export const DOCS_INPUTS = ['docs/**', '**/*.md'] as const satisfies readonly string[];

export const DESKTOP_NATIVE_OWN_INPUTS = ['desktop/**'] as const satisfies readonly string[];

export const DESKTOP_NATIVE_EXTERNAL_INPUTS = [
    'build/shipped-names.nsh',
    'packages/contracts/text_markup_stroke.rs',
    'public/fonts/annotation/**',
    ...shellInputs,
    'packages/contracts/t3ModelManifest.json',
    'scripts/ci/desktop-test-shards.mjs',
    '.github/actions/setup-desktop-linux-libs/**',
    'scripts/win-system-dll-pattern.sh',
    'scripts/release/windows-pe-dependencies.mjs',
    'scripts/release/roundtrip/**',
    'tests/fixtures/release/roundtrip/**',
] as const satisfies readonly string[];

export const DESKTOP_NATIVE_INPUTS = [...DESKTOP_NATIVE_OWN_INPUTS, ...DESKTOP_NATIVE_EXTERNAL_INPUTS] as const satisfies readonly string[];

/** What desktop/scripts/package.test.mjs loads, the packages it checks, and the sources whose embedded files need notices. */
export const PACKAGING_SCRIPT_INPUTS = [
    'desktop/scripts/**',
    'desktop/assets/**',
    'desktop/src/**',
    'desktop/Cargo.toml',
    'desktop/updater/src/**',
    'public/fonts/annotation/**',
    'resources/third-party-notices/**',
    'build/**',
    'electron-builder.yml',
    'package.json',
    'pnpm-lock.yaml',
    'pnpm-workspace.yaml',
    'patches/**',
    'packages/contracts/**',
    'packages/i18n-app/**',
    'packages/i18n-core/**',
    'scripts/ci/**',
    'scripts/lib/**',
    'scripts/release/**',
    'scripts/win-system-dll-pattern.sh',
    '.github/workflows/ci.yml',
    '.github/actions/setup-ci-env/**',
] as const satisfies readonly string[];

export const NATIVE_RUST_INPUTS = [
    'native/**',
    '**/Cargo.*',
    '**/rust-toolchain*',
    '**/nextest.toml',
    '**/.cargo/**',
    'packages/contracts/**',
    'public/fonts/annotation/**',
    'tests/fixtures/fonts/liberation-sans/**',
    'tests/fixtures/electron/interop/**',
] as const satisfies readonly string[];

export const ANDROID_OWN_INPUTS = [
    'android/**',
    'capacitor.config.ts',
    'app/platform/android/**',
    'app/platform/androidPlatformApi.ts',
    'packages/contracts/android*.ts',
    'packages/contracts/webStorageSchema.ts',
    'scripts/android/**',
    'scripts/build-android-web.mjs',
    'scripts/lib/clientShellBundle.mjs',
    'tests/integration/android/**',
    '.github/actions/setup-android/**',
] as const satisfies readonly string[];

export const WEB_APP_OWN_INPUTS = [
    'app/**',
    'packages/**',
    'server/**',
    'public/**',
    'nuxt.config.ts',
    'tests/integration/browser/**',
] as const satisfies readonly string[];

export const ELECTRON_OWN_INPUTS = ['electron/**', 'electron-builder.yml', 'tests/e2e/electron/**'] as const satisfies readonly string[];

export const LANDING_OWN_INPUTS = [
    'landing/**',
    'packages/contracts/**',
    'packages/i18n-core/**',
    'packages/release-selection/**',
    'packages/usage-analytics/**',
    'tests/integration/browser/browserIntegrationChromium.ts',
    'tests/integration/browser/landingBrowserEntry.test.ts',
] as const satisfies readonly string[];

export const CI_LANES = [
    // --- ci.yml orchestration & policy ---
    {
        id: 'publication_policy',
        workflows: [{ file: 'ci.yml', jobId: 'publication_policy' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['**'],
        platform: 'linux-x64',
        reason: 'Rejects private paths, untracked fixtures, and publication policy regressions on every PR and push',
    },
    {
        id: 'changed_areas',
        workflows: [{ file: 'ci.yml', jobId: 'changed_areas' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['**'],
        platform: 'linux-x64',
        reason: 'Resolves changed files, caches, and active lanes from scripts/ci/lanes.ts',
    },
    {
        id: 'gates_ok',
        workflows: [{ file: 'ci.yml', jobId: 'gates_ok' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['**'],
        platform: 'linux-x64',
        reason: 'Single required exact-SHA CI verdict and receipt writer',
    },
    {
        id: 'notify_scheduled_failure',
        workflows: [{ file: 'ci.yml', jobId: 'notify_scheduled_failure' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Opens, updates, and auto-closes the public ci-daily-failure issue on scheduled daily full runs',
    },

    // --- EVB Viewer Next (GPUI desktop) push vs breakpoint lanes ---
    {
        id: 'desktop_native_linux_build',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_native_linux_build' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'linux-x64',
        reason: 'Compiles the Linux desktop test binaries once and emits the time-balanced shard manifest',
    },
    {
        id: 'desktop_native_linux_tests',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_native_linux_tests' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'linux-x64',
        reason: 'Four time-balanced parallel Linux test shards running every normal EVB Viewer Next test from the single build',
    },
    {
        id: 'desktop_native_linux_layout',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_native_linux_layout' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'linux-x64',
        reason: 'Parallel Linux lane running the full first-frame and page-area layout matrices from the single build',
    },
    {
        id: 'desktop_native_linux_roundtrip',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_native_linux_roundtrip' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'linux-x64',
        reason: 'Parallel Linux lane running all Electron/native round-trip recovery scenarios on the exact compiled test binary',
    },
    {
        id: 'desktop_native_linux_clippy',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_native' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'linux-x64',
        reason: 'Fast Linux rustfmt, clippy, and D09 dependency tree gate for EVB Viewer Next (runs in parallel with Tests)',
        matrix: {
            os: 'ubuntu-22.04',
            target: 'x86_64-unknown-linux-gnu',
            mode: 'clippy',
            label: 'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)',
        },
    },
    {
        id: 'desktop_native_windows_check',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_native' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'windows-x64',
        reason: 'Fast cached Windows cargo check on pull requests; main runs the full Windows lane instead',
        matrix: {
            os: 'windows-2025',
            target: 'x86_64-pc-windows-msvc',
            mode: 'check',
            label: 'Desktop Native Check (x86_64-pc-windows-msvc)',
        },
    },
    {
        id: 'desktop_native_macos',
        workflows: [
            { file: 'ci.yml', jobId: 'desktop_native' },
            { file: 'platform-breakpoint.yml', jobId: 'macos_desktop_native' },
        ],
        tier: { full: 'push', 'desktop-focus': 'breakpoint' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'macos-arm64',
        reason: 'macOS clippy and tests; after every merge and at breakpoints',
        matrix: {
            os: 'macos-15',
            target: 'aarch64-apple-darwin',
            mode: 'full',
            label: 'Desktop Native (aarch64-apple-darwin)',
        },
        afterMerge: true,
    },
    {
        id: 'desktop_native_windows',
        workflows: [
            { file: 'ci.yml', jobId: 'desktop_native' },
            { file: 'platform-breakpoint.yml', jobId: 'windows_desktop_native' },
        ],
        tier: { full: 'push', 'desktop-focus': 'breakpoint' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'windows-x64',
        reason: 'Windows clippy and tests; after every merge and at breakpoints',
        matrix: {
            os: 'windows-2025',
            target: 'x86_64-pc-windows-msvc',
            mode: 'full',
            label: 'Desktop Native (x86_64-pc-windows-msvc)',
        },
        afterMerge: true,
    },
    {
        id: 'desktop_native_windows_exe',
        workflows: [
            { file: 'ci.yml', jobId: 'desktop_native_windows_exe' },
            { file: 'platform-breakpoint.yml', jobId: 'windows_desktop_exe' },
        ],
        tier: { full: 'push', 'desktop-focus': 'breakpoint' },
        inputs: DESKTOP_NATIVE_INPUTS,
        platform: 'windows-x64',
        reason: 'Windows x64 Next executable (-O1 leaf) + DLL allowlist gate; after every merge and at breakpoints',
        afterMerge: true,
    },

    {
        id: 'desktop_engine_tests',
        workflows: [{ file: 'ci.yml', jobId: 'desktop_engine_tests' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: [...DESKTOP_NATIVE_INPUTS, 'native/**'],
        platform: 'linux-x64',
        reason: 'Page, combine and protected-file tests of EVB Viewer Next against the real evb-engine on Linux and Windows; after every merge',
        afterMerge: true,
    },
    {
        id: 'packaging_scripts',
        workflows: [{ file: 'ci.yml', jobId: 'packaging_scripts' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: PACKAGING_SCRIPT_INPUTS,
        platform: 'linux-x64',
        reason: 'Setup order, names, signing rules and update files of the desktop packages; on every main push',
    },

    // --- platform-breakpoint.yml orchestration & unsigned package dry-runs ---
    {
        id: 'breakpoint_select',
        workflows: [{ file: 'platform-breakpoint.yml', jobId: 'select' }],
        tier: { full: 'breakpoint', 'desktop-focus': 'breakpoint' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Skips scheduled daily breakpoints when main HEAD already passed, and emits breakpoint lanes from scripts/ci/lanes.ts',
    },
    {
        id: 'package_dry_run_linux',
        workflows: [{ file: 'platform-breakpoint.yml', jobId: 'linux_package_dry_run' }],
        tier: { full: 'breakpoint', 'desktop-focus': 'breakpoint' },
        inputs: ['desktop/scripts/package*.mjs', 'desktop/scripts/notices.mjs'],
        platform: 'linux-x64',
        reason: 'Unsigned Linux package.mjs checkBinaries, notices, and glibc <= 2.35 floor dry-run at breakpoints',
    },
    {
        id: 'package_dry_run_macos',
        workflows: [{ file: 'platform-breakpoint.yml', jobId: 'macos_desktop_native' }],
        tier: { full: 'breakpoint', 'desktop-focus': 'breakpoint' },
        inputs: ['desktop/scripts/package*.mjs', 'desktop/scripts/notices.mjs'],
        platform: 'macos-arm64',
        reason: 'Unsigned macOS package.mjs checkBinaries, bundle Info.plist, and notices dry-run at breakpoints',
    },
    {
        id: 'package_dry_run_windows',
        workflows: [{ file: 'platform-breakpoint.yml', jobId: 'windows_desktop_exe' }],
        tier: { full: 'breakpoint', 'desktop-focus': 'breakpoint' },
        inputs: [
            'desktop/scripts/package*.mjs',
            'desktop/scripts/windows-dll-policy.mjs',
            'scripts/win-system-dll-pattern.sh',
            'scripts/release/windows-pe-dependencies.mjs',
        ],
        platform: 'windows-x64',
        reason: 'Unsigned Windows package.mjs checkWindowsPayload, checkBinaries, and notices dry-run at breakpoints',
    },
    {
        id: 'breakpoint_ok',
        workflows: [{ file: 'platform-breakpoint.yml', jobId: 'breakpoint_ok' }],
        tier: { full: 'breakpoint', 'desktop-focus': 'breakpoint' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Aggregate verdict and public ci-breakpoint-failure issue sync for daily and pre-Nightly breakpoints',
    },

    // --- Shared native engine & JS/TS push gates ---
    {
        id: 'rust',
        workflows: [{ file: 'ci.yml', jobId: 'rust' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: NATIVE_RUST_INPUTS,
        platform: 'linux-x64',
        reason: 'Shared evb-engine Rust tests (transitive crate-scoped on PRs)',
    },
    {
        id: 'scan_cleanup_catastrophe',
        workflows: [{ file: 'ci.yml', jobId: 'scan_cleanup_catastrophe' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['native/scan-cleanup/**', 'native/scan-job/**'],
        platform: 'linux-x64',
        reason: 'OCR and tonal preservation catastrophe oracle when scan-cleanup Rust crates change',
    },
    {
        id: 'lint',
        workflows: [{ file: 'ci.yml', jobId: 'lint' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['**/*.ts', '**/*.mts', '**/*.mjs', '**/*.vue', '**/*.md', 'docs/**'],
        platform: 'linux-x64',
        reason: 'TypeScript/Vue/architecture lint (pure-Node markdown link check on docs-only diffs)',
    },
    {
        id: 'typecheck',
        workflows: [{ file: 'ci.yml', jobId: 'typecheck' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['**/*.ts', '**/*.mts', '**/*.vue', 'tsconfig*.json'],
        platform: 'linux-x64',
        reason: 'TypeScript and vue-tsc typecheck for touched JS/TS/Vue areas',
    },
    {
        id: 'unit_app',
        workflows: [{ file: 'ci.yml', jobId: 'unit_app' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['app/**', 'packages/**', 'tests/unit/app/**'],
        platform: 'linux-x64',
        reason: 'Unit tests for shared web/renderer packages and app modules',
    },
    {
        id: 'unit',
        workflows: [{ file: 'ci.yml', jobId: 'unit' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['electron/**', 'scripts/**', 'tests/unit/**'],
        platform: 'linux-x64',
        reason: 'Unit tests for Electron main code and repository/CI scripts',
    },
    {
        id: 'unit_wasm',
        workflows: [{ file: 'ci.yml', jobId: 'unit_wasm' }],
        tier: { full: 'push', 'desktop-focus': 'push' },
        inputs: ['app/**', 'electron/**', 'packages/**', 'scripts/**', 'tests/unit/**', 'tests/integration/wasm/**'],
        platform: 'linux-x64',
        reason: 'Tests that load the staged browser WASM (scripts/ci/staged-wasm-tests.mjs), split out so the other unit tests do not wait for it',
    },

    // --- Cross-product Web/Electron/Android lanes (own sources per push; daily + pre-Stable/Android under desktop-focus) ---
    {
        id: 'build_wasm',
        workflows: [{ file: 'ci.yml', jobId: 'build_wasm' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...WEB_APP_OWN_INPUTS, 'scripts/build-wasm-tool.mjs', 'scripts/wasm-artifacts.mjs'],
        platform: 'linux-x64',
        reason: 'Browser WASM build + SIMD oracle; per push on web/WASM inputs, daily full CI, and before Stable/Android releases',
    },
    {
        id: 'build_native_linux',
        workflows: [{ file: 'ci.yml', jobId: 'build_native_linux' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...ELECTRON_OWN_INPUTS, 'scripts/build-native-tool.mjs'],
        platform: 'linux-x64',
        reason: 'Staged Linux evb-engine for Electron E2E and native PDF save integration',
    },
    {
        id: 'strict_build',
        workflows: [{ file: 'ci.yml', jobId: 'strict_build' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...WEB_APP_OWN_INPUTS, ...ELECTRON_OWN_INPUTS],
        platform: 'linux-x64',
        reason: 'Renderer + Electron production bundle; on main pushes for app/Electron sources, daily full CI, and before Stable releases',
        afterMerge: true,
    },
    {
        id: 'native_pdf_integration',
        workflows: [{ file: 'ci.yml', jobId: 'native_pdf_integration' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...ELECTRON_OWN_INPUTS],
        platform: 'linux-x64',
        reason: 'Native PDF save round-trip integration; per push on Electron sources, daily full CI, and before Stable releases',
    },
    {
        id: 'windows_atomic_pdf_replacement',
        workflows: [{ file: 'ci.yml', jobId: 'windows_atomic_pdf_replacement' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: ['electron/utils/atomicReplace.ts', 'electron/file-access/**', 'native/windows-job-launcher/**'],
        platform: 'windows-x64',
        reason: 'Windows atomic PDF save replacement witness; on main pushes for Electron save code, daily full CI, and before Stable releases',
        afterMerge: true,
    },
    {
        id: 'browser_integration_esbuild',
        workflows: [{ file: 'ci.yml', jobId: 'browser_integration_esbuild' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...WEB_APP_OWN_INPUTS],
        platform: 'linux-x64',
        reason: 'Browser integration esbuild shards; on main pushes for web/renderer sources, daily full CI, and before Stable releases',
        afterMerge: true,
    },
    {
        id: 'browser_integration',
        workflows: [{ file: 'ci.yml', jobId: 'browser_integration' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...WEB_APP_OWN_INPUTS],
        platform: 'linux-x64',
        reason: 'Browser integration UI shards; on main pushes for web/renderer sources, daily full CI, and before Stable releases',
        afterMerge: true,
    },
    {
        id: 'scan_cleanup_oracles',
        workflows: [{ file: 'ci.yml', jobId: 'scan_cleanup_oracles' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: ['app/modules/scan-cleanup/**', 'packages/scan-cleanup/**', 'electron/features/scan-cleanup/**'],
        platform: 'linux-x64',
        reason: 'Scan cleanup PDF/OCR export oracles; on main pushes for scan-cleanup web/Electron sources, daily full CI, and before Stable releases',
        afterMerge: true,
    },
    {
        id: 'landing',
        workflows: [{ file: 'ci.yml', jobId: 'landing' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: LANDING_OWN_INPUTS,
        platform: 'linux-x64',
        reason: 'Landing site build and browser smoke; per push on landing sources and daily full CI',
    },
    {
        id: 'electron_e2e',
        workflows: [{ file: 'ci.yml', jobId: 'electron_e2e' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: [...WEB_APP_OWN_INPUTS, ...ELECTRON_OWN_INPUTS],
        platform: 'linux-x64',
        reason: 'Electron real-app E2E shards; on main pushes for app/Electron sources, daily full CI, and before Stable releases',
        afterMerge: true,
    },
    {
        id: 'android_build',
        workflows: [{ file: 'ci.yml', jobId: 'android_build' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: ANDROID_OWN_INPUTS,
        platform: 'linux-x64',
        reason: 'Android APK assembly, signing, and channel checks; on main pushes for android/**, daily full CI, and before Android releases',
        afterMerge: true,
    },
    {
        id: 'android_e2e',
        workflows: [{ file: 'ci.yml', jobId: 'android_e2e' }],
        tier: { full: 'push', 'desktop-focus': 'daily' },
        inputs: ANDROID_OWN_INPUTS,
        platform: 'linux-x64',
        reason: 'Android AOSP emulator smoke; on main pushes for android/**, daily full CI, and before Android releases',
        afterMerge: true,
    },

    // --- ci-nightly.yml daily scheduled verification & cache warming ---
    {
        id: 'nightly_browser_store_port',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_browser_store_port' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Firefox and WebKit browser store port compatibility suite',
    },
    {
        id: 'release_mirror_health',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'release_mirror_health' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Public release mirror integrity and availability watchdog',
    },
    {
        id: 'nightly_scan_cleanup_heavy',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_scan_cleanup_heavy' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Heavy scan-cleanup multi-page tonal and OCR regression suite',
    },
    {
        id: 'nightly_ocr_quality_subset',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_ocr_quality_subset' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Nightly OCR quality corpus trend tracking',
    },
    {
        id: 'nightly_rust_tests_arm64',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_rust_tests_arm64' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-arm64',
        reason: 'Linux ARM64 evb-engine Rust test coverage',
    },
    {
        id: 'nightly_rust_fuzz',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_rust_fuzz' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Native parser fuzz canaries',
    },
    {
        id: 'nightly_browser_wasm',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_browser_wasm' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Browser WASM producer for the nightly macOS build',
    },
    {
        id: 'electron_e2e_macos_build',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'electron_e2e_macos_build' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'macos-arm64',
        reason: 'macOS Electron bundle producer for nightly macOS E2E lanes',
    },
    {
        id: 'nightly_electron_e2e_macos',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_electron_e2e_macos' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'macos-arm64',
        reason: 'macOS Electron real-app E2E matrix',
    },
    {
        id: 'nightly_electron_e2e_search_match_scroll',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_electron_e2e_search_match_scroll' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Electron search-match scroll regression witness',
    },
    {
        id: 'nightly_electron_e2e_macos_extended',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_electron_e2e_macos_extended' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'macos-arm64',
        reason: 'macOS Electron large-PDF and visible-window extended suite',
    },
    {
        id: 'warm_windows_arm64_cache',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'warm_windows_arm64_cache' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'windows-arm64',
        reason: 'Keeps Windows ARM64 release Rust caches warm',
    },
    {
        id: 'check_ubuntu_dependency_caches',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'check_ubuntu_dependency_caches' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Detects stale Ubuntu apt archive caches before warming',
    },
    {
        id: 'warm_ubuntu_dependency_caches',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'warm_ubuntu_dependency_caches' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Refreshes Ubuntu apt package archive caches for CI runners',
    },
    {
        id: 'nightly_desktop_native_release',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'nightly_desktop_native_release' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Daily full thin-LTO release builds and D09/DLL checks across all desktop targets (including Linux ARM64 & Windows ARM64)',
    },
    {
        id: 'nightly_report',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'report' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Summarizes daily ci-nightly.yml health and fails loudly on any red nightly lane',
    },
    {
        id: 'landing_health_watchdog',
        workflows: [{ file: 'ci-nightly.yml', jobId: 'landing_health_watchdog' }],
        tier: { full: 'daily', 'desktop-focus': 'daily' },
        inputs: [],
        platform: 'linux-x64',
        reason: 'Checks public landing deployment availability',
    },
] as const satisfies readonly ICiLaneDefinition[];

const LANES_BY_ID = new Map<string, ICiLaneDefinition>(CI_LANES.map((lane) => [lane.id, lane]));

export function getLaneById(id: string): ICiLaneDefinition {
    const lane = LANES_BY_ID.get(id);
    if (!lane) {
        throw new Error(`Unknown CI lane id: ${id}`);
    }
    return lane;
}

export function getLaneTier(lane: ICiLaneDefinition, mode: TCiPolicyMode = CI_POLICY_MODE): TCiTier {
    return lane.tier[mode];
}

export function resolvePolicyMode(override?: string | boolean | null): TCiPolicyMode {
    if (override === true || override === 'true' || override === 'desktop-focus') {
        return 'desktop-focus';
    }
    if (override === false || override === 'false' || override === 'full') {
        return 'full';
    }
    return CI_POLICY_MODE;
}

export function isDesktopFocusMode(override?: string | boolean | null): boolean {
    return resolvePolicyMode(override) === 'desktop-focus';
}

const POLICY_MODE_PATTERN = /^\s*export\s+const\s+CI_POLICY_MODE(?:\s*:\s*TCiPolicyMode)?\s*=\s*['"](desktop-focus|full)['"]\s*;/mu;

export function parsePolicyModeFromSource(source: string): TCiPolicyMode | null {
    const match = POLICY_MODE_PATTERN.exec(source);
    if (!match) {
        return null;
    }
    return match[1] === 'desktop-focus' ? 'desktop-focus' : 'full';
}

/**
 * Returns every jobId declared in `CI_LANES` for a given workflow file.
 * Used by contract tests to assert zero drift between `scripts/ci/lanes.ts`
 * and `.github/workflows/{ci,platform-breakpoint,ci-nightly}.yml`.
 */
export function listDeclaredWorkflowJobIds(file: TCiWorkflowFile): string[] {
    const ids = new Set<string>();
    for (const lane of CI_LANES) {
        for (const ref of lane.workflows) {
            if (ref.file === file) {
                ids.add(ref.jobId);
            }
        }
    }
    return [...ids].sort();
}

/** ci.yml lanes that a pull request leaves to the push run on `main`. */
export function listAfterMergeLaneIds(): string[] {
    return CI_LANES.filter((lane: ICiLaneDefinition) => lane.afterMerge === true).map((lane) => lane.id);
}

/** The complete set runs the full Windows lane, which includes everything the pull request check compiles. */
export function selectDesktopMatrixLanes(desktopSelected: boolean, completeSet: boolean): IDesktopMatrixSpec[] {
    if (!desktopSelected) {
        return [];
    }
    return CI_LANES.flatMap((lane: ICiLaneDefinition) => {
        const runs = completeSet ? lane.id !== 'desktop_native_windows_check' : lane.afterMerge !== true;
        return lane.matrix && runs ? [{ ...lane.matrix }] : [];
    });
}

export function selectBreakpointLanes(mode: TCiPolicyMode = CI_POLICY_MODE): ICiLaneDefinition[] {
    return CI_LANES.filter(
        (lane) =>
            lane.workflows.some((ref) => ref.file === 'platform-breakpoint.yml') &&
            lane.id !== 'breakpoint_select' &&
            lane.id !== 'breakpoint_ok' &&
            (getLaneTier(lane, mode) === 'breakpoint' || lane.id.startsWith('package_dry_run_')),
    );
}

export function selectBreakpointJobs(mode: TCiPolicyMode = CI_POLICY_MODE): string[] {
    const jobIds = new Set<string>();
    for (const lane of selectBreakpointLanes(mode)) {
        for (const ref of lane.workflows) {
            if (ref.file === 'platform-breakpoint.yml') {
                jobIds.add(ref.jobId);
            }
        }
    }
    return [...jobIds].sort();
}

export function selectDailyDeferredCiLanes(mode: TCiPolicyMode = CI_POLICY_MODE): ICiLaneDefinition[] {
    return CI_LANES.filter(
        (lane) =>
            lane.workflows.some((ref) => ref.file === 'ci.yml') &&
            lane.id !== 'notify_scheduled_failure' &&
            getLaneTier(lane, mode) === 'daily',
    );
}

export function selectReleaseGateRequirements(
    channel: TReleaseGateChannel,
    mode: TCiPolicyMode = CI_POLICY_MODE,
): {
    readonly mode: TCiPolicyMode;
    readonly requireFullCi: boolean;
    readonly requirePlatformBreakpoint: boolean;
    readonly deferredLanes: readonly string[];
    readonly breakpointLanes: readonly string[];
} {
    const deferredDaily = selectDailyDeferredCiLanes(mode).map((lane) => lane.id);
    const breakpointLanes = selectBreakpointLanes(mode).map((lane) => lane.id);
    if (channel === 'nightly-next') {
        return {
            mode,
            requireFullCi: false,
            requirePlatformBreakpoint: breakpointLanes.length > 0,
            deferredLanes: [],
            breakpointLanes,
        };
    }
    return {
        mode,
        requireFullCi: deferredDaily.length > 0,
        requirePlatformBreakpoint: false,
        deferredLanes: deferredDaily,
        breakpointLanes: [],
    };
}

export interface ILaneSummaryEntry {
    readonly id: string;
    readonly platform: TCiPlatform;
    readonly tier: TCiTier;
    readonly why: string;
}

export function formatLaneSelectionSummary(options: {
    readonly title: string;
    readonly mode: TCiPolicyMode;
    readonly event: string;
    readonly running: readonly ILaneSummaryEntry[];
    readonly deferred: readonly ILaneSummaryEntry[];
}): string {
    const lines = [
        `## ${options.title}`,
        '',
        `- **Policy mode:** \`${options.mode}\` (single switch in \`scripts/ci/lanes.ts\`)`,
        `- **Event:** \`${options.event || 'unknown'}\``,
        '',
        `### Running now (${options.running.length})`,
        '',
    ];
    if (options.running.length === 0) {
        lines.push('_None._', '');
    } else {
        lines.push('| Lane | Platform | Why |', '|---|---|---|');
        for (const item of options.running) {
            lines.push(`| \`${item.id}\` | \`${item.platform}\` | ${item.why} |`);
        }
        lines.push('');
    }
    lines.push(`### Runs later (${options.deferred.length})`, '');
    if (options.deferred.length === 0) {
        lines.push('_None._', '');
    } else {
        lines.push('| Lane | Tier | Platform | Why |', '|---|---|---|---|');
        for (const item of options.deferred) {
            lines.push(`| \`${item.id}\` | \`${item.tier}\` | \`${item.platform}\` | ${item.why} |`);
        }
        lines.push('');
    }
    return `${lines.join('\n')}`;
}

export function buildCiRunLaneSummary(options: {
    readonly event: string;
    readonly mode: TCiPolicyMode;
    readonly selected: readonly string[];
    readonly completeSet: boolean;
    readonly packagingScripts: boolean;
}): string {
    const matrixLabels = new Set(
        selectDesktopMatrixLanes(options.selected.includes('desktop_native'), options.completeSet).map(({ label }) => label),
    );
    const runs = (lane: ICiLaneDefinition) => {
        if (lane.matrix) {
            return matrixLabels.has(lane.matrix.label);
        }
        if (
            lane.id === 'desktop_native_linux_build' ||
            lane.id === 'desktop_native_linux_tests' ||
            lane.id === 'desktop_native_linux_layout' ||
            lane.id === 'desktop_native_linux_roundtrip'
        ) {
            return options.selected.includes('desktop_native');
        }
        if (lane.id === 'desktop_native_windows_exe' || lane.id === 'desktop_engine_tests') {
            return options.completeSet && matrixLabels.size > 0;
        }
        if (lane.id === 'packaging_scripts') {
            return options.packagingScripts;
        }
        return options.selected.includes(lane.id === 'browser_integration_esbuild' ? 'browser_integration' : lane.id);
    };
    const ciLanes = CI_LANES.filter((lane: ICiLaneDefinition) => lane.workflows.some((ref) => ref.file === 'ci.yml'));
    const toEntry = (lane: ICiLaneDefinition): ILaneSummaryEntry => ({
        id: lane.id,
        platform: lane.platform,
        tier: getLaneTier(lane, options.mode),
        why: lane.reason,
    });
    return formatLaneSelectionSummary({
        title: options.completeSet ? 'CI Lane Selection (complete set)' : 'CI Lane Selection (merge gate)',
        mode: options.mode,
        event: options.event,
        running: ciLanes.filter(runs).map(toEntry),
        deferred: options.completeSet
            ? []
            : ciLanes
                  .filter((lane: ICiLaneDefinition) => lane.afterMerge === true)
                  .map((lane) => ({ ...toEntry(lane), tier: 'push' as const })),
    });
}

function runCli(argv = process.argv.slice(2)) {
    const outputFile = process.env.GITHUB_OUTPUT ?? '';
    const summaryFile = process.env.GITHUB_STEP_SUMMARY ?? '';
    if (argv.includes('--select-breakpoint')) {
        const modeArg = argv.find((arg) => arg.startsWith('--mode='))?.slice('--mode='.length);
        const mode = resolvePolicyMode(modeArg ?? null);
        const event = process.env.EVENT_NAME ?? 'workflow_dispatch';
        const lanes = selectBreakpointLanes(mode);
        const jobs = selectBreakpointJobs(mode);
        const payload = {
            mode,
            jobs,
            lanes: lanes.map((lane) => lane.id),
        };
        if (outputFile) {
            appendFileSync(outputFile, `mode=${mode}\njobs=${JSON.stringify(jobs)}\nlanes=${JSON.stringify(payload.lanes)}\n`);
        }
        const summary = formatLaneSelectionSummary({
            title: 'Platform Breakpoint Lane Selection',
            mode,
            event,
            running: lanes.map((lane) => ({
                id: lane.id,
                platform: lane.platform,
                tier: getLaneTier(lane, mode),
                why: lane.reason,
            })),
            deferred: selectDailyDeferredCiLanes(mode).map((lane) => ({
                id: lane.id,
                platform: lane.platform,
                tier: 'daily',
                why: lane.reason,
            })),
        });
        if (summaryFile) {
            appendFileSync(summaryFile, `${summary}\n`);
        }
        process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
        return;
    }

    const reqArg = argv.find((arg) => arg.startsWith('--release-requirements='));
    if (reqArg) {
        const channel = reqArg.slice('--release-requirements='.length);
        if (channel !== 'stable' && channel !== 'nightly-electron' && channel !== 'android' && channel !== 'nightly-next') {
            throw new Error(`Unknown release gate channel: ${channel}`);
        }
        const modeArg = argv.find((arg) => arg.startsWith('--mode='))?.slice('--mode='.length);
        const result = selectReleaseGateRequirements(channel, resolvePolicyMode(modeArg ?? null));
        process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
        return;
    }

    throw new Error('Usage: lanes.ts --select-breakpoint [--mode=desktop-focus|full] | --release-requirements=<channel>');
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    runCli();
}
