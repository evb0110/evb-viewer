#!/usr/bin/env node
/**
 * Repo-wide gate for ignored Rust tests and excluded Cargo workspace manifests.
 *
 *   node scripts/ci/check-ignored-tests.mjs [--scope all|native|desktop]
 *
 * Pure Node with zero external or relative imports so sparse-checkout CI jobs
 * (`desktop_native`, `rust`, `unit`) can run it without `pnpm install`.
 *
 * Every `#[ignore]` test across `native/` and `desktop/` must be accounted for:
 *   1. Explicitly mapped to an automated CI lane (`LANE_IGNORED_TESTS`), OR
 *   2. Listed as a subprocess helper spawned by a parent test (`SUBPROCESS_FIXTURE_TESTS`), OR
 *   3. Listed in the short list of manual / hand-use tests (`MANUAL_IGNORED_TESTS`) with a reason, OR
 *   4. Tagged with `evb-engine` / `EVB_ENGINE` in `desktop/src/` or `desktop/tests/` (discovered by
 *      `desktop_engine_tests` via `scripts/ci/run-desktop-engine-tests.mjs`).
 *
 * Every crate in `native/Cargo.toml` or `desktop/Cargo.toml` `exclude = [...]` must also be
 * registered in `EXCLUDED_MANIFEST_REGISTRY`, and any `lane` crate is verified against `.github/workflows/ci.yml`.
 */
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

/** @typedef {'all' | 'native' | 'desktop'} TScope */
/** @typedef {{ file: string, line: number, fnName: string, attribute: string }} IIgnoredTest */
/** @typedef {{ kind: 'lane', workflow: string, jobId: string, needle: string, reason: string } | { kind: 'pending-pr', pr: number, reason: string } | { kind: 'no-tests', reason: string }} IExcludedManifestEntry */

/**
 * Ignored tests executed by a dedicated automated CI lane (keyed by `<repo-relative-file>::<fn>`).
 * @type {Readonly<Record<string, { readonly workflow: string, readonly jobId: string, readonly needle: string }>>}
 */
export const LANE_IGNORED_TESTS = Object.freeze({
    'native/scan-cleanup/src/bin/scan-cleanup-harness/main.rs::tracked_corpus_routes_reconciliation_and_leaf_resolution_are_dpi_identical':
        Object.freeze({
            workflow: '.github/workflows/ci-nightly.yml',
            jobId: 'nightly_scan_cleanup_heavy',
            needle: 'tracked_corpus_routes_reconciliation_and_leaf_resolution_are_dpi_identical',
        }),
});

/**
 * Ignored helper tests invoked as child processes by non-ignored parent tests in the same crate.
 * @type {Readonly<Record<string, string>>}
 */
