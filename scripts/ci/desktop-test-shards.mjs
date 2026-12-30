#!/usr/bin/env node
/** Deterministic sharding, single-build staging, exact-SHA execution, and fail-closed union check for desktop CI. */
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { hashCargoArtifact } from '../lib/hash-cargo-artifact.mjs';

export const NORMAL_SHARDS = Object.freeze(['shard-1', 'shard-2', 'shard-3', 'shard-4']);
export const LAYOUT_LANE = 'layout';
export const TEST_LANES = Object.freeze([...NORMAL_SHARDS, LAYOUT_LANE]);
export const ROUNDTRIP_LANE = 'roundtrip';
export const MAIN_BIN_ID = 'evb-desktop:bin:evb-viewer-next';
/** @type {readonly [string, string]} */
export const LAYOUT_TESTS = Object.freeze([
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one',
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area',
]);
/** @type {readonly [string, string]} */
export const EARLY_START_TESTS = Object.freeze([
    'workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back',
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place',
]);
/** Real Linux per-test times (ms) for the slowest single tests; a test program can name one for all its
 * tests, and unlisted tests use DEFAULT_TEST_MS. */
const DEFAULT_TEST_MS = 150;
/** @type {Readonly<Record<string, number>>} */
const WEIGHTS_MS = Object.freeze({
    [LAYOUT_TESTS[0]]: 126_000,
    [LAYOUT_TESTS[1]]: 79_000,
    [EARLY_START_TESTS[0]]: 60_800,
    [EARLY_START_TESTS[1]]: 55_100,
    'evb-updater:test:macos_handoff': 3_100,
    'viewport::controls::view::chrome_layout_tests::settled_chrome_controls_fit': 44_800,
    'print::raster::tests::only_a_page_that_would_fill_the_queue_loses_resolution': 27_600,
    'pilot_edit::tests::opening_scan_hash_and_content_check_share_one_large_read': 26_900,
    'viewport::scan::tests::scan_progress_throttles_repaints_skips_shared_reprojection_and_cancels_immediately': 20_100,
    'workspace::session::tests::recovery::a_killed_move_opens_the_tab_once_in_the_window_that_holds_it': 19_900,
    'workspace::session::tests::recovery::quit_ends_the_app_beside_a_save_that_never_ends': 19_800,
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area_at_a_breakpoint': 16_800,
    'store::installed::tests::a_store_whose_folder_or_owner_record_is_refused_does_not_stop_the_start': 16_300,
    'workspace::session::tests::recovery::a_quit_beside_a_hanging_save_takes_the_last_words_along': 15_700,
    'viewport::controls::more_tools::tests::facing_page_jumps_use_physical_edges_in_toolbar_and_search': 15_000,
    'svg::tests::a_picture_inside_is_drawn_and_a_file_it_names_is_not_opened': 14_400,
    'viewport::scan::foot_tests::auto_switch_is_consumed_by_first_deliberate_act_and_blocked_during_gestures': 13_600,
    'workspace::window::first_frame::start_page_with_recent_files_settles_on_the_first_frame': 13_500,
    'ui::sash::tests::all_real_edges_share_one_look_and_behaviour': 13_500,
    'viewport::controls::view::tests::continuous_scroll_toolbar_button_toggles_preserves_place_and_never_overlaps': 13_100,
    'viewport::editor::label::tests::inline_label_keeps_the_first_line_visible_at_the_painted_size': 12_800,
    'store::tests::a_step_still_under_way_after_the_release_keeps_its_record_and_its_file': 12_800,
    'workspace::window::first_frame::the_first_frame_after_representative_changes_is_the_settled_one': 12_700,
    'viewport::tests::a_press_on_the_picture_a_zoom_keeps_works_there_and_does_not_jump': 12_300,
    'viewport::input::gesture_tests::the_pointer_shows_the_grip_and_keeps_it_for_the_whole_drag': 12_300,
    'pilot_edit::tests::work_opens_and_saves_elsewhere_while_the_drive_of_its_file_is_silent': 12_100,
    'store::tests::at_once_child': 12_100,
    'viewport::editor::save_tests::an_older_chooser_that_fails_leaves_the_newer_attempt_alone': 11_100,
    'selection::tests::untagged_and_very_long_tagged_pages_stay_fast_and_bounded': 10_800,
    'assistant::chat::tests::a_codex_error_without_a_completion_ends_its_turn_and_no_later_one': 10_300,
    'store::installed::tests::of_two_stores_the_one_that_cannot_be_read_does_not_stop_the_start': 10_300,
    'workspace::session::memory::tests::pressure_between_target_change_and_first_plan_preserves_held_picture_and_scan_original': 10_100,
    a_slow_stable_download_continues_when_the_mirror_answers_wrongly_or_is_no_faster: 10_000,
    'workspace::session::tests::ahead::recent_buttons_match_and_clear_history_never_moves_in_narrow_german_window': 9_900,
    'viewport::changed::tests::undo_of_a_page_change_goes_to_the_pages_it_changed': 9_400,
    a_download_starts_again_when_the_server_cannot_continue_the_same_file: 8_800,
    'viewport::find::tests::a_djvu_match_far_down_a_page_is_scrolled_into_view': 8_500,
    'workspace::window::first_frame::the_page_area_leaves_out_the_border_of_a_drawn_frame': 8_300,
    'svg::tests::a_picture_with_html_labels_is_refused_and_one_that_loses_nothing_is_drawn': 8_300,
    'output::publication::tests::a_drive_with_another_number_or_other_times_is_known_by_its_files': 8_200,
    'print::raster::tests::a_marked_line_makes_only_its_own_strips_coloured': 8_000,
    'viewport::annotations_panel::tests::a_typed_style_value_lands_in_the_save_and_on_a_press_anywhere_else': 7_800,
    'viewport::controls::view::tests::toolbar_fields_popovers_menus_and_search_restore_reading_keys': 7_700,
    'viewport::scan::preview::loading_original_tests::closing_before_cleaned_finishes_retires_each_original_once': 7_500,
    a_slow_first_source_that_later_dies_still_falls_back_to_a_slower_mirror: 7_300,
});

