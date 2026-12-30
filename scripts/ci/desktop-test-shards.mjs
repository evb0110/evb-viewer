#!/usr/bin/env node
/** Deterministic sharding, single-build staging, exact-SHA execution, and fail-closed union check for desktop CI. */
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { hashCargoArtifact } from '../lib/hash-cargo-artifact.mjs';

export const TEST_LANES = Object.freeze(['shard-1', 'shard-2', 'shard-3', 'shard-4', 'shard-5']);
export const ROUNDTRIP_LANE = 'roundtrip';
export const MAIN_BIN_ID = 'evb-desktop:bin:evb-viewer-next';
/** Linux times (ms) of the slowest tests, as the runs print them; a test program can name one for all its tests.
 * The others take DEFAULT_TEST_MS on average. */
const DEFAULT_TEST_MS = 460;
/** @type {Readonly<Record<string, number>>} */
const WEIGHTS_MS = Object.freeze({
    'evb-updater:test:macos_handoff': 3_800,
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one': 122_200,
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area': 80_300,
    'workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back': 54_000,
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place': 36_000,
    'viewport::controls::view::chrome_layout_tests::settled_chrome_controls_fit': 35_500,
    'workspace::session::tests::recovery::quit_ends_the_app_beside_a_save_that_never_ends': 22_500,
    'workspace::session::tests::recovery::a_killed_move_opens_the_tab_once_in_the_window_that_holds_it': 20_000,
    'workspace::session::tests::recovery::a_quit_beside_a_hanging_save_takes_the_last_words_along': 19_000,
    'store::installed::tests::a_store_whose_folder_or_owner_record_is_refused_does_not_stop_the_start': 16_800,
    'svg::tests::a_picture_inside_is_drawn_and_a_file_it_names_is_not_opened': 14_400,
    'store::tests::a_step_still_under_way_after_the_release_keeps_its_record_and_its_file': 13_500,
    'viewport::tests::a_press_on_the_picture_a_zoom_keeps_works_there_and_does_not_jump': 13_300,
    'ui::sash::tests::all_real_edges_share_one_look_and_behaviour': 13_000,
    'viewport::changed::tests::undo_of_a_page_change_goes_to_the_pages_it_changed': 13_000,
    'pilot_edit::tests::work_opens_and_saves_elsewhere_while_the_drive_of_its_file_is_silent': 12_500,
    'viewport::thumbnails::tests::real_sash_drag_keeps_one_column_monotonic_width_and_anchored_page': 12_000,
    'viewport::scan::tests::scan_progress_throttles_repaints_skips_shared_reprojection_and_cancels_immediately': 11_800,
    'viewport::controls::more_tools::tests::facing_page_jumps_use_physical_edges_in_toolbar_and_search': 11_700,
    startup_failure_without_a_dialog_helper_reaches_stderr_and_the_log: 11_500,
    a_profile_link_into_a_closed_folder_is_named_to_the_user: 11_500,
    'workspace::session::tests::recovery::a_file_changed_while_away_names_what_became_of_the_edits': 11_400,
    the_child_answers_with_a_png_and_ends_itself_at_the_memory_limit: 11_400,
    'viewport::input::gesture_tests::the_pointer_shows_the_grip_and_keeps_it_for_the_whole_drag': 11_300,
    'selection::tests::untagged_and_very_long_tagged_pages_stay_fast_and_bounded': 11_100,
    'store::installed::tests::of_two_stores_the_one_that_cannot_be_read_does_not_stop_the_start': 10_900,
    'viewport::controls::view::tests::continuous_scroll_toolbar_button_toggles_preserves_place_and_never_overlaps': 10_600,
    'viewport::editor::label::tests::inline_label_keeps_the_first_line_visible_at_the_painted_size': 10_400,
    'assistant::chat::tests::a_codex_error_without_a_completion_ends_its_turn_and_no_later_one': 10_300,
    'viewport::find::tests::a_djvu_match_far_down_a_page_is_scrolled_into_view': 9_900,
    'workspace::window::first_frame::start_page_with_recent_files_settles_on_the_first_frame': 9_300,
    the_child_ends_with_the_app_in_the_middle_of_a_drawing: 9_200,
    'viewport::quiet::tests::the_picture_a_fling_fades_from_leaves_the_window_once': 9_100,
    'viewport::quiet::tests::a_fling_over_late_pages_turns_quiet_once_and_shows_text_once': 8_700,
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area_at_a_breakpoint': 8_700,
    'viewport::editor::save_tests::an_older_chooser_that_fails_leaves_the_newer_attempt_alone': 8_600,
    'workspace::session::tests::ahead::recent_buttons_match_and_clear_history_never_moves_in_narrow_german_window': 8_600,
    'workspace::window::first_frame::the_first_frame_after_representative_changes_is_the_settled_one': 8_500,
    'workspace::session::tests::recovery::an_edit_is_stored_while_the_drive_of_its_file_is_silent': 8_400,
    'viewport::annotations_panel::tests::a_typed_style_value_lands_in_the_save_and_on_a_press_anywhere_else': 8_200,
    'viewport::controls::view::tests::toolbar_fields_popovers_menus_and_search_restore_reading_keys': 8_200,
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

/** Longest test first, each to the emptiest bucket.
 * @param {readonly string[]} ids @param {Array<{id: string, ms: number, items: string[]}>} buckets */
function deal(ids, buckets) {
    const weight = (/** @type {string} */ id) => {
        const at = id.indexOf('::');
        return WEIGHTS_MS[id.slice(at + 2)] ?? WEIGHTS_MS[id.slice(0, at)] ?? DEFAULT_TEST_MS;
    };
    for (const id of [...ids].sort((a, b) => weight(b) - weight(a) || a.localeCompare(b))) {
        const target = buckets.reduce((least, bucket) => (bucket.ms < least.ms ? bucket : least));
        target.ms += weight(id);
        target.items.push(id);
    }
}

/** @param {Readonly<Record<string, readonly string[]>>} testsByBinary @param {{partCount?: number, roundtripWeightMs?: number}} [options] */
export function planShards(testsByBinary, options = {}) {
    const { partCount = 0, roundtripWeightMs = 200_000 } = options;
    ok(partCount === 0 || (Number.isInteger(partCount) && partCount >= 2), `Invalid part count: ${partCount}`);
    const testLanes = partCount > 0 ? Array.from({ length: partCount }, (_, i) => `part-${i + 1}`) : [...TEST_LANES];
    const buckets = testLanes.map((id) => ({ id, ms: 0, items: /** @type {string[]} */ ([]) }));
    const allTests = Object.entries(testsByBinary)
        .flatMap(([binId, names]) => [...new Set(names)].map((name) => `${binId}::${name}`))
        .sort();
    const isMain = (/** @type {string} */ id) => id.startsWith(`${MAIN_BIN_ID}::`);
    // Only the first lane has the other test programs, and with parts also the roundtrip.
    const first = buckets.slice(0, 1);
    deal(
        allTests.filter((id) => !isMain(id)),
        first,
    );
    const mainTests = allTests.filter(isMain);
    if (partCount > 0) {
        first.forEach((b) => (b.ms += Math.min(roundtripWeightMs, Math.floor((mainTests.length * DEFAULT_TEST_MS) / (partCount + 1)))));
    }
    deal(mainTests, buckets);
    buckets.forEach((b) => ok(b.items.length > 0, `Planned lane ${b.id} is empty`));
    return { allTests, lanes: Object.fromEntries(buckets.map((b) => [b.id, b.items.sort()])), testLanes };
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

/** @param {string} exe @param {readonly string[]} names @param {string} cwd @param {number} th @returns {Promise<string[]>} */
async function runLibtest(exe, names, cwd, th) {
    // CreateProcess limits the entire command line to 32,767 UTF-16 units.
    if (process.platform === 'win32' && names.join(' ').length > 24_000) {
        ok(names.length > 1, 'Test name exceeds the Windows command line limit');
        const mid = Math.floor(names.length / 2);
        return [...(await runLibtest(exe, names.slice(0, mid), cwd, th)), ...(await runLibtest(exe, names.slice(mid), cwd, th))].sort();
    }
    return new Promise((resolve, reject) => {
        const c = spawn(exe, ['--exact', `--test-threads=${th}`, ...names], {
            cwd,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        // Whole lines only, since several programs write here. A slow test shows its seconds, a stuck one its name.
        let [out, rest, since] = ['', '', Date.now()];
        /** @type {NodeJS.Timeout | undefined} */
        let stuck;
        c.stdout.on('data', (b) => {
            out += b;
            const seconds = (Date.now() - since) / 1000;
            const full = (rest + b).split('\n');
            rest = full.pop() ?? '';
            full.forEach((line, i) => process.stdout.write(`${line}${i === 0 && seconds >= 5 ? ` ${seconds.toFixed(1)}s` : ''}\n`));
            since = Date.now();
            clearTimeout(stuck);
            stuck = setTimeout(() => process.stdout.write(`${rest}has been running for over 60 seconds\n`), 60_000);
        });
        c.stderr.on('data', (b) => process.stderr.write(b));
        c.on('error', reject);
        c.on('close', (code, sig) => {
            clearTimeout(stuck);
            process.stdout.write(rest);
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
        // One process per CPU, because one process starts its tests by name and would leave a long one for the end.
        const slots = Array.from({ length: binId === MAIN_BIN_ID ? cpus : 1 }, () => ({
            id: '',
            ms: 0,
            items: /** @type {string[]} */ ([]),
        }));
        deal(
            names.map((name) => `${binId}::${name}`),
            slots,
        );
        const runs = slots
            .filter((slot) => slot.items.length > 0)
            .map((slot) =>
                runLibtest(
                    exe,
                    slot.items.map((id) => id.slice(binId.length + 2)),
                    desktopDir,
                    cpus / slots.length,
                ),
            );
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
