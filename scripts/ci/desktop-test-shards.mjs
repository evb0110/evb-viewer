#!/usr/bin/env node
/**
 * Compile-once discovery, time-balanced 4-way sharding, exact-SHA execution,
 * and fail-closed receipt verification for the Linux desktop CI test gate.
 *
 * Pure Node ESM with zero `node_modules` imports so sparse-checkout jobs
 * (`desktop_native_linux_*`, `gates_ok`) run it directly on Node 24/26.
 */
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

export const NORMAL_SHARD_IDS = Object.freeze(['shard-1', 'shard-2', 'shard-3', 'shard-4']);
export const LAYOUT_LANE_ID = 'layout';
export const ALL_TEST_LANE_IDS = Object.freeze([...NORMAL_SHARD_IDS, LAYOUT_LANE_ID]);
export const ROUNDTRIP_LANE_ID = 'roundtrip';

export const MAIN_PACKAGE_NAME = 'evb-desktop';
export const MAIN_TARGET_NAME = 'evb-viewer-next';
export const MAIN_BINARY_ID = `${MAIN_PACKAGE_NAME}:bin:${MAIN_TARGET_NAME}`;

/** Full exhaustive layout matrix tests routed to their own parallel lane. */
export const LAYOUT_MATRIX_TESTS = Object.freeze([
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one',
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area',
]);

/**
 * Long single-threaded tests that otherwise start alphabetically near the end
 * (`w...`) and leave 3 of 4 runner cores idle as a straggler tail. Launching
 * each concurrently at t=0 inside its assigned shard eliminates the tail while
 * keeping exact-once accounting unchanged.
 */
export const EARLY_START_TESTS = Object.freeze([
    'workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back',
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place',
]);

/** Tests that must run alone (`--test-threads=1`) with no concurrent tests in-process. */
export const SOLO_TESTS = Object.freeze([]);

/**
 * Measured Linux CI durations (ms) from recent desktop PR/main runs
 * (`52075059584`, `52071006226`). Used for Longest-Processing-Time (LPT)
 * bin-packing across the 4 normal shards so lanes balance by time, not count.
 */
export const MEASURED_WEIGHTS_MS = Object.freeze({
    // Per-test weights for the heaviest individual tests in evb-viewer-next
    'evb-desktop:bin:evb-viewer-next::workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back': 55_000,
    'evb-desktop:bin:evb-viewer-next::workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place': 50_000,
    'evb-desktop:bin:evb-viewer-next::workspace::window::first_frame::the_first_frame_after_representative_changes_is_the_settled_one': 12_000,
    'evb-desktop:bin:evb-viewer-next::workspace::window::first_frame::the_toolbar_knows_the_exact_page_area_at_a_breakpoint': 6_000,
    'evb-desktop:bin:evb-viewer-next::workspace::window::first_frame::the_page_area_leaves_out_the_border_of_a_drawn_frame': 5_500,
    'evb-desktop:bin:evb-viewer-next::workspace::window::focus_redraw::what_a_focus_listener_changes_is_drawn_at_once': 4_800,

    // Module/submodule weights in evb-viewer-next
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests': 45_200,
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests::recovery': 27_600,
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests::update_restart': 6_500,
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests::scan_results': 4_100,
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests::assistant_save': 2_900,
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests::quit_in_front': 2_400,
    'evb-desktop:bin:evb-viewer-next::workspace::session::tests::ahead': 2_300,
    'evb-desktop:bin:evb-viewer-next::store::installed::tests': 39_700,
    'evb-desktop:bin:evb-viewer-next::viewport::input::gesture_tests': 24_600,
    'evb-desktop:bin:evb-viewer-next::store::tests': 16_800,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::view': 16_500,
    'evb-desktop:bin:evb-viewer-next::viewport::editor::note': 12_600,
    'evb-desktop:bin:evb-viewer-next::viewport::editor::save_tests': 12_300,
    'evb-desktop:bin:evb-viewer-next::viewport::annotations_panel': 10_400,
    'evb-desktop:bin:evb-viewer-next::viewport::bookmarks': 10_000,
    'evb-desktop:bin:evb-viewer-next::viewport::tests': 9_300,
    'evb-desktop:bin:evb-viewer-next::viewport::scan::tests': 8_400,
    'evb-desktop:bin:evb-viewer-next::store::installed::next_tests': 8_000,
    'evb-desktop:bin:evb-viewer-next::viewport::comments': 7_000,
    'evb-desktop:bin:evb-viewer-next::workspace::window::first_frame': 6_900,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::settings_page': 6_400,
    'evb-desktop:bin:evb-viewer-next::store::reach': 6_000,
    'evb-desktop:bin:evb-viewer-next::viewport::find': 6_000,
    'evb-desktop:bin:evb-viewer-next::viewport::scan::foot_tests': 5_900,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::more_tools': 5_600,
    'evb-desktop:bin:evb-viewer-next::viewport::quiet': 5_300,
    'evb-desktop:bin:evb-viewer-next::pilot_edit::tests': 5_300,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::ocr': 5_200,
    'evb-desktop:bin:evb-viewer-next::viewport::input::pointer_tests': 5_100,
    'evb-desktop:bin:evb-viewer-next::workspace::document': 4_700,
    'evb-desktop:bin:evb-viewer-next::viewport::search_all': 4_500,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::optimize': 4_400,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::combine': 4_000,
    'evb-desktop:bin:evb-viewer-next::viewport::export': 4_000,
    'evb-desktop:bin:evb-viewer-next::viewport::review': 3_800,
    'evb-desktop:bin:evb-viewer-next::viewport::thumbnails': 3_500,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::stop_ocr': 3_500,
    'evb-desktop:bin:evb-viewer-next::viewport::tab': 3_100,
    'evb-desktop:bin:evb-viewer-next::output::publication': 3_100,
    'evb-desktop:bin:evb-viewer-next::shell::catalog': 2_700,
    'evb-desktop:bin:evb-viewer-next::viewport::controls::output': 2_600,
    'evb-desktop:bin:evb-viewer-next::viewport::agent': 2_600,
    'evb-desktop:bin:evb-viewer-next::shell::settings': 2_500,
    'evb-desktop:bin:evb-viewer-next::viewport::results': 2_300,

    // Non-main test binaries (assigned to shard-1 so only shard-1 downloads extras)
    'evb-desktop:lib:evb-desktop': 8_600,
    'evb-desktop:test:draw_svg': 1_900,
    'evb-desktop:test:startup': 200,
    'evb-pointer:lib:evb-pointer': 200,
    'evb-updater:lib:evb-updater': 5_900,
    'evb-updater:bin:evb-shipit': 200,
    'evb-updater:test:health': 200,
    'evb-updater:test:health_interruption': 200,
    'evb-updater:test:selector': 16_900,
    'evb-updater:test:windows_handoff': 200,
});

const DEFAULT_TEST_WEIGHT_MS = 120;
const THREE_LEVEL_PREFIXES = new Set([
    'workspace::session',
    'viewport::controls',
    'store::installed',
    'viewport::scan',
    'viewport::editor',
    'viewport::input',
    'workspace::window',
]);
const MAX_ARGV_BYTES = 512 * 1024;

/** @param {string} value */
export function sha256Text(value) {
    return createHash('sha256').update(value).digest('hex');
}

/** @param {string} filePath */
export function sha256File(filePath) {
    return createHash('sha256').update(readFileSync(filePath)).digest('hex');
}

/** @param {string} p */
function toPosix(p) {
    return p.replaceAll('\\', '/');
}