export const SUBPROCESS_FIXTURE_TESTS = Object.freeze({
    // native/windows-job-launcher
    'native/windows-job-launcher/src/exchange_paths.rs::exchange_fixture': 'subprocess child spawned by exchanges_bare_sibling_names',
    'native/windows-job-launcher/src/posix.rs::subprocess_fixture': 'subprocess child spawned by isolated launcher and memory-limit tests',
    'native/windows-job-launcher/src/windows.rs::job_supervisor_fixture': 'subprocess child spawned by Windows job-object supervisor tests',
    'native/windows-job-launcher/src/windows.rs::job_exit_fixture': 'subprocess child spawned by Windows job-object exit tests',
    'native/windows-job-launcher/src/windows.rs::job_tree_fixture': 'subprocess child spawned by Windows job-object process-tree tests',
    'native/windows-job-launcher/src/windows.rs::job_leaf_fixture': 'subprocess child spawned by Windows job-object leaf-process tests',
    'native/windows-job-launcher/src/windows.rs::job_memory_fixture': 'subprocess child spawned by Windows job-object memory-limit tests',
    'native/windows-job-launcher/src/windows.rs::start_time_host_fixture': 'subprocess child spawned by Windows start-time identity tests',
    // desktop/src and desktop/tests
    'desktop/src/application/graphics.rs::crash_child': 'subprocess child spawned by the graphics driver crash test',
    'desktop/src/application/graphics.rs::no_drawing_child': 'subprocess child spawned by the graphics driver message test',
    'desktop/src/application/instance.rs::start_with_an_unusable_temporary_folder':
        'subprocess child spawned by the unusable temporary-folder startup test',
    'desktop/src/application/instance/predecessor.rs::waiting_viewer': 'subprocess child spawned by the live-owner predecessor test',
    'desktop/src/probe/teardown.rs::drill_child': 'subprocess child spawned by the graphics driver teardown drill',
    'desktop/tests/roundtrip/adapter.rs::adapter':
        'subprocess adapter launched by scripts/release/roundtrip/roundtrip.ts in desktop_native',
    // desktop/updater
    'desktop/updater/src/macos/successor.rs::stays_until_it_is_ended': 'subprocess child spawned by macOS successor handoff tests',
    'desktop/updater/tests/health_interruption.rs::child_startup': 'subprocess child spawned by updater health-interruption recovery tests',
    'desktop/updater/tests/windows_sys.rs::hold_image_briefly': 'subprocess child spawned by Windows updater image-lock tests',
});

/**
 * Short list of tests explicitly meant for manual / hand use, each with a reason.
 * @type {Readonly<Record<string, string>>}
 */
export const MANUAL_IGNORED_TESTS = Object.freeze({
    // native/
    'native/evb-djvu/vendor/djvu-iw44/src/encode/loss_diagnostics.rs::print_band_table':
        'manual diagnostic table dump for #320 (--ignored --nocapture)',
    'native/evb-djvu/vendor/djvu-jb2/src/encode/tests.rs::tiled_4096x4096_roundtrip':
        'slow 16 MP pixel-by-pixel verification run by hand (--ignored)',
    'native/jbig2-codec/tests/fixtures.rs::differential_reference_tools_accept_and_reproduce_every_fixture':
        'manual differential check requiring local Homebrew /opt/homebrew/bin/jbig2 and jbig2dec',
    'native/pdf-page-ops/src/tests/equalize_sizes.rs::page_marks_of_a_large_shared_dictionary':
        'manual timing measurement for large shared image dictionaries',
    'native/scan-cleanup/tests/suite/detect_document_consistency.rs::dump_cohort_sheets':
        'manual diagnostic that writes synthetic cohort sheets to disk for visual inspection',
    'native/scan-job/tests/scan.rs::changed_document_margins_reuse_real_detection_records_without_changing_output':
        'manual 16-case full margin matrix (the small regression runs in ordinary CI)',
    'native/scan-primitives/src/components.rs::benchmark_run_labeling_on_noisy_4000_by_3000_page':
        'manual benchmark comparing run-labeling implementations',
    // desktop/
    'desktop/src/assistant/chat/tests.rs::as5_spike_real_claude_cli': 'manual spike that talks to the live Claude CLI and network',
    'desktop/src/assistant/secrets/tests.rs::system_credential_service_round_trip':
        'manual check that writes to and reads from the host OS credential keychain',
    'desktop/src/ocr/models_tests.rs::pinned_models_download_from_evb_ocr_models':
        'manual network check that downloads every pinned OCR model from the release mirror',
    'desktop/src/ocr/models_tests.rs::ocr_p10_repair_real_pinned_model_and_recognize_generated_pdf':
        'manual repair probe requiring explicit EVB_OCR_REPAIR_ENGINE, EVB_OCR_REPAIR_MODEL, and EVB_OCR_REPAIR_INPUT paths',
    'desktop/src/search/tests.rs::worker_answers_windows_from_the_real_engine':
        'manual search probe printing window replies for an operator-supplied PDF',
    'desktop/src/search/tests.rs::probe_view_session_replies': 'manual view-session probe printing engine replies for a chosen file',
    'desktop/src/store/tests/foreign.rs::measure_a_large_save': 'manual save-time benchmark controlled by EVB_SAVE_BENCH_MB',
    'desktop/src/workspace/session/tests/recovery.rs::the_first_window_after_a_crash_with_a_large_file':
        'manual large-file crash-recovery timing measurement requiring 5 GB of free disk',
    'desktop/updater/tests/windows_sys.rs::authenticode_matches_only_the_exact_signer_common_name':
        'manual Windows Authenticode check requiring signed binary paths in EVB_TEST_SIGNED_EXE and EVB_TEST_SIGNED_CN',
    'desktop/vendor/gpui_platform_linux/src/linux/x11/clipboard.rs::large_selections_reach_another_program':
        'manual X11 clipboard test requiring a live X server in DISPLAY',
});