const ok = (/** @type {unknown} */ v, /** @type {string} */ m) => {
    if (!v) {
        throw new Error(m);
    }
};
const lines = (/** @type {string} */ p) => fs.readFileSync(p, 'utf8').split(/\r?\n/u).filter(Boolean);
const readJson = (/** @type {string} */ p) => JSON.parse(fs.readFileSync(p, 'utf8'));
const wr = (/** @type {string} */ p, /** @type {string} */ s) => {
    fs.mkdirSync(path.dirname(p), { recursive: true });
    fs.writeFileSync(p, s);
};
export const parseTestList = (/** @type {string} */ s) =>
    [...new Set(s.split(/\r?\n/u).flatMap((l) => (l.trim().endsWith(': test') ? [l.trim().slice(0, -6)] : [])))].sort();
const cpExec = (/** @type {string} */ s, /** @type {string} */ d) => {
    fs.mkdirSync(path.dirname(d), { recursive: true });
    fs.copyFileSync(s, d);
    fs.chmodSync(d, 0o755);
};
const cpTree = (/** @type {string} */ s, /** @type {string} */ d) => {
    if (fs.existsSync(s)) {
        for (const r of fs.readdirSync(s, { recursive: true }).map(String)) {
            if (fs.statSync(path.join(s, r)).isFile()) {
                cpExec(path.join(s, r), path.join(d, r));
            }
        }
    }
};