/** @param {string} packageName @param {string} targetKind @param {string} targetName */
export function makeBinaryId(packageName, targetKind, targetName) {
    return `${packageName}:${targetKind}:${targetName}`;
}

/**
 * Extracts package name from a Cargo `package_id` string (both legacy
 * `"evb-desktop 0.1.0 (...)"` and Cargo 1.77+ `"path+file:///...#evb-desktop@0.1.0"`).
 * @param {string} packageId
 * @returns {string}
 */
export function parseCargoPackageName(packageId) {
    if (typeof packageId !== 'string' || !packageId) {
        return '';
    }
    const hashIdx = packageId.indexOf('#');
    if (hashIdx !== -1) {
        const frag = packageId.slice(hashIdx + 1);
        const atIdx = frag.indexOf('@');
        if (atIdx !== -1) {
            return frag.slice(0, atIdx);
        }
        return frag;
    }
    return packageId.split(/\s+/u)[0] ?? '';
}

/**
 * Parses JSON lines emitted by `cargo test --no-run --message-format=json` and
 * `cargo build --examples --message-format=json`.
 * @param {string} jsonLines
 * @param {string} desktopDir
 * @returns {{
 *   testBinaries: Array<{id: string, packageName: string, targetName: string, targetKind: string, absPath: string, relPath: string}>,
 *   helperBinaries: Array<{id: string, packageName: string, targetName: string, targetKind: string, absPath: string, relPath: string}>,
 * }}
 */
export function parseCargoBuildJson(jsonLines, desktopDir) {
    const resolvedDesktop = path.resolve(desktopDir);
    /** @type {Map<string, {id: string, packageName: string, targetName: string, targetKind: string, absPath: string, relPath: string}>} */
    const testBinaries = new Map();
    /** @type {Map<string, {id: string, packageName: string, targetName: string, targetKind: string, absPath: string, relPath: string}>} */
    const helperBinaries = new Map();

    for (const rawLine of jsonLines.split(/\r?\n/u)) {
        const trimmed = rawLine.trim();
        if (!trimmed.startsWith('{')) {
            continue;
        }
        let msg;
        try {
            msg = JSON.parse(trimmed);
        } catch {
            continue;
        }
        if (msg?.reason !== 'compiler-artifact' || typeof msg.executable !== 'string' || !msg.executable) {
            continue;
        }
        const targetName = String(msg.target?.name ?? '');
        const targetKinds = Array.isArray(msg.target?.kind) ? msg.target.kind : [];
        const targetKind = String(targetKinds[0] ?? 'bin');
        const packageName = parseCargoPackageName(String(msg.package_id ?? '')) || targetName;
        const absPath = path.resolve(msg.executable);
        const relPath = toPosix(path.relative(resolvedDesktop, absPath));
        if (relPath.startsWith('..')) {
            throw new Error(`Compiled artifact outside desktop directory: ${absPath}`);
        }
        const id = makeBinaryId(packageName, targetKind, targetName);
        const record = { id, packageName, targetName, targetKind, absPath, relPath };
        if (msg.profile?.test === true) {
            testBinaries.set(id, record);
        } else if (targetKind === 'bin' || targetKind === 'example') {
            helperBinaries.set(id, record);
        }
    }

    return {
        testBinaries: [...testBinaries.values()].sort((a, b) => a.id.localeCompare(b.id)),
        helperBinaries: [...helperBinaries.values()].sort((a, b) => a.id.localeCompare(b.id)),
    };
}

/**
 * Parses `libtest --list --format terse` output into sorted test names.
 * @param {string} listing
 * @returns {string[]}
 */
export function parseTestList(listing) {
    /** @type {Set<string>} */
    const names = new Set();
    for (const rawLine of listing.split(/\r?\n/u)) {
        const line = rawLine.trim();
        if (line.endsWith(': test')) {
            names.add(line.slice(0, -': test'.length));
        }
    }
    return [...names].sort();
}

/**
 * Computes the grouping key used to bin-pack tests by measured time.
 * @param {string} binaryId
 * @param {string} testName
 * @returns {string}
 */
export function groupKeyForTest(binaryId, testName) {
    if (binaryId !== MAIN_BINARY_ID) {
        return binaryId;
    }
    const fullKey = `${binaryId}::${testName}`;
    if (Object.prototype.hasOwnProperty.call(MEASURED_WEIGHTS_MS, fullKey)) {
        return fullKey;
    }
    const parts = testName.split('::');
    if (parts.length <= 2) {
        return `${binaryId}::${parts[0] ?? 'root'}`;
    }
    const p2 = parts.slice(0, 2).join('::');
    if (p2 === 'workspace::session' && parts[2] === 'tests') {
        if (parts.length >= 5) {
            return `${binaryId}::${parts.slice(0, 4).join('::')}`;
        }
        // Split the 231 flat tests under workspace::session::tests into 4 deterministic
        // buckets so no single shard absorbs a 45s indivisible block.
        const bucket = createHash('sha256').update(testName).digest()[0] % 4;
        return `${binaryId}::workspace::session::tests#b${bucket}`;
    }
    if (THREE_LEVEL_PREFIXES.has(p2)) {
        return `${binaryId}::${parts.slice(0, Math.min(3, parts.length - 1)).join('::')}`;
    }
    return `${binaryId}::${p2}`;
}

/**
 * Estimates the execution weight (ms) for a group of tests.
 * @param {string} groupKey
 * @param {number} testCount
 * @returns {number}
 */
export function estimateGroupWeightMs(groupKey, testCount) {
    if (Object.prototype.hasOwnProperty.call(MEASURED_WEIGHTS_MS, groupKey)) {
        return MEASURED_WEIGHTS_MS[groupKey];
    }
    const bucketIdx = groupKey.indexOf('#b');
    if (bucketIdx !== -1) {
        const baseKey = groupKey.slice(0, bucketIdx);
        if (Object.prototype.hasOwnProperty.call(MEASURED_WEIGHTS_MS, baseKey)) {
            return Math.round(MEASURED_WEIGHTS_MS[baseKey] / 4);
        }
    }
    return Math.max(100, testCount * DEFAULT_TEST_WEIGHT_MS);
}

/** @param {string} binaryId @param {string} testName */
export function qualifiedTestId(binaryId, testName) {
    return `${binaryId}::${testName}`;
}

/**
 * Builds the deterministic, time-balanced test manifest for all 5 Linux lanes
 * (`shard-1`..`shard-4` + `layout`), enforcing exact-once accounting.
 *
 * Non-main test binaries (`evb_desktop` lib, `draw_svg`, `startup`, `evb-updater`,
 * `evb-pointer`) are pinned to `shard-1` with their measured weights counted
 * before bin-packing `evb_viewer_next`, so only `shard-1` needs to download
 * `desktop-test-extras-Linux` while all 4 shards finish at the same wall time.
 *
 * @param {{
 *   headSha: string,
 *   target: string,
 *   desktopCrates: readonly string[],
 *   testBinaries: ReadonlyArray<{id: string, packageName: string, targetName: string, targetKind: string, relPath: string, sha256: string}>,
 *   helperBinaries: ReadonlyArray<{id: string, packageName: string, targetName: string, targetKind: string, relPath: string, sha256: string}>,
 *   testsByBinary: Readonly<Record<string, readonly string[]>>,
 *   ignoredByBinary: Readonly<Record<string, readonly string[]>>,
 * }} input
 */