/**
 * Every crate listed in `exclude = [...]` of `native/Cargo.toml` or `desktop/Cargo.toml`.
 * @type {Readonly<Record<string, IExcludedManifestEntry>>}
 */
export const EXCLUDED_MANIFEST_REGISTRY = Object.freeze({
    'native/evb-djvu/vendor/djvu-iw44': Object.freeze({
        kind: 'lane',
        workflow: '.github/workflows/ci.yml',
        jobId: 'native_excluded_crates',
        needle: '--manifest-path native/evb-djvu/vendor/djvu-iw44/Cargo.toml',
        reason: 'patched DjVu IW44 wavelet codec unit tests run in afterMerge lane native_excluded_crates',
    }),
    'native/evb-djvu/vendor/djvu-jb2': Object.freeze({
        kind: 'lane',
        workflow: '.github/workflows/ci.yml',
        jobId: 'native_excluded_crates',
        needle: '--manifest-path native/evb-djvu/vendor/djvu-jb2/Cargo.toml',
        reason: 'patched DjVu JB2 bilevel codec unit tests run in afterMerge lane native_excluded_crates',
    }),
    'native/hayro-jpeg2000': Object.freeze({
        kind: 'lane',
        workflow: '.github/workflows/ci.yml',
        jobId: 'native_excluded_crates',
        needle: '--manifest-path native/hayro-jpeg2000/Cargo.toml',
        reason: 'patched JPEG 2000 decoder unit tests run in afterMerge lane native_excluded_crates',
    }),
    'native/evb-ocr-inference': Object.freeze({
        kind: 'pending-pr',
        pr: 3854,
        reason: 'standalone OCR inference tests wired in open draft #3854 (ci.yml, ci-nightly.yml, offload.yml)',
    }),
    'native/jpeg-decoder-compat': Object.freeze({
        kind: 'no-tests',
        reason: 'thin 2-line compatibility re-export wrapper over zune-jpeg with no unit tests of its own',
    }),
    'desktop/vendor/gpui_platform_linux': Object.freeze({
        kind: 'pending-pr',
        pr: 3491,
        reason: 'patched Linux GPUI crate tests wired in open draft #3491 (desktop_native)',
    }),
    'desktop/vendor/gpui_platform_macos': Object.freeze({
        kind: 'pending-pr',
        pr: 3491,
        reason: 'patched macOS GPUI crate tests wired in open draft #3491 (desktop_native)',
    }),
    'desktop/vendor/gpui_platform_windows': Object.freeze({
        kind: 'pending-pr',
        pr: 3491,
        reason: 'patched Windows GPUI crate tests wired in open draft #3491 (desktop_native)',
    }),
    'desktop/vendor/gpui_renderer_d3d11': Object.freeze({
        kind: 'pending-pr',
        pr: 3491,
        reason: 'patched D3D11 GPUI renderer tests wired in open draft #3491 (desktop_native)',
    }),
    'desktop/vendor/accesskit_atspi_common': Object.freeze({
        kind: 'pending-pr',
        pr: 3491,
        reason: 'patched Linux AccessKit AT-SPI crate (9 unit tests); tracked as a one-line addition to #3491 Linux patched-crate step',
    }),
});