/** @param {Readonly<Record<string, readonly string[]>>} testsByBinary @param {{partCount?: number, roundtripWeightMs?: number}} [options] */
export function planShards(testsByBinary, options = {}) {
    const main = new Set(testsByBinary[MAIN_BIN_ID] ?? []);
    ok(
        LAYOUT_TESTS.every((n) => main.has(n)),
        'Missing required layout matrix test',
    );
    const partCount = options.partCount ?? 0;
    const roundtripWeightMs = options.roundtripWeightMs ?? 200_000;
    const shardIds = partCount > 0 ? Array.from({ length: partCount }, (_, i) => `part-${i + 1}`) : [...NORMAL_SHARDS];
    ok(partCount === 0 || (Number.isInteger(partCount) && partCount >= 2), `Invalid part count: ${partCount}`);
    /** @type {string[]} */
    const allTests = [];
    /** @type {Array<{id: string, ms: number}>} */
    const mainTests = [];
    const shards = shardIds.map((id) => ({ id, ms: 0, items: /** @type {string[]} */ ([]) }));
    const s1 = /** @type {(typeof shards)[number]} */ (shards[0]);
    const weight = (/** @type {string} */ name, binId = '') => WEIGHTS_MS[name] ?? WEIGHTS_MS[binId] ?? DEFAULT_TEST_MS;
    for (const binId of Object.keys(testsByBinary).sort()) {
        const list = [...new Set(testsByBinary[binId] ?? [])].sort();
        list.forEach((n) => allTests.push(`${binId}::${n}`));
        if (binId !== MAIN_BIN_ID) {
            for (const name of list) {
                s1.ms += weight(name, binId);
                s1.items.push(`${binId}::${name}`);
            }
            continue;
        }
        for (const name of list) {
            if (partCount > 0 || !LAYOUT_TESTS.includes(name)) {
                mainTests.push({ id: `${binId}::${name}`, ms: weight(name) });
            }
        }
    }
    if (partCount > 0) {
        const totalMainMs = mainTests.reduce((sum, test) => sum + test.ms, 0);
        s1.ms += Math.min(roundtripWeightMs, Math.floor(totalMainMs / (partCount + 1)));
    }
    mainTests.sort((a, b) => b.ms - a.ms || a.id.localeCompare(b.id));
    for (const test of mainTests) {
        const target = /** @type {(typeof shards)[number]} */ ([...shards].sort((a, b) => a.ms - b.ms || a.id.localeCompare(b.id))[0]);
        target.ms += test.ms;
        target.items.push(test.id);
    }
    /** @type {Record<string, string[]>} */
    const lanes = partCount > 0 ? {} : { [LAYOUT_LANE]: LAYOUT_TESTS.map((n) => `${MAIN_BIN_ID}::${n}`).sort() };
    for (const s of shards) {
        ok(s.items.length > 0, `Planned lane ${s.id} is empty`);
        lanes[s.id] = s.items.sort();
    }
    const testLanes = partCount > 0 ? shardIds : [...TEST_LANES];
    return { allTests: allTests.sort(), lanes, testLanes };
}