export function planDesktopTestManifest(input) {
    const mainBinary = input.testBinaries.find((bin) => bin.id === MAIN_BINARY_ID);
    if (!mainBinary) {
        throw new Error(`Missing main desktop test binary (${MAIN_BINARY_ID})`);
    }
    const mainRunnable = new Set(input.testsByBinary[MAIN_BINARY_ID] ?? []);
    const missingLayoutTests = LAYOUT_MATRIX_TESTS.filter((name) => !mainRunnable.has(name));
    if (missingLayoutTests.length > 0) {
        throw new Error(`Missing required layout matrix test(s) in ${MAIN_BINARY_ID}: ${missingLayoutTests.join(', ')}`);
    }

    const layoutTestSet = new Set(LAYOUT_MATRIX_TESTS);
    const earlyStartSet = new Set(EARLY_START_TESTS);

    /** @type {Record<string, {binaryId: string, groupKey: string, tests: string[], estimatedMs: number}>} */
    const normalGroups = {};
    /** @type {Array<{binaryId: string, tests: string[], estimatedMs: number}>} */
    const shard1PinnedExtras = [];
    /** @type {string[]} */
    const allRunnableTests = [];
    let totalIgnoredCount = 0;

    for (const bin of [...input.testBinaries].sort((a, b) => a.id.localeCompare(b.id))) {
        const runnable = [...new Set(input.testsByBinary[bin.id] ?? [])].sort();
        const ignored = [...new Set(input.ignoredByBinary[bin.id] ?? [])].sort();
        totalIgnoredCount += ignored.length;
        for (const testName of runnable) {
            allRunnableTests.push(qualifiedTestId(bin.id, testName));
        }
        if (runnable.length === 0) {
            continue;
        }
        if (bin.id !== MAIN_BINARY_ID) {
            shard1PinnedExtras.push({
                binaryId: bin.id,
                tests: runnable,
                estimatedMs: estimateGroupWeightMs(bin.id, runnable.length),
            });
            continue;
        }
        for (const testName of runnable) {
            if (layoutTestSet.has(testName)) {
                continue;
            }
            const groupKey = groupKeyForTest(bin.id, testName);
            if (!normalGroups[groupKey]) {
                normalGroups[groupKey] = { binaryId: bin.id, groupKey, tests: [], estimatedMs: 0 };
            }
            normalGroups[groupKey].tests.push(testName);
        }
    }

    const groupList = Object.values(normalGroups).map((group) => ({
        ...group,
        tests: group.tests.sort(),
        estimatedMs: estimateGroupWeightMs(group.groupKey, group.tests.length),
    }));

    // Longest-Processing-Time (LPT) bin-packing across shard-1..shard-4.
    // Separate early-start heavy tests first so they land on distinct shards.
    const shards = NORMAL_SHARD_IDS.map((laneId) => ({
        laneId,
        estimatedMs: 0,
        byBinary: /** @type {Map<string, string[]>} */ (new Map()),
        earlyStartCount: 0,
    }));

    for (const extra of shard1PinnedExtras) {
        shards[0].estimatedMs += extra.estimatedMs;
        shards[0].byBinary.set(extra.binaryId, [...extra.tests]);
    }

    const sortedGroups = [...groupList].sort((a, b) => {
        const aEarly = a.tests.length === 1 && earlyStartSet.has(a.tests[0]) ? 1 : 0;
        const bEarly = b.tests.length === 1 && earlyStartSet.has(b.tests[0]) ? 1 : 0;
        if (aEarly !== bEarly) {
            return bEarly - aEarly;
        }
        if (b.estimatedMs !== a.estimatedMs) {
            return b.estimatedMs - a.estimatedMs;
        }
        return a.groupKey.localeCompare(b.groupKey);
    });

    for (const group of sortedGroups) {
        const isEarly = group.tests.length === 1 && earlyStartSet.has(group.tests[0]);
        const targetShard = [...shards].sort((a, b) => {
            if (isEarly && a.earlyStartCount !== b.earlyStartCount) {
                return a.earlyStartCount - b.earlyStartCount;
            }
            if (a.estimatedMs !== b.estimatedMs) {
                return a.estimatedMs - b.estimatedMs;
            }
            return a.laneId.localeCompare(b.laneId);
        })[0];
        targetShard.estimatedMs += group.estimatedMs;
        if (isEarly) {
            targetShard.earlyStartCount += 1;
        }
        const existing = targetShard.byBinary.get(group.binaryId) ?? [];
        existing.push(...group.tests);
        targetShard.byBinary.set(group.binaryId, existing);
    }

    /** @type {Record<string, {estimatedMs: number, testCount: number, needsExtras: boolean, targets: Array<{binaryId: string, tests: string[]}>}>} */
    const lanes = {};
    for (const shard of shards) {
        const targets = [...shard.byBinary.entries()]
            .sort(([a], [b]) => a.localeCompare(b))
            .map(([binaryId, tests]) => ({ binaryId, tests: [...tests].sort() }));
        const testCount = targets.reduce((sum, entry) => sum + entry.tests.length, 0);
        if (testCount === 0) {
            throw new Error(`Planned desktop test lane ${shard.laneId} is empty`);
        }
        lanes[shard.laneId] = {
            estimatedMs: shard.estimatedMs,
            testCount,
            needsExtras: targets.some((entry) => entry.binaryId !== MAIN_BINARY_ID),
            targets,
        };
    }

    const layoutTests = [...LAYOUT_MATRIX_TESTS].sort();
    lanes[LAYOUT_LANE_ID] = {
        estimatedMs: 120_000,
        testCount: layoutTests.length,
        needsExtras: false,
        targets: [{ binaryId: MAIN_BINARY_ID, tests: layoutTests }],
    };

    allRunnableTests.sort();
    // Self-check exact-once partitioning before returning.
    /** @type {Set<string>} */
    const assigned = new Set();
    for (const laneId of ALL_TEST_LANE_IDS) {
        const lane = lanes[laneId];
        for (const target of lane.targets) {
            for (const name of target.tests) {
                const qid = qualifiedTestId(target.binaryId, name);
                if (assigned.has(qid)) {
                    throw new Error(`Duplicate test assignment in manifest: ${qid}`);
                }
                assigned.add(qid);
            }
        }
    }
    if (assigned.size !== allRunnableTests.length) {
        throw new Error(`Manifest test count mismatch: assigned ${assigned.size} != listed ${allRunnableTests.length}`);
    }

    const activeTestBinaryIds = new Set(ALL_TEST_LANE_IDS.flatMap((laneId) => lanes[laneId].targets.map((target) => target.binaryId)));
    const activeTestBinaries = input.testBinaries.filter((bin) => activeTestBinaryIds.has(bin.id)).sort((a, b) => a.id.localeCompare(b.id));
    const sortedHelpers = [...input.helperBinaries].sort((a, b) => a.id.localeCompare(b.id));

    const body = {
        schemaVersion: 1,
        headSha: input.headSha,
        target: input.target,
        desktopCrates: [...input.desktopCrates],
        mainBinaryId: MAIN_BINARY_ID,
        mainTestRelPath: mainBinary.relPath,
        mainTestSha256: mainBinary.sha256,
        testBinaries: activeTestBinaries,
        helperBinaries: sortedHelpers,
        hasExtras:
            activeTestBinaries.some((bin) => bin.id !== MAIN_BINARY_ID) ||
            sortedHelpers.some((bin) => bin.targetKind !== 'example' || bin.targetName !== 'fake-provider'),
        totalRunnableCount: allRunnableTests.length,
        totalIgnoredCount,
        allRunnableTests,
        lanes,
    };
    return {
        ...body,
        manifestSha256: sha256Text(JSON.stringify(body)),
    };
}