const IGNORE_ATTR_PATTERN = /^\s*#\[ignore\b/u;
const FN_NAME_PATTERN = /\b(?:async\s+)?fn\s+([A-Za-z0-9_]+)/u;
const ENGINE_REASON_PATTERN = /\b(?:evb-engine|EVB_ENGINE)\b/u;
const TEST_ATTR_PATTERN = /^\s*#\[(?:[A-Za-z0-9_]+::)*test\b/mu;

/** @param {string} absDir @param {string} relPrefix @param {string[]} out */
function collectRustFiles(absDir, relPrefix, out) {
    if (!existsSync(absDir)) {
        return;
    }
    for (const entry of readdirSync(absDir, { withFileTypes: true })) {
        if (entry.isSymbolicLink()) {
            continue;
        }
        const rel = relPrefix ? `${relPrefix}/${entry.name}` : entry.name;
        if (entry.isDirectory()) {
            if (entry.name === 'target' || entry.name === 'fuzz' || entry.name === '.git' || entry.name === 'node_modules') {
                continue;
            }
            collectRustFiles(path.join(absDir, entry.name), rel, out);
        } else if (entry.isFile() && entry.name.endsWith('.rs')) {
            out.push(rel);
        }
    }
}

/** @param {string} repoRoot @param {readonly string[]} roots @returns {IIgnoredTest[]} */
export function scanIgnoredTests(repoRoot, roots) {
    /** @type {string[]} */
    const rustFiles = [];
    for (const root of roots) {
        collectRustFiles(path.join(repoRoot, root), root, rustFiles);
    }
    rustFiles.sort();

    /** @type {IIgnoredTest[]} */
    const found = [];
    for (const file of rustFiles) {
        const lines = readFileSync(path.join(repoRoot, file), 'utf8').split(/\r?\n/u);
        for (let index = 0; index < lines.length; index += 1) {
            const line = lines[index] ?? '';
            if (!IGNORE_ATTR_PATTERN.test(line)) {
                continue;
            }
            let fnName = '';
            for (let cursor = index + 1; cursor < Math.min(lines.length, index + 20); cursor += 1) {
                const match = FN_NAME_PATTERN.exec(lines[cursor] ?? '');
                if (match?.[1]) {
                    fnName = match[1];
                    break;
                }
            }
            found.push({
                file,
                line: index + 1,
                fnName: fnName || '<unknown>',
                attribute: line.trim(),
            });
        }
    }
    return found;
}

/**
 * Extracts `exclude = [...]` entries from a Cargo workspace manifest.
 * @param {string} tomlSource
 * @returns {string[]}
 */