/** @param {{allTests: readonly string[], mainSha256: string, receipts: ReadonlyArray<{lane: string, mainSha256: string, passed?: readonly string[], failed?: readonly string[], scenarios?: number, failedCount?: number, timing?: Record<string, number>}>, expectedMainSha256?: string, testLanes?: readonly string[]}} input */
export function verifyReceipts({ allTests, mainSha256, receipts, expectedMainSha256, testLanes = TEST_LANES }) {
    ok(!expectedMainSha256 || mainSha256 === expectedMainSha256, 'Main binary SHA mismatch');
    const byLane = new Map(receipts.map((r) => [r.lane, r]));
    ok(byLane.size === receipts.length, 'Duplicate receipt for lane');
    const allowed = new Set([...testLanes, ROUNDTRIP_LANE]);
    allowed.forEach((l) => ok(byLane.has(l), `Missing receipt for lane: ${l}`));
    byLane.forEach((_, l) => ok(allowed.has(l), `Unexpected receipt lane: ${l}`));
    /** @type {Map<string, string>} */
    const seen = new Map();
    /** @type {Record<string, number>} */
    const perLaneCounts = {};
    for (const lane of testLanes) {
        const r = /** @type {(typeof receipts)[number]} */ (byLane.get(lane));
        ok(r.mainSha256 === mainSha256, `Lane ${lane} SHA mismatch`);
        ok(Array.isArray(r.failed) && r.failed.length === 0 && (r.passed?.length ?? 0) > 0, `Lane ${lane} failed or ran zero tests`);
        perLaneCounts[lane] = r.passed?.length ?? 0;
        for (const id of r.passed ?? []) {
            ok(!seen.has(id), `Doubled test ${id} (${seen.get(id)}, ${lane})`);
            seen.set(id, lane);
        }
    }
    const exp = new Set(allTests);
    const missing = allTests.filter((id) => !seen.has(id));
    const extra = [...seen.keys()].filter((id) => !exp.has(id));
    ok(missing.length === 0, `Missing ${missing.length} test(s): ${missing.slice(0, 5).join(', ')}`);
    ok(extra.length === 0, `Unexpected ${extra.length} test(s): ${extra.slice(0, 5).join(', ')}`);
    const rt = /** @type {(typeof receipts)[number]} */ (byLane.get(ROUNDTRIP_LANE));
    ok(
        rt.mainSha256 === mainSha256 && Number.isInteger(rt.scenarios) && (rt.scenarios ?? 0) > 0 && rt.failedCount === 0,
        'Invalid roundtrip receipt or SHA',
    );
    return { total: allTests.length, uniquePassed: seen.size, mainSha256, perLaneCounts, roundtripScenarios: rt.scenarios ?? 0 };
}