/**
 * Splits a list of test names into argv batches within `maxBytes`.
 * @param {readonly string[]} tests
 * @param {number} [maxBytes]
 * @returns {string[][]}
 */
export function chunkTestArgs(tests, maxBytes = MAX_ARGV_BYTES) {
    /** @type {string[][]} */
    const batches = [];
    /** @type {string[]} */
    let current = [];
    let currentBytes = 0;
    for (const name of tests) {
        const bytes = Buffer.byteLength(name, 'utf8') + 1;
        if (current.length > 0 && currentBytes + bytes > maxBytes) {
            batches.push(current);
            current = [];
            currentBytes = 0;
        }
        current.push(name);
        currentBytes += bytes;
    }
    if (current.length > 0) {
        batches.push(current);
    }
    return batches;
}

/**
 * Parses outer libtest output for a known expected test set.
 * Ignores child subprocess test lines outside `expectedTests` while failing on
 * any observed FAILED line or mismatched passed count.
 * @param {string} stdout
 * @param {readonly string[]} expectedTests
 * @returns {{passed: string[], failed: string[], ignored: string[], summaryPassed: number | null}}
 */
export function parseLibtestOutput(stdout, expectedTests) {
    const expectedSet = new Set(expectedTests);
    /** @type {Set<string>} */
    const passed = new Set();
    /** @type {Set<string>} */
    const failed = new Set();
    /** @type {Set<string>} */
    const ignored = new Set();
    /** @type {number | null} */
    let summaryPassed = null;

    for (const rawLine of stdout.split(/\r?\n/u)) {
        const line = rawLine.trim();
        const testMatch = /^test\s+(\S+)\s+\.\.\.\s+(ok|FAILED|ignored)\b/u.exec(line);
        if (testMatch) {
            const [, name, status] = testMatch;
            if (status === 'FAILED') {
                failed.add(name);
            } else if (expectedSet.has(name)) {
                if (status === 'ok') {
                    passed.add(name);
                } else if (status === 'ignored') {
                    ignored.add(name);
                }
            }
            continue;
        }
        const summaryMatch = /^test result:\s+(ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;/u.exec(line);
        if (summaryMatch) {
            const [, outcome, passedCountStr, failedCountStr] = summaryMatch;
            const passedCount = Number(passedCountStr);
            const failedCount = Number(failedCountStr);
            if (outcome === 'ok' && failedCount === 0 && passedCount === expectedTests.length) {
                summaryPassed = passedCount;
            }
        }
    }

    return {
        passed: [...passed].sort(),
        failed: [...failed].sort(),
        ignored: [...ignored].sort(),
        summaryPassed,
    };
}

/**
 * Runs a single libtest invocation asynchronously and streams its output.
 * @param {string} executable
 * @param {readonly string[]} tests
 * @param {{cwd: string, testThreads?: number, label: string}} options
 * @returns {Promise<{passed: string[], failed: string[], ignored: string[], durationMs: number}>}
 */
function runLibtestBatchAsync(executable, tests, options) {
    return new Promise((resolve, reject) => {
        const args = ['--exact', '--no-fail-fast'];
        if (options.testThreads && options.testThreads > 0) {
            args.push(`--test-threads=${options.testThreads}`);
        }
        args.push(...tests);
        const started = Date.now();
        const child = spawn(executable, args, {
            cwd: options.cwd,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        /** @type {string[]} */
        const stdoutChunks = [];
        child.stdout.on('data', (chunk) => {
            const text = chunk.toString('utf8');
            stdoutChunks.push(text);
            process.stdout.write(text);
        });
        child.stderr.on('data', (chunk) => {
            process.stderr.write(chunk);
        });
        child.on('error', (error) => {
            reject(new Error(`${options.label}: failed to launch ${executable}: ${error.message}`));
        });
        child.on('close', (code, signal) => {
            const durationMs = Date.now() - started;
            const stdout = stdoutChunks.join('');
            const parsed = parseLibtestOutput(stdout, tests);
            if (code !== 0 || signal) {
                reject(
                    new Error(
                        `${options.label} exited with ${signal ? `signal ${signal}` : `code ${code}`} ` +
                            `(passed ${parsed.passed.length}/${tests.length}, failed ${parsed.failed.length})`,
                    ),
                );
                return;
            }
            if (parsed.failed.length > 0) {
                reject(new Error(`${options.label} reported failed tests: ${parsed.failed.join(', ')}`));
                return;
            }
            if (parsed.ignored.length > 0) {
                reject(new Error(`${options.label} unexpectedly ignored runnable tests: ${parsed.ignored.join(', ')}`));
                return;
            }
            if (parsed.passed.length !== tests.length) {
                const missing = tests.filter((name) => !parsed.passed.includes(name));
                reject(
                    new Error(
                        `${options.label} missing ${missing.length} test pass(es) (${parsed.passed.length}/${tests.length}): ${missing.slice(0, 10).join(', ')}`,
                    ),
                );
                return;
            }
            if (parsed.summaryPassed !== tests.length) {
                reject(new Error(`${options.label} missing matching libtest summary line for ${tests.length} tests`));
                return;
            }
            resolve({
                passed: parsed.passed,
                failed: parsed.failed,
                ignored: parsed.ignored,
                durationMs,
            });
        });
    });
}

/**
 * Verifies every test lane receipt (and optionally the roundtrip receipt)
 * against the build manifest, failing closed on any missing, empty, doubled,
 * unexpected, or SHA-mismatched lane or test name.
 *
 * @param {{
 *   manifest: ReturnType<typeof planDesktopTestManifest>,
 *   laneReceipts: ReadonlyArray<{
 *     laneId: string,
 *     headSha: string,
 *     manifestSha256: string,
 *     mainTestSha256: string,
 *     passedTests: readonly string[],
 *     failedTests: readonly string[],
 *     durationSeconds?: number,
 *     timing?: Record<string, number>,
 *   }>,
 *   roundtripReceipt?: {
 *     laneId: string,
 *     headSha: string,
 *     manifestSha256: string,
 *     mainTestSha256: string,
 *     scenarioCount: number,
 *     failedCount: number,
 *     durationSeconds?: number,
 *     timing?: Record<string, number>,
 *   } | null,
 *   expectedHeadSha?: string,
 *   expectedMainSha256?: string,
 *   requireRoundtrip?: boolean,
 * }} input
 */
export function verifyDesktopReceipts(input) {
    const { manifest, laneReceipts, roundtripReceipt, expectedHeadSha, expectedMainSha256, requireRoundtrip = true } = input;
    if (!manifest || manifest.schemaVersion !== 1) {
        throw new Error('Invalid desktop test manifest');
    }
    const { manifestSha256: recordedHash, ...manifestBody } = manifest;
    const recomputedHash = sha256Text(JSON.stringify(manifestBody));
    if (recordedHash !== recomputedHash) {
        throw new Error(`Desktop test manifest digest mismatch: expected ${recomputedHash}, got ${recordedHash}`);
    }
    if (expectedHeadSha && manifest.headSha !== expectedHeadSha) {
        throw new Error(`Desktop test manifest head SHA mismatch: expected ${expectedHeadSha}, got ${manifest.headSha}`);
    }
    if (expectedMainSha256 && manifest.mainTestSha256 !== expectedMainSha256) {
        throw new Error(`Desktop test binary SHA mismatch: expected ${expectedMainSha256}, got ${manifest.mainTestSha256}`);
    }

    /** @type {Map<string, (typeof laneReceipts)[number]>} */
    const byLane = new Map();
    for (const receipt of laneReceipts) {
        if (byLane.has(receipt.laneId)) {
            throw new Error(`Duplicate desktop test lane receipt: ${receipt.laneId}`);
        }
        byLane.set(receipt.laneId, receipt);
    }

    for (const requiredLane of ALL_TEST_LANE_IDS) {
        if (!byLane.has(requiredLane)) {
            throw new Error(`Missing desktop test lane receipt: ${requiredLane}`);
        }
    }
    for (const laneId of byLane.keys()) {
        if (!ALL_TEST_LANE_IDS.includes(laneId)) {
            throw new Error(`Unexpected desktop test lane receipt: ${laneId}`);
        }
    }

    /** @type {Map<string, string>} */
    const seenTests = new Map();
    /** @type {string[]} */
    const duplicates = [];
    /** @type {Record<string, number>} */
    const perLaneCounts = {};

    for (const laneId of ALL_TEST_LANE_IDS) {
        const receipt = byLane.get(laneId);
        if (!receipt) {
            throw new Error(`Missing desktop test lane receipt: ${laneId}`);
        }
        if (receipt.headSha !== manifest.headSha) {
            throw new Error(`Lane ${laneId} head SHA mismatch: ${receipt.headSha} != ${manifest.headSha}`);
        }
        if (receipt.manifestSha256 !== manifest.manifestSha256) {
            throw new Error(`Lane ${laneId} manifest SHA mismatch: ${receipt.manifestSha256} != ${manifest.manifestSha256}`);
        }
        if (receipt.mainTestSha256 !== manifest.mainTestSha256) {
            throw new Error(`Lane ${laneId} test binary SHA mismatch: ${receipt.mainTestSha256} != ${manifest.mainTestSha256}`);
        }
        if (!Array.isArray(receipt.failedTests) || receipt.failedTests.length > 0) {
            throw new Error(`Lane ${laneId} reported failed tests: ${(receipt.failedTests ?? []).join(', ')}`);
        }
        if (!Array.isArray(receipt.passedTests) || receipt.passedTests.length === 0) {
            throw new Error(`Lane ${laneId} ran zero tests (empty lane)`);
        }
        const expectedLaneTests = (manifest.lanes[laneId]?.targets ?? [])
            .flatMap((target) => target.tests.map((name) => qualifiedTestId(target.binaryId, name)))
            .sort();
        const observedLaneTests = [...receipt.passedTests].sort();
        if (observedLaneTests.length !== expectedLaneTests.length) {
            throw new Error(
                `Lane ${laneId} passed count mismatch: observed ${observedLaneTests.length} != planned ${expectedLaneTests.length}`,
            );
        }
        for (let i = 0; i < expectedLaneTests.length; i += 1) {
            if (observedLaneTests[i] !== expectedLaneTests[i]) {
                throw new Error(`Lane ${laneId} test set mismatch at index ${i}: ${observedLaneTests[i]} != ${expectedLaneTests[i]}`);
            }
        }
        perLaneCounts[laneId] = observedLaneTests.length;
        for (const testId of observedLaneTests) {
            const priorLane = seenTests.get(testId);
            if (priorLane) {
                duplicates.push(`${testId} (${priorLane}, ${laneId})`);
            } else {
                seenTests.set(testId, laneId);
            }
        }
    }

    if (duplicates.length > 0) {
        throw new Error(`Doubled desktop tests across lanes: ${duplicates.slice(0, 10).join('; ')}`);
    }

    const expectedAll = new Set(manifest.allRunnableTests);
    const missing = manifest.allRunnableTests.filter((testId) => !seenTests.has(testId));
    const unexpected = [...seenTests.keys()].filter((testId) => !expectedAll.has(testId));
    if (missing.length > 0) {
        throw new Error(`Missing ${missing.length} desktop test(s) from receipts: ${missing.slice(0, 10).join(', ')}`);
    }
    if (unexpected.length > 0) {
        throw new Error(`Unexpected ${unexpected.length} desktop test(s) in receipts: ${unexpected.slice(0, 10).join(', ')}`);
    }

    if (requireRoundtrip) {
        if (!roundtripReceipt) {
            throw new Error('Missing desktop roundtrip receipt');
        }
        if (roundtripReceipt.laneId !== ROUNDTRIP_LANE_ID) {
            throw new Error(`Invalid roundtrip receipt laneId: ${roundtripReceipt.laneId}`);
        }
        if (roundtripReceipt.headSha !== manifest.headSha) {
            throw new Error(`Roundtrip head SHA mismatch: ${roundtripReceipt.headSha} != ${manifest.headSha}`);
        }
        if (roundtripReceipt.manifestSha256 !== manifest.manifestSha256) {
            throw new Error(`Roundtrip manifest SHA mismatch: ${roundtripReceipt.manifestSha256} != ${manifest.manifestSha256}`);
        }
        if (roundtripReceipt.mainTestSha256 !== manifest.mainTestSha256) {
            throw new Error(`Roundtrip test binary SHA mismatch: ${roundtripReceipt.mainTestSha256} != ${manifest.mainTestSha256}`);
        }
        if (!Number.isInteger(roundtripReceipt.scenarioCount) || roundtripReceipt.scenarioCount <= 0) {
            throw new Error(`Roundtrip ran zero scenarios: ${roundtripReceipt.scenarioCount}`);
        }
        if (roundtripReceipt.failedCount !== 0) {
            throw new Error(`Roundtrip reported ${roundtripReceipt.failedCount} failed scenario(s)`);
        }
    }

    return {
        totalRunnableCount: manifest.totalRunnableCount,
        totalIgnoredCount: manifest.totalIgnoredCount,
        uniquePassedCount: seenTests.size,
        mainTestSha256: manifest.mainTestSha256,
        perLaneCounts,
        roundtripScenarioCount: roundtripReceipt?.scenarioCount ?? 0,
    };
}

/** @param {string} source @param {string} destination */
function copyExecutable(source, destination) {
    mkdirSync(path.dirname(destination), { recursive: true });
    copyFileSync(source, destination);
    chmodSync(destination, 0o755);
}

/** @param {string} srcRoot @param {string} destRoot */
function copyTreeExecutables(srcRoot, destRoot) {
    if (!existsSync(srcRoot)) {
        return;
    }
    const walk = (dir) => {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
            const srcPath = path.join(dir, entry.name);
            const rel = path.relative(srcRoot, srcPath);
            const destPath = path.join(destRoot, rel);
            if (entry.isDirectory()) {
                walk(srcPath);
            } else if (entry.isFile()) {
                copyExecutable(srcPath, destPath);
            }
        }
    };
    walk(srcRoot);
}

/** @param {string[]} args */
function handleDiscover(args) {
    const { values } = parseArgs({
        args,
        options: {
            'desktop-dir': { type: 'string', default: 'desktop' },
            'build-json': { type: 'string', multiple: true },
            'head-sha': { type: 'string' },
            target: { type: 'string' },
            'desktop-crates': { type: 'string', default: '[]' },
            'manifest-out': { type: 'string' },
            'stage-dir': { type: 'string' },
            'github-output': { type: 'string' },
        },
    });
    if (!values['head-sha'] || !values.target || !values['manifest-out']) {
        throw new Error('--discover requires --head-sha, --target, and --manifest-out');
    }
    const desktopDir = path.resolve(values['desktop-dir']);
    const jsonLines = (values['build-json'] ?? []).map((file) => readFileSync(file, 'utf8')).join('\n');
    const { testBinaries, helperBinaries } = parseCargoBuildJson(jsonLines, desktopDir);

    /** @type {Record<string, string[]>} */
    const testsByBinary = {};
    /** @type {Record<string, string[]>} */
    const ignoredByBinary = {};

    const hashedTestBinaries = testBinaries.map((bin) => {
        const listAll = spawnSync(bin.absPath, ['--list', '--format', 'terse'], {
            cwd: desktopDir,
            encoding: 'utf8',
            maxBuffer: 64 * 1024 * 1024,
        });
        if (listAll.error || listAll.status !== 0) {
            throw new Error(`Failed to list tests in ${bin.id}: ${listAll.error?.message ?? listAll.stderr}`);
        }
        const listIgnored = spawnSync(bin.absPath, ['--ignored', '--list', '--format', 'terse'], {
            cwd: desktopDir,
            encoding: 'utf8',
            maxBuffer: 64 * 1024 * 1024,
        });
        if (listIgnored.error || listIgnored.status !== 0) {
            throw new Error(`Failed to list ignored tests in ${bin.id}: ${listIgnored.error?.message ?? listIgnored.stderr}`);
        }
        const allTests = parseTestList(listAll.stdout);
        const ignoredTests = parseTestList(listIgnored.stdout);
        const ignoredSet = new Set(ignoredTests);
        testsByBinary[bin.id] = allTests.filter((name) => !ignoredSet.has(name));
        ignoredByBinary[bin.id] = ignoredTests;
        return {
            id: bin.id,
            packageName: bin.packageName,
            targetName: bin.targetName,
            targetKind: bin.targetKind,
            relPath: bin.relPath,
            sha256: sha256File(bin.absPath),
        };
    });

    const hashedHelpers = helperBinaries.map((bin) => ({
        id: bin.id,
        packageName: bin.packageName,
        targetName: bin.targetName,
        targetKind: bin.targetKind,
        relPath: bin.relPath,
        sha256: sha256File(bin.absPath),
    }));

    const desktopCrates = JSON.parse(values['desktop-crates'] || '[]');
    const manifest = planDesktopTestManifest({
        headSha: values['head-sha'],
        target: values.target,
        desktopCrates,
        testBinaries: hashedTestBinaries,
        helperBinaries: hashedHelpers,
        testsByBinary,
        ignoredByBinary,
    });

    const manifestOut = path.resolve(values['manifest-out']);
    mkdirSync(path.dirname(manifestOut), { recursive: true });
    writeFileSync(manifestOut, `${JSON.stringify(manifest, null, 2)}\n`);

    if (values['stage-dir']) {
        const stageDir = path.resolve(values['stage-dir']);
        const mainSrc = path.join(desktopDir, manifest.mainTestRelPath);
        copyExecutable(mainSrc, path.join(stageDir, 'program', 'desktop-tests'));
        mkdirSync(path.join(stageDir, 'manifest'), { recursive: true });
        copyFileSync(manifestOut, path.join(stageDir, 'manifest', 'manifest.json'));

        const fakeProvider = manifest.helperBinaries.find((bin) => bin.targetKind === 'example' && bin.targetName === 'fake-provider');
        if (!fakeProvider) {
            throw new Error('Missing compiled fake-provider example binary');
        }
        copyExecutable(path.join(desktopDir, fakeProvider.relPath), path.join(stageDir, 'fake-provider', fakeProvider.relPath));

        for (const bin of manifest.testBinaries) {
            if (bin.id === MAIN_BINARY_ID) {
                continue;
            }
            copyExecutable(path.join(desktopDir, bin.relPath), path.join(stageDir, 'extras', bin.relPath));
        }
        for (const helper of manifest.helperBinaries) {
            if (helper.targetKind === 'example' && helper.targetName === 'fake-provider') {
                continue;
            }
            copyExecutable(path.join(desktopDir, helper.relPath), path.join(stageDir, 'extras', helper.relPath));
        }
    }

    if (values['github-output']) {
        appendFileSync(
            values['github-output'],
            [
                `test_binary_sha256=${manifest.mainTestSha256}`,
                `manifest_sha256=${manifest.manifestSha256}`,
                `has_extras=${manifest.hasExtras ? 'true' : 'false'}`,
                `total_runnable=${manifest.totalRunnableCount}`,
                `total_ignored=${manifest.totalIgnoredCount}`,
            ].join('\n') + '\n',
        );
    }

    process.stdout.write(
        `Discovered ${manifest.totalRunnableCount} runnable tests (${manifest.totalIgnoredCount} ignored) across ${manifest.testBinaries.length} binaries; main sha256=${manifest.mainTestSha256.slice(0, 12)}\n`,
    );
    for (const laneId of ALL_TEST_LANE_IDS) {
        const lane = manifest.lanes[laneId];
        process.stdout.write(`  ${laneId}: ${lane.testCount} tests, est ${(lane.estimatedMs / 1000).toFixed(1)}s\n`);
    }
}

/** @param {string[]} args */
async function handleRunLane(args) {
    const { values } = parseArgs({
        args,
        options: {
            lane: { type: 'string' },
            manifest: { type: 'string' },
            'desktop-dir': { type: 'string', default: 'desktop' },
            'program-file': { type: 'string' },
            'fake-provider-dir': { type: 'string' },
            'extras-dir': { type: 'string' },
            'expected-main-sha256': { type: 'string' },
            'receipt-out': { type: 'string' },
            'setup-seconds': { type: 'string', default: '0' },
            'download-seconds': { type: 'string', default: '0' },
            'compile-seconds': { type: 'string', default: '0' },
        },
    });
    if (!values.lane || !values.manifest || !values['receipt-out']) {
        throw new Error('--run-lane requires --lane, --manifest, and --receipt-out');
    }
    const desktopDir = path.resolve(values['desktop-dir']);
    const manifest = JSON.parse(readFileSync(path.resolve(values.manifest), 'utf8'));
    const lane = manifest.lanes?.[values.lane];
    if (!lane) {
        throw new Error(`Unknown desktop test lane in manifest: ${values.lane}`);
    }
    if (values['expected-main-sha256'] && manifest.mainTestSha256 !== values['expected-main-sha256']) {
        throw new Error(`Manifest main test SHA mismatch: ${manifest.mainTestSha256} != ${values['expected-main-sha256']}`);
    }

    // Restore downloaded artifacts into their compile-time relative paths so
    // CARGO_BIN_EXE_* and examples/fake-provider resolve identically to cargo test.
    if (values['program-file']) {
        copyExecutable(path.resolve(values['program-file']), path.join(desktopDir, manifest.mainTestRelPath));
    }
    if (values['fake-provider-dir']) {
        copyTreeExecutables(path.resolve(values['fake-provider-dir']), desktopDir);
    }
    if (values['extras-dir']) {
        copyTreeExecutables(path.resolve(values['extras-dir']), desktopDir);
    }

    const binaryById = new Map(manifest.testBinaries.map((bin) => [bin.id, bin]));
    const mainAbsPath = path.join(desktopDir, manifest.mainTestRelPath);
    const actualMainSha = sha256File(mainAbsPath);
    if (actualMainSha !== manifest.mainTestSha256) {
        throw new Error(`Restored main test binary SHA mismatch: ${actualMainSha} != ${manifest.mainTestSha256}`);
    }

    for (const target of lane.targets) {
        const bin = binaryById.get(target.binaryId);
        if (!bin) {
            throw new Error(`Binary ${target.binaryId} missing from manifest`);
        }
        const absPath = path.join(desktopDir, bin.relPath);
        if (!existsSync(absPath)) {
            throw new Error(`Missing restored test binary for ${target.binaryId}: ${absPath}`);
        }
        const actualSha = sha256File(absPath);
        if (actualSha !== bin.sha256) {
            throw new Error(`SHA mismatch for ${target.binaryId}: ${actualSha} != ${bin.sha256}`);
        }
        chmodSync(absPath, 0o755);
    }
    const requireFakeProvider = NORMAL_SHARD_IDS.includes(values.lane);
    const requireExtraHelpers = Boolean(lane.needsExtras);
    for (const helper of manifest.helperBinaries) {
        const absPath = path.join(desktopDir, helper.relPath);
        const isFakeProvider = helper.targetKind === 'example' && helper.targetName === 'fake-provider';
        const required = isFakeProvider ? requireFakeProvider : requireExtraHelpers;
        if (!existsSync(absPath)) {
            if (required) {
                throw new Error(`Missing restored helper binary ${helper.id}: ${absPath}`);
            }
            continue;
        }
        const actualSha = sha256File(absPath);
        if (actualSha !== helper.sha256) {
            throw new Error(`SHA mismatch for helper ${helper.id}: ${actualSha} != ${helper.sha256}`);
        }
        chmodSync(absPath, 0o755);
    }

    const earlyStartSet = new Set(EARLY_START_TESTS);
    const soloSet = new Set(SOLO_TESTS);
    const availableCpus = Math.max(2, os.availableParallelism ? os.availableParallelism() : os.cpus().length);

    const runStarted = Date.now();
    /** @type {string[]} */
    const passedTests = [];

    for (const target of lane.targets) {
        const bin = binaryById.get(target.binaryId);
        const absPath = path.join(desktopDir, bin.relPath);
        const earlyTests = target.binaryId === MAIN_BINARY_ID ? target.tests.filter((name) => earlyStartSet.has(name)) : [];
        const soloTests = target.binaryId === MAIN_BINARY_ID ? target.tests.filter((name) => soloSet.has(name)) : [];
        const excluded = new Set([...earlyTests, ...soloTests]);
        const regularTests = target.tests.filter((name) => !excluded.has(name));

        const regularThreads = earlyTests.length > 0 ? Math.max(1, availableCpus - earlyTests.length) : undefined;
        /** @type {Array<Promise<{passed: string[]}>>} */
        const concurrentPromises = earlyTests.map((name) =>
            runLibtestBatchAsync(absPath, [name], {
                cwd: desktopDir,
                testThreads: 1,
                label: `${values.lane}/${target.binaryId}/${name}`,
            }),
        );

        const regularTask = (async () => {
            /** @type {string[]} */
            const collected = [];
            for (const [idx, batch] of chunkTestArgs(regularTests).entries()) {
                const res = await runLibtestBatchAsync(absPath, batch, {
                    cwd: desktopDir,
                    testThreads: regularThreads,
                    label: `${values.lane}/${target.binaryId}#${idx + 1}`,
                });
                collected.push(...res.passed);
            }
            return { passed: collected };
        })();

        const results = await Promise.all([...concurrentPromises, regularTask]);
        for (const res of results) {
            for (const name of res.passed) {
                passedTests.push(qualifiedTestId(target.binaryId, name));
            }
        }

        for (const soloName of soloTests) {
            const res = await runLibtestBatchAsync(absPath, [soloName], {
                cwd: desktopDir,
                testThreads: 1,
                label: `${values.lane}/${target.binaryId}/solo:${soloName}`,
            });
            for (const name of res.passed) {
                passedTests.push(qualifiedTestId(target.binaryId, name));
            }
        }
    }

    const runSeconds = Number(((Date.now() - runStarted) / 1000).toFixed(2));
    passedTests.sort();
    const receipt = {
        schemaVersion: 1,
        laneId: values.lane,
        headSha: manifest.headSha,
        manifestSha256: manifest.manifestSha256,
        mainTestSha256: manifest.mainTestSha256,
        passedTests,
        failedTests: [],
        durationSeconds: runSeconds,
        timing: {
            setupSeconds: Number(values['setup-seconds'] || 0),
            downloadSeconds: Number(values['download-seconds'] || 0),
            compileSeconds: Number(values['compile-seconds'] || 0),
            runSeconds,
        },
    };
    const receiptOut = path.resolve(values['receipt-out']);
    mkdirSync(path.dirname(receiptOut), { recursive: true });
    writeFileSync(receiptOut, `${JSON.stringify(receipt, null, 2)}\n`);
    process.stdout.write(
        `TIMING lane=${values.lane} setup=${receipt.timing.setupSeconds}s download=${receipt.timing.downloadSeconds}s compile=${receipt.timing.compileSeconds}s run=${runSeconds}s tests=${passedTests.length}\n`,
    );
}

/** @param {string[]} args */
function handleRunRoundtrip(args) {
    const { values } = parseArgs({
        args,
        options: {
            manifest: { type: 'string' },
            'program-file': { type: 'string' },
            'expected-main-sha256': { type: 'string' },
            'work-dir': { type: 'string', default: '.devkit/roundtrip' },
            'receipt-out': { type: 'string' },
            'setup-seconds': { type: 'string', default: '0' },
            'download-seconds': { type: 'string', default: '0' },
            'compile-seconds': { type: 'string', default: '0' },
        },
    });
    if (!values.manifest || !values['program-file'] || !values['receipt-out']) {
        throw new Error('--run-roundtrip requires --manifest, --program-file, and --receipt-out');
    }
    const manifest = JSON.parse(readFileSync(path.resolve(values.manifest), 'utf8'));
    if (values['expected-main-sha256'] && manifest.mainTestSha256 !== values['expected-main-sha256']) {
        throw new Error(`Manifest main test SHA mismatch: ${manifest.mainTestSha256} != ${values['expected-main-sha256']}`);
    }
    const programFile = path.resolve(values['program-file']);
    chmodSync(programFile, 0o755);
    const actualSha = sha256File(programFile);
    if (actualSha !== manifest.mainTestSha256) {
        throw new Error(`Roundtrip binary SHA mismatch: ${actualSha} != ${manifest.mainTestSha256}`);
    }

    const workDir = path.resolve(values['work-dir']);
    const started = Date.now();
    const res = spawnSync(
        process.execPath,
        ['--import', 'tsx', 'scripts/release/roundtrip/roundtrip.ts', '--work', workDir, '--native-store-tests', programFile],
        { stdio: 'inherit' },
    );
    const runSeconds = Number(((Date.now() - started) / 1000).toFixed(2));
    if (res.error || res.status !== 0) {
        throw new Error(`Roundtrip harness failed (${res.error?.message ?? `exit ${res.status}`})`);
    }
    const reportPath = path.join(workDir, 'report.json');
    const report = JSON.parse(readFileSync(reportPath, 'utf8'));
    const runs = Array.isArray(report.runs) ? report.runs : [];
    const failedCount = runs.filter((entry) => entry.status === 'fail').length;
    if (runs.length === 0 || failedCount > 0) {
        throw new Error(`Roundtrip report invalid: ${runs.length} scenarios, ${failedCount} failed`);
    }

    const receipt = {
        schemaVersion: 1,
        laneId: ROUNDTRIP_LANE_ID,
        headSha: manifest.headSha,
        manifestSha256: manifest.manifestSha256,
        mainTestSha256: actualSha,
        scenarioCount: runs.length,
        failedCount,
        durationSeconds: runSeconds,
        timing: {
            setupSeconds: Number(values['setup-seconds'] || 0),
            downloadSeconds: Number(values['download-seconds'] || 0),
            compileSeconds: Number(values['compile-seconds'] || 0),
            runSeconds,
        },
    };
    const receiptOut = path.resolve(values['receipt-out']);
    mkdirSync(path.dirname(receiptOut), { recursive: true });
    writeFileSync(receiptOut, `${JSON.stringify(receipt, null, 2)}\n`);
    process.stdout.write(
        `TIMING lane=${ROUNDTRIP_LANE_ID} setup=${receipt.timing.setupSeconds}s download=${receipt.timing.downloadSeconds}s compile=${receipt.timing.compileSeconds}s run=${runSeconds}s scenarios=${runs.length} sha256=${actualSha.slice(0, 12)}\n`,
    );
}

/** @param {string} dir @returns {string[]} */
function findJsonFiles(dir) {
    /** @type {string[]} */
    const out = [];
    if (!existsSync(dir)) {
        return out;
    }
    const walk = (current) => {
        for (const entry of readdirSync(current, { withFileTypes: true })) {
            const full = path.join(current, entry.name);
            if (entry.isDirectory()) {
                walk(full);
            } else if (entry.isFile() && entry.name.endsWith('.json')) {
                out.push(full);
            }
        }
    };
    walk(dir);
    return out.sort();
}

/**
 * Optionally queries the GitHub Actions Jobs API for exact queue/run timings
 * when running inside `gates_ok` (best-effort; never weakens verification).
 */
async function fetchRunJobTimings() {
    const token = process.env.GH_TOKEN || process.env.GITHUB_TOKEN || '';
    const repo = process.env.GITHUB_REPOSITORY || '';
    const runId = process.env.GITHUB_RUN_ID || '';
    if (!token || !repo || !runId) {
        return [];
    }
    try {
        const res = await fetch(`https://api.github.com/repos/${repo}/actions/runs/${runId}/jobs?per_page=100`, {
            headers: {
                Authorization: `Bearer ${token}`,
                Accept: 'application/vnd.github+json',
                'X-GitHub-Api-Version': '2022-11-28',
            },
        });
        if (!res.ok) {
            return [];
        }
        const payload = await res.json();
        const jobs = Array.isArray(payload?.jobs) ? payload.jobs : [];
        return jobs
            .filter((job) => typeof job?.name === 'string' && job.name.startsWith('Desktop Native'))
            .map((job) => {
                const created = Date.parse(job.created_at ?? '');
                const started = Date.parse(job.started_at ?? '');
                const completed = Date.parse(job.completed_at ?? '');
                return {
                    name: job.name,
                    conclusion: job.conclusion ?? job.status ?? 'unknown',
                    queueSeconds:
                        Number.isFinite(created) && Number.isFinite(started) ? Math.max(0, Math.round((started - created) / 1000)) : null,
                    wallSeconds:
                        Number.isFinite(started) && Number.isFinite(completed)
                            ? Math.max(0, Math.round((completed - started) / 1000))
                            : null,
                };
            });
    } catch {
        return [];
    }
}

/** @param {string[]} args */
async function handleVerifyReceipts(args) {
    const { values } = parseArgs({
        args,
        options: {
            manifest: { type: 'string' },
            'receipts-dir': { type: 'string' },
            'expected-head-sha': { type: 'string' },
            'expected-main-sha256': { type: 'string' },
            'build-compile-seconds': { type: 'string', default: '0' },
            'build-setup-seconds': { type: 'string', default: '0' },
            'build-upload-seconds': { type: 'string', default: '0' },
        },
    });
    if (!values.manifest || !values['receipts-dir']) {
        throw new Error('--verify-receipts requires --manifest and --receipts-dir');
    }
    const manifest = JSON.parse(readFileSync(path.resolve(values.manifest), 'utf8'));
    const receiptFiles = findJsonFiles(path.resolve(values['receipts-dir']));
    /** @type {Array<any>} */
    const laneReceipts = [];
    /** @type {any} */
    let roundtripReceipt = null;
    for (const file of receiptFiles) {
        const parsed = JSON.parse(readFileSync(file, 'utf8'));
        if (parsed?.laneId === ROUNDTRIP_LANE_ID) {
            if (roundtripReceipt) {
                throw new Error('Duplicate desktop roundtrip receipt');
            }
            roundtripReceipt = parsed;
        } else if (typeof parsed?.laneId === 'string') {
            laneReceipts.push(parsed);
        }
    }

    const summary = verifyDesktopReceipts({
        manifest,
        laneReceipts,
        roundtripReceipt,
        expectedHeadSha: values['expected-head-sha'] || undefined,
        expectedMainSha256: values['expected-main-sha256'] || undefined,
        requireRoundtrip: true,
    });

    const jobTimings = await fetchRunJobTimings();
    const lines = [
        '## Desktop Linux Gate Accounting & Timings',
        '',
        `- **Head SHA:** \`${manifest.headSha}\``,
        `- **Test binary SHA-256:** \`${summary.mainTestSha256}\``,
        `- **Accounted runnable tests:** \`${summary.uniquePassedCount}/${summary.totalRunnableCount}\` (every test ran exactly once; \`${summary.totalIgnoredCount}\` ignored)`,
        `- **Roundtrip scenarios:** \`${summary.roundtripScenarioCount}\` (0 failed, exact same test binary SHA-256)`,
        `- **Build lane:** setup=${values['build-setup-seconds']}s, compile=${values['build-compile-seconds']}s, upload=${values['build-upload-seconds']}s`,
        '',
        '| Lane | Tests / Scenarios | Setup | Download | Compile | Run |',
        '|---|---:|---:|---:|---:|---:|',
    ];
    for (const laneId of ALL_TEST_LANE_IDS) {
        const receipt = laneReceipts.find((r) => r.laneId === laneId);
        const t = receipt?.timing ?? {};
        lines.push(
            `| \`${laneId}\` | ${summary.perLaneCounts[laneId]} tests | ${t.setupSeconds ?? 0}s | ${t.downloadSeconds ?? 0}s | ${t.compileSeconds ?? 0}s | ${t.runSeconds ?? 0}s |`,
        );
    }
    const rt = roundtripReceipt?.timing ?? {};
    lines.push(
        `| \`${ROUNDTRIP_LANE_ID}\` | ${summary.roundtripScenarioCount} scenarios | ${rt.setupSeconds ?? 0}s | ${rt.downloadSeconds ?? 0}s | ${rt.compileSeconds ?? 0}s | ${rt.runSeconds ?? 0}s |`,
    );
    if (jobTimings.length > 0) {
        lines.push('', '| GitHub Job | Conclusion | Queue | Wall |', '|---|---|---:|---:|');
        for (const job of jobTimings) {
            lines.push(`| ${job.name} | ${job.conclusion} | ${job.queueSeconds ?? '?'}s | ${job.wallSeconds ?? '?'}s |`);
        }
    }
    const report = `${lines.join('\n')}\n`;
    process.stdout.write(report);
    if (process.env.GITHUB_STEP_SUMMARY) {
        appendFileSync(process.env.GITHUB_STEP_SUMMARY, `\n${report}`);
    }
}

async function main() {
    const argv = process.argv.slice(2);
    const mode = argv[0];
    const rest = argv.slice(1);
    if (mode === '--discover') {
        handleDiscover(rest);
        return;
    }
    if (mode === '--run-lane') {
        await handleRunLane(rest);
        return;
    }
    if (mode === '--run-roundtrip') {
        handleRunRoundtrip(rest);
        return;
    }
    if (mode === '--verify-receipts') {
        await handleVerifyReceipts(rest);
        return;
    }
    throw new Error('Usage: desktop-test-shards.mjs --discover | --run-lane | --run-roundtrip | --verify-receipts ...');
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    main().catch((error) => {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
        process.exitCode = 1;
    });
}