export function parseCargoWorkspaceExcludes(tomlSource) {
    const workspaceSection = /\[workspace\]([\s\S]*?)(?:\n\[|$)/u.exec(tomlSource)?.[1];
    if (!workspaceSection) {
        return [];
    }
    const excludeMatch = /^\s*exclude\s*=\s*\[([\s\S]*?)\]/mu.exec(workspaceSection);
    if (!excludeMatch?.[1]) {
        return [];
    }
    return [...excludeMatch[1].matchAll(/"([^"]+)"/gu)].map((match) => match[1] ?? '').filter(Boolean);
}

/** @param {string} crateDir @returns {boolean} */
function crateHasUnitTests(crateDir) {
    /** @type {string[]} */
    const files = [];
    collectRustFiles(crateDir, '', files);
    return files.some((rel) => TEST_ATTR_PATTERN.test(readFileSync(path.join(crateDir, rel), 'utf8')));
}

/** @param {string} file @param {TScope} scope */
function inScope(file, scope) {
    if (scope === 'all') {
        return true;
    }
    return file.startsWith(`${scope}/`);
}

/**
 * @param {string} repoRoot
 * @param {{
 *   scope?: TScope,
 *   laneIgnoredTests?: Readonly<Record<string, { workflow: string, jobId: string, needle: string }>>,
 *   subprocessFixtures?: Readonly<Record<string, string>>,
 *   manualIgnoredTests?: Readonly<Record<string, string>>,
 *   excludedManifestRegistry?: Readonly<Record<string, IExcludedManifestEntry>>,
 *   verifyWorkflows?: boolean,
 * }} [options]
 */
export function auditIgnoredTests(repoRoot, options = {}) {
    const scope = options.scope ?? 'all';
    const laneIgnoredTests = options.laneIgnoredTests ?? LANE_IGNORED_TESTS;
    const subprocessFixtures = options.subprocessFixtures ?? SUBPROCESS_FIXTURE_TESTS;
    const manualIgnoredTests = options.manualIgnoredTests ?? MANUAL_IGNORED_TESTS;
    const excludedManifestRegistry = options.excludedManifestRegistry ?? EXCLUDED_MANIFEST_REGISTRY;
    const verifyWorkflows = options.verifyWorkflows ?? true;

    const roots = scope === 'all' ? ['native', 'desktop'] : [scope];
    const discovered = scanIgnoredTests(repoRoot, roots);
    const seenIds = new Set();
    /** @type {string[]} */
    const violations = [];
    const counts = {
        total: discovered.length,
        desktopEngineLane: 0,
        namedLane: 0,
        subprocessFixture: 0,
        manual: 0,
    };

    for (const item of discovered) {
        const id = `${item.file}::${item.fnName}`;
        seenIds.add(id);

        if (Object.hasOwn(laneIgnoredTests, id)) {
            counts.namedLane += 1;
            continue;
        }
        if (Object.hasOwn(subprocessFixtures, id)) {
            const reason = subprocessFixtures[id];
            if (!reason || reason.trim().length === 0) {
                violations.push(`Subprocess fixture ${id} must explain which parent test spawns it.`);
            }
            counts.subprocessFixture += 1;
            continue;
        }
        if (Object.hasOwn(manualIgnoredTests, id)) {
            const reason = manualIgnoredTests[id];
            if (!reason || reason.trim().length === 0) {
                violations.push(`Manual ignored test ${id} must state a non-empty reason.`);
            }
            counts.manual += 1;
            continue;
        }
        // Real-engine tests in evb-desktop are discovered automatically by desktop_engine_tests
        // (scripts/ci/run-desktop-engine-tests.mjs) when they declare their evb-engine dependency.
        const isDesktopBinaryFile = item.file.startsWith('desktop/src/') || item.file.startsWith('desktop/tests/');
        if (isDesktopBinaryFile && ENGINE_REASON_PATTERN.test(item.attribute)) {
            counts.desktopEngineLane += 1;
            continue;
        }

        violations.push(
            `Uncategorized #[ignore] test ${id} (${item.file}:${item.line}): ${item.attribute}. ` +
                'Name it in a CI lane or add it to MANUAL_IGNORED_TESTS / SUBPROCESS_FIXTURE_TESTS with a reason.',
        );
    }

    // Fail closed on stale entries so deleted or un-ignored tests do not rot in the registry.
    /** @type {readonly [string, Readonly<Record<string, unknown>>][]} */
    const registries = [
        ['LANE_IGNORED_TESTS', laneIgnoredTests],
        ['SUBPROCESS_FIXTURE_TESTS', subprocessFixtures],
        ['MANUAL_IGNORED_TESTS', manualIgnoredTests],
    ];
    for (const [label, table] of registries) {
        for (const id of Object.keys(table)) {
            const file = id.split('::')[0] ?? '';
            if (!inScope(file, scope)) {
                continue;
            }
            if (!seenIds.has(id)) {
                violations.push(`Stale ${label} entry ${id}: no matching #[ignore] test exists.`);
            }
        }
    }

    // Verify lane workflow references when the workflow file is checked out.
    if (verifyWorkflows) {
        for (const [id, spec] of Object.entries(laneIgnoredTests)) {
            const file = id.split('::')[0] ?? '';
            if (!inScope(file, scope)) {
                continue;
            }
            const wfPath = path.join(repoRoot, spec.workflow);
            if (!existsSync(wfPath)) {
                continue;
            }
            const wfText = readFileSync(wfPath, 'utf8');
            if (!wfText.includes(spec.jobId) || !wfText.includes(spec.needle)) {
                violations.push(`LANE_IGNORED_TESTS entry ${id} is not referenced in ${spec.workflow} (${spec.jobId}: ${spec.needle}).`);
            }
        }
    }

    // Verify every excluded Cargo workspace manifest is accounted for.
    /** @type {Set<string>} */
    const seenExcludes = new Set();
    for (const workspaceRoot of roots) {
        const manifestPath = path.join(repoRoot, workspaceRoot, 'Cargo.toml');
        if (!existsSync(manifestPath)) {
            continue;
        }
        const excludes = parseCargoWorkspaceExcludes(readFileSync(manifestPath, 'utf8'));
        for (const rel of excludes) {
            const fullKey = `${workspaceRoot}/${rel}`;
            seenExcludes.add(fullKey);
            const entry = excludedManifestRegistry[fullKey];
            if (!entry) {
                violations.push(
                    `Uncategorized excluded Cargo crate ${fullKey} in ${workspaceRoot}/Cargo.toml. ` +
                        'Wire it into a CI lane and register it in EXCLUDED_MANIFEST_REGISTRY.',
                );
                continue;
            }
            if (!entry.reason || entry.reason.trim().length === 0) {
                violations.push(`EXCLUDED_MANIFEST_REGISTRY entry ${fullKey} must state a non-empty reason.`);
            }
            if (entry.kind === 'no-tests' && crateHasUnitTests(path.join(repoRoot, fullKey))) {
                violations.push(`Excluded crate ${fullKey} is marked no-tests but contains #[test] functions; wire it into a CI lane.`);
            }
            if (verifyWorkflows && entry.kind === 'lane') {
                const wfPath = path.join(repoRoot, entry.workflow);
                if (existsSync(wfPath)) {
                    const wfText = readFileSync(wfPath, 'utf8');
                    if (!wfText.includes(entry.jobId) || !wfText.includes(entry.needle)) {
                        violations.push(
                            `Excluded crate ${fullKey} declares ${entry.workflow} (${entry.jobId}) with "${entry.needle}", which is missing.`,
                        );
                    }
                }
            }
        }
    }

    for (const fullKey of Object.keys(excludedManifestRegistry)) {
        if (!inScope(fullKey, scope)) {
            continue;
        }
        if (!seenExcludes.has(fullKey)) {
            violations.push(`Stale EXCLUDED_MANIFEST_REGISTRY entry ${fullKey}: no longer in workspace exclude list.`);
        }
    }

    return { counts, violations };
}

/** @param {readonly string[]} argv @returns {TScope} */
function parseScope(argv) {
    for (let index = 0; index < argv.length; index += 1) {
        if (argv[index] === '--scope') {
            const value = argv[index + 1];
            if (value === 'all' || value === 'native' || value === 'desktop') {
                return value;
            }
            throw new Error(`Invalid --scope value: ${value ?? '<missing>'} (expected all, native, or desktop).`);
        }
    }
    return 'all';
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
    const scope = parseScope(process.argv.slice(2));
    const { counts, violations } = auditIgnoredTests(repoRoot, { scope });
    if (violations.length > 0) {
        for (const violation of violations) {
            process.stderr.write(`ERROR: ${violation}\n`);
        }
        process.exitCode = 1;
    } else {
        process.stdout.write(
            `Ignored test & excluded manifest policy OK (scope=${scope}, total=${counts.total}, ` +
                `desktopEngine=${counts.desktopEngineLane}, namedLane=${counts.namedLane}, ` +
                `subprocess=${counts.subprocessFixture}, manual=${counts.manual}).\n`,
        );
    }
}