/** @param {string} exe @param {readonly string[]} names @param {string} cwd @param {number | undefined} th @returns {Promise<string[]>} */
async function runLibtest(exe, names, cwd, th) {
    // CreateProcess limits the entire command line to 32,767 UTF-16 units.
    if (process.platform === 'win32' && names.join(' ').length > 24_000) {
        ok(names.length > 1, 'Test name exceeds the Windows command line limit');
        const mid = Math.floor(names.length / 2);
        return [...(await runLibtest(exe, names.slice(0, mid), cwd, th)), ...(await runLibtest(exe, names.slice(mid), cwd, th))].sort();
    }
    return new Promise((resolve, reject) => {
        const c = spawn(exe, ['--exact', ...(th ? [`--test-threads=${th}`] : []), ...names], {
            cwd,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        let out = '';
        c.stdout.on('data', (b) => {
            out += b.toString('utf8');
            process.stdout.write(b);
        });
        c.stderr.on('data', (b) => process.stderr.write(b));
        c.on('error', reject);
        c.on('close', (code, sig) => {
            const m = [...out.matchAll(/^test result:\s+ok\.\s+(\d+)\s+passed;\s+0\s+failed;\s+0\s+ignored;/gmu)].at(-1);
            return code !== 0 || sig || Number(m?.[1] ?? -1) !== names.length
                ? reject(new Error(`libtest failed (${m?.[1] ?? 0}/${names.length}, code=${code ?? sig})`))
                : resolve([...names].sort());
        });
    });
}

// Cargo still selects and runs every other target, including integration and
// doc tests. Only the large application test binary moves to separate runners.
/** @param {string[]} args */
function cargoRunner([exe = '', ...args]) {
    if (!/^evb_viewer_next-[a-f0-9]+(?:\.exe)?$/u.test(path.basename(exe))) {
        const result = spawnSync(exe, args, { stdio: 'inherit' });
        if (result.error) {
            throw result.error;
        }
        process.exitCode = result.status ?? 1;
        return;
    }
    ok(args.length === 0, 'Cannot shard a filtered application test run');
    const stage = path.join(process.env.RUNNER_TEMP ?? os.tmpdir(), 'desktop-parts');
    fs.mkdirSync(stage);
    fs.writeFileSync(path.join(stage, 'main'), path.resolve(exe));
}

/** @param {string[]} args */
function planMain([stage = '', target = '', partCountArg = '']) {
    const desktop = process.cwd();
    const exe = fs.readFileSync(path.join(stage, 'main'), 'utf8').trim();
    const partCount = partCountArg ? Number(partCountArg) : 0;
    const helper = path.join(
        desktop,
        'target',
        target,
        'debug',
        'examples',
        process.platform === 'win32' ? 'fake-provider.exe' : 'fake-provider',
    );
    const bins = [
        { id: MAIN_BIN_ID, kind: 'bin', name: 'evb-viewer-next', abs: exe, test: true },
        { id: 'evb-desktop:example:fake-provider', kind: 'example', name: 'fake-provider', abs: helper, test: false },
    ].map((b) => ({ ...b, rel: path.relative(desktop, b.abs).replaceAll('\\', '/') }));
    return stageTests(desktop, stage, '', bins, partCount > 0 ? { partCount } : {});
}

/** @param {string[]} args */
function cmdPlan(args) {
    const [desktopArg = 'desktop', stageArg = '', ghOut = '', ...jsonFiles] = args;
    const [desktopDir, stageDir] = [path.resolve(desktopArg), path.resolve(stageArg)];
    /** @type {Map<string, {id: string, kind: string, name: string, abs: string, rel: string, test: boolean}>} */
    const bins = new Map();
    for (const raw of jsonFiles.flatMap(lines).filter((l) => l.startsWith('{'))) {
        const m = JSON.parse(raw);
        const [name, kind, test] = [String(m?.target?.name ?? ''), String(m?.target?.kind?.[0] ?? 'bin'), m?.profile?.test === true];
        if (m?.reason === 'compiler-artifact' && typeof m.executable === 'string' && (test || kind === 'bin' || kind === 'example')) {
            const pkg = (String(m.package_id ?? '').split('#')[1] ?? String(m.package_id ?? '')).split(/[@\s]/u)[0] ?? name;
            const abs = path.resolve(m.executable);
            const rel = path.relative(desktopDir, abs).replaceAll('\\', '/');
            bins.set(`${test}:${pkg}:${kind}:${name}`, { id: `${pkg}:${kind}:${name}`, kind, name, abs, rel, test });
        }
    }
    // With PARTS, the parts of one run and no Linux lanes. The roundtrip is not in them.
    return stageTests(desktopDir, stageDir, ghOut, [...bins.values()], { partCount: Number(process.env.PARTS ?? 0), roundtripWeightMs: 0 });
}

/** @param {string} desktopDir @param {string} stageDir @param {string} ghOut
 * @param {Array<{id: string, kind: string, name: string, abs: string, rel: string, test: boolean}>} bins
 * @param {{partCount?: number, roundtripWeightMs?: number}} [options] */
async function stageTests(desktopDir, stageDir, ghOut, bins, options = {}) {
    /** @type {Record<string, string[]>} */
    const testsByBinary = {};
    let totalIgnored = 0;
    const list = (/** @type {string} */ exe, /** @type {string[]} */ ex) => {
        const r = spawnSync(exe, [...ex, '--list', '--format', 'terse'], { cwd: desktopDir, encoding: 'utf8', maxBuffer: 64 << 20 });
        ok(r.status === 0, `Failed to list ${exe}`);
        return parseTestList(r.stdout);
    };
    const vals = bins.sort((x, y) => x.id.localeCompare(y.id));
    const binaries = [];
    for (const b of vals.filter((entry) => entry.test)) {
        const ign = new Set(list(b.abs, ['--ignored']));
        totalIgnored += ign.size;
        testsByBinary[b.id] = list(b.abs, []).filter((n) => !ign.has(n));
        const { sha256 } = await hashCargoArtifact(b.abs);
        binaries.push({ id: b.id, relPath: b.rel, sha256 });
    }
    const mainBin = binaries.find((b) => b.id === MAIN_BIN_ID);
    const fp = vals.find((h) => !h.test && h.kind === 'example' && h.name === 'fake-provider');
    ok(mainBin && fp, `Missing ${MAIN_BIN_ID} or fake-provider`);
    const { allTests, lanes, testLanes } = planShards(testsByBinary, options);
    const active = binaries.filter((b) => (testsByBinary[b.id]?.length ?? 0) > 0);
    const extras = [
        ...active.filter((b) => b.id !== MAIN_BIN_ID).map((b) => b.relPath),
        ...vals.filter((h) => !h.test && h !== fp).map((h) => h.rel),
    ];
    const planDir = path.join(stageDir, 'plan');
    wr(path.join(planDir, 'all.txt'), `${allTests.join('\n')}\n`);
    wr(
        path.join(planDir, 'meta.json'),
        `${JSON.stringify({ mainRelPath: mainBin?.relPath, mainSha256: mainBin?.sha256, totalIgnored, lanes: testLanes, binaries: active })}\n`,
    );
    testLanes.forEach((l) => wr(path.join(planDir, 'lanes', `${l}.txt`), `${(lanes[l] ?? []).join('\n')}\n`));
    cpExec(path.join(desktopDir, String(mainBin?.relPath)), path.join(stageDir, 'program', 'desktop-tests'));
    cpExec(path.join(desktopDir, String(fp?.rel)), path.join(planDir, 'helpers', String(fp?.rel)));
    extras.forEach((rel) => cpExec(path.join(desktopDir, rel), path.join(stageDir, 'extras', rel)));
    if (ghOut) {
        fs.appendFileSync(ghOut, `test_binary_sha256=${mainBin?.sha256}\nhas_extras=${extras.length > 0}\n`);
    }
    process.stdout.write(
        `Planned ${allTests.length} across ${testLanes.length} lanes (${totalIgnored} ignored) sha256=${mainBin?.sha256.slice(0, 12)}\n`,
    );
}

/** @param {string[]} args */
async function cmdRun(args) {
    const [lane = '', planArg = '', desktopArg = 'desktop', programArg = '', receiptArg = '', expectedSha = '', extrasArg = ''] = args;
    const [desktopDir, planDir] = [path.resolve(desktopArg), path.resolve(planArg)];
    /** @type {{mainRelPath: string, mainSha256: string, binaries: Array<{id: string, relPath: string, sha256: string}>}} */
    const meta = readJson(path.join(planDir, 'meta.json'));
    ok(!expectedSha || meta.mainSha256 === expectedSha, 'Main binary SHA mismatch');
    if (programArg) {
        cpExec(path.resolve(programArg), path.join(desktopDir, meta.mainRelPath));
        cpTree(path.join(planDir, 'helpers'), desktopDir);
    }
    if (extrasArg) {
        cpTree(path.resolve(extrasArg), desktopDir);
    }
    const binById = new Map(meta.binaries.map((b) => [b.id, b]));
    /** @type {Map<string, string[]>} */
    const byBin = new Map();
    for (const q of lines(path.join(planDir, 'lanes', `${lane}.txt`))) {
        const i = q.indexOf('::');
        const k = q.slice(0, i);
        (byBin.get(k) ?? byBin.set(k, []).get(k))?.push(q.slice(i + 2));
    }
    const booked = process.env.AGENT_ENV_BOOKED === '1' ? Number(process.env.RUST_TEST_THREADS) : 0;
    const cpus = Number.isSafeInteger(booked) && booked > 0 ? booked : Math.max(2, os.availableParallelism());
    const t0 = Date.now();
    /** @type {string[]} */
    const passed = [];
    for (const [binId, names] of [...byBin.entries()].sort(([x], [y]) => x.localeCompare(y))) {
        const bin = binById.get(binId);
        ok(bin, `Unknown binary ${binId}`);
        const exe = path.join(desktopDir, String(bin?.relPath));
        fs.chmodSync(exe, 0o755);
        ok((await hashCargoArtifact(exe)).sha256 === bin?.sha256, `SHA mismatch for ${binId}`);
        const earlySet = lane.startsWith('part-') ? [...LAYOUT_TESTS, ...EARLY_START_TESTS] : EARLY_START_TESTS;
        const early = binId === MAIN_BIN_ID ? names.filter((n) => earlySet.includes(n)) : [];
        // Only start extra processes if there is room for the rest of the shard.
        // Otherwise libtest can run the full list with the inherited thread limit.
        const groups = lane.startsWith('part-') && early.length ? [early] : early.map((name) => [name]);
        const starters = groups.length < cpus ? groups : [];
        const rest = starters.length ? names.filter((n) => !early.includes(n)) : names;
        const runs = starters.map((group) => runLibtest(exe, group, desktopDir, 1));
        if (rest.length > 0) {
            runs.push(runLibtest(exe, rest, desktopDir, starters.length ? cpus - starters.length : undefined));
        }
        (await Promise.all(runs)).flat().forEach((n) => passed.push(`${binId}::${n}`));
    }
    const timing = {
        setupSeconds: Number(process.env.SETUP_S || 0),
        downloadSeconds: Number(process.env.DOWNLOAD_S || 0),
        compileSeconds: 0,
        runSeconds: Number(((Date.now() - t0) / 1000).toFixed(2)),
    };
    wr(path.resolve(receiptArg), `${JSON.stringify({ lane, mainSha256: meta.mainSha256, passed: passed.sort(), failed: [], timing })}\n`);
    process.stdout.write(
        `TIMING lane=${lane} setup=${timing.setupSeconds}s download=${timing.downloadSeconds}s compile=0s run=${timing.runSeconds}s tests=${passed.length} sha256=${meta.mainSha256.slice(0, 12)}\n`,
    );
}

/** @param {string[]} args */
function cmdVerify(args) {
    const [planArg = '', receiptsArg = '', expectedMainSha256 = ''] = args;
    const planDir = path.resolve(planArg);
    const meta = readJson(path.join(planDir, 'meta.json'));
    const rDir = path.resolve(receiptsArg);
    const receipts = fs
        .readdirSync(rDir, { recursive: true })
        .map((r) => path.join(rDir, String(r)))
        .filter((f) => f.endsWith('.json'))
        .map(readJson);
    const testLanes = Array.isArray(meta.lanes) && meta.lanes.length > 0 ? meta.lanes : TEST_LANES;
    const s = verifyReceipts({
        allTests: lines(path.join(planDir, 'all.txt')),
        mainSha256: meta.mainSha256,
        receipts,
        testLanes,
        ...(expectedMainSha256 ? { expectedMainSha256 } : {}),
    });
    const rows = [...testLanes, ROUNDTRIP_LANE].map((l) => {
        const t = receipts.find((x) => x.lane === l)?.timing ?? {};
        return `| ${l} | ${l === ROUNDTRIP_LANE ? s.roundtripScenarios : s.perLaneCounts[l]} | ${t.setupSeconds ?? 0}s | ${t.downloadSeconds ?? 0}s | ${t.compileSeconds ?? 0}s | ${t.runSeconds ?? 0}s |`;
    });
    const out = [
        `## Desktop ${process.env.DESKTOP_PLATFORM ?? 'Linux'} Gate (${s.uniquePassed}/${s.total} tests exact-once, ${meta.totalIgnored} ignored, ${s.roundtripScenarios} roundtrip, sha256=${s.mainSha256.slice(0, 12)})`,
        '| Lane | Count | Setup | Transfer | Compile | Run |',
        '|---|---:|---:|---:|---:|---:|',
        ...rows,
    ].join('\n');
    process.stdout.write(`${out}\n`);
    if (process.env.GITHUB_STEP_SUMMARY) {
        fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `\n${out}\n`);
    }
}

if (process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const [cmd, ...rest] = process.argv.slice(2);
    /** @type {Record<string, (a: string[]) => unknown>} */
    const fns = { plan: cmdPlan, run: cmdRun, verify: cmdVerify, 'cargo-runner': cargoRunner, 'plan-main': planMain };
    Promise.resolve(fns[cmd ?? ''] ? fns[cmd ?? '']?.(rest) : ok(false, 'Usage: plan | run | verify | cargo-runner | plan-main')).catch(
        (e) => {
            process.stderr.write(`${e instanceof Error ? e.message : String(e)}\n`);
            process.exitCode = 1;
        },
    );
}
